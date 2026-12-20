use sqlx::{FromRow, Row, SqliteConnection};

use super::{Store, Target};
use crate::{
    model::{ProviderType, OUTPUT_LIMIT_FIELDS},
    store::{
        channels::publish_channel,
        models::{optional_u64, to_i64},
        now_ms,
    },
    Error, Result,
};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ModelLimits {
    pub context_window_tokens: Option<u64>,
    pub max_output_tokens: Option<u64>,
}

impl ModelLimits {
    pub fn validate(&self) -> Result<()> {
        for value in [self.context_window_tokens, self.max_output_tokens]
            .into_iter()
            .flatten()
        {
            if !(1..=i32::MAX as u64).contains(&value) {
                return Err(Error::Config(
                    "model token limits must be positive 32-bit integers".into(),
                ));
            }
        }
        if self
            .context_window_tokens
            .zip(self.max_output_tokens)
            .is_some_and(|(window, output)| output > window)
        {
            return Err(Error::Config(
                "max output tokens cannot exceed the context window".into(),
            ));
        }
        Ok(())
    }
}

struct CurrentLimits {
    channel_id: String,
    protocol: ProviderType,
    anthropic_column: bool,
    limits: ModelLimits,
}

impl CurrentLimits {
    async fn load(connection: &mut SqliteConnection, id: &str, version: &str) -> Result<Self> {
        let row = sqlx::query(
            "SELECT member.model_hash, member.channel_id, member.selection_generation,
                    channel.updated_at_ms, channel.base_url, channel.protocol,
                    config.model_id = member.model_id AS same_model, config.model_type,
                    CASE WHEN config.model_hash IS NOT NULL THEN config.context_window_tokens
                         ELSE member.declared_context_window_tokens END AS context_window_tokens,
                    config.max_completion_tokens, config.anthropic_max_tokens,
                    CASE WHEN channel.protocol IN ('openai-chat', 'openai-responses') AND config.openai_extra_params_enabled
                         THEN config.openai_extra_params_json
                         WHEN channel.protocol = 'anthropic' AND config.anthropic_extra_params_enabled
                         THEN config.anthropic_extra_params_json END AS options
             FROM channel_models AS member JOIN model_channels AS channel USING(channel_id)
             LEFT JOIN model_configs AS config USING(model_hash)
             WHERE member.model_hash = ? AND member.selected = 1",
        )
        .bind(id)
        .fetch_optional(connection)
        .await?
        .ok_or(Error::ModelRevoked)?;
        let target = Target::from_row(&row)?;
        if target.version()? != version {
            return Err(Error::ModelRevoked);
        }
        let protocol = row
            .try_get::<&str, _>("protocol")?
            .parse::<ProviderType>()?;
        let (kind, _) = protocol.channel_endpoint()?;
        if row.try_get::<Option<bool>, _>("same_model")? == Some(false)
            || row
                .try_get::<Option<&str>, _>("model_type")?
                .is_some_and(|stored| stored != kind.as_str())
        {
            return Err(Error::Config(
                "saved limits belong to a different model or protocol".into(),
            ));
        }
        if let Some(options) = row.try_get::<Option<&str>, _>("options")? {
            check_overrides(options)?;
        }
        let tokens = |column| {
            optional_u64(&row, column)
                .map_err(|_| Error::Config(format!("invalid stored {column}")))
        };
        let completion = tokens("max_completion_tokens")?;
        let anthropic = tokens("anthropic_max_tokens")?;
        if anthropic.is_some() && (protocol != ProviderType::Anthropic || completion.is_some()) {
            return Err(Error::Config(
                "conflicting Anthropic output limit in model settings".into(),
            ));
        }
        let limits = ModelLimits {
            context_window_tokens: tokens("context_window_tokens")?,
            max_output_tokens: anthropic.or(completion),
        };
        limits.validate()?;
        Ok(Self {
            channel_id: target.channel_id.ok_or(Error::ModelRevoked)?,
            protocol,
            anthropic_column: anthropic.is_some(),
            limits,
        })
    }
}

fn check_overrides(options: &str) -> Result<()> {
    let options: serde_json::Map<String, serde_json::Value> = serde_json::from_str(options)
        .map_err(|_| Error::Config("invalid model extra parameters".into()))?;
    if OUTPUT_LIMIT_FIELDS
        .iter()
        .any(|&key| options.contains_key(key))
    {
        return Err(Error::Config(
            "model extra parameters already specify an output limit".into(),
        ));
    }
    Ok(())
}

impl Store {
    pub async fn model_limits(&self, id: &str, version: &str) -> Result<ModelLimits> {
        let mut connection = self.pool.acquire().await?;
        Ok(CurrentLimits::load(&mut connection, id, version)
            .await?
            .limits)
    }

    pub async fn set_model_limits(
        &self,
        id: &str,
        version: &str,
        limits: ModelLimits,
    ) -> Result<()> {
        let (guards, mut transaction) = self.channel_transaction().await?;
        let current = CurrentLimits::load(&mut transaction, id, version).await?;
        limits.validate()?;
        if current.limits == limits {
            transaction.commit().await?;
            return Ok(());
        }
        let (kind, endpoint) = current.protocol.channel_endpoint()?;
        let output = limits.max_output_tokens.map(to_i64).transpose()?;
        let (completion, anthropic) = if current.anthropic_column {
            (None, output)
        } else {
            (output, None)
        };
        let updated = sqlx::query(
            "INSERT INTO model_configs(
                model_hash, sort_order, display_name, group_name, model_type, base_url, use_full_url,
                tooltip_data, model_id, openai_endpoint, context_window_tokens, max_completion_tokens,
                anthropic_max_tokens, created_at_ms, updated_at_ms)
             SELECT member.model_hash, member.sort_order, member.model_id, channel.name, ?1,
                    channel.base_url, channel.use_full_url, member.model_id, member.model_id, ?2,
                    ?3, ?4, ?5, member.created_at_ms, ?6
             FROM channel_models AS member JOIN model_channels AS channel USING(channel_id)
             WHERE member.model_hash = ?7 AND member.selected = 1
             ON CONFLICT(model_hash) DO UPDATE SET
                context_window_tokens = excluded.context_window_tokens,
                max_completion_tokens = excluded.max_completion_tokens,
                anthropic_max_tokens = excluded.anthropic_max_tokens,
                updated_at_ms = MAX(model_configs.updated_at_ms + 1, excluded.updated_at_ms)",
        )
        .bind(kind.as_str())
        .bind(endpoint)
        .bind(limits.context_window_tokens.map(to_i64).transpose()?)
        .bind(completion)
        .bind(anthropic)
        .bind(now_ms())
        .bind(id)
        .execute(&mut *transaction)
        .await?;
        if updated.rows_affected() != 1 {
            return Err(Error::ModelRevoked);
        }
        publish_channel(&mut transaction, &current.channel_id).await?;
        self.commit_channel(guards, transaction, None).await
    }
}
