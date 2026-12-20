//! Persists model and provider configuration.
use std::{collections::HashSet, str::FromStr};

use sqlx::{sqlite::SqliteRow, Row, Sqlite, SqliteConnection, Transaction};
use zeroize::{Zeroize, Zeroizing};

use crate::{
    model::{
        config_hash, new_model_identity, normalize_model_input, ModelConfig, ModelConfigInput,
        ModelSummary, ModelType,
    },
    Error, Result,
};

use super::{
    channels::{grants, require_model_revision},
    credentials::CredentialStore,
    now_ms,
    settings::DEFAULT_MODEL_ID_KEY,
    ChannelGrant, Store,
};

#[cfg(test)]
mod credentials;
mod external;
#[cfg(test)]
mod ordering;
mod targets;

pub(crate) use external::PublicModel;
pub use targets::ModelLimits;

/// A single catalog snapshot. Only the gateway may access its connection data.
/// This must never be serialized as part of ModelInvocation or desktop state.
#[derive(Clone)]
pub struct ModelBinding {
    pub(crate) config: ModelConfig,
    pub(crate) generation: i64,
    pub(super) grant: Option<ChannelGrant>,
}

impl ModelBinding {
    async fn check_draft(&self, store: &Store, revision: Option<&str>) -> Result<()> {
        require_model_revision(
            &mut *store.pool.acquire().await?,
            self.config.channel_id.as_deref(),
            revision,
        )
        .await
    }

    pub(crate) fn require_destination(&self, kind: ModelType, base_url: &str) -> Result<()> {
        if kind != self.config.model_type || base_url.trim() != self.config.base_url {
            return Err(Error::Config(
                "enter a key for this address and model type".into(),
            ));
        }
        Ok(())
    }

    fn require_scope(&self, input: &ModelConfigInput) -> Result<()> {
        self.require_destination(input.model_type, &input.base_url)?;
        let endpoint = input.openai_endpoint.trim();
        let protocol = input.model_type.provider_type(if endpoint.is_empty() {
            crate::model::OPENAI_RESPONSES_ENDPOINT
        } else {
            endpoint
        });
        if self.config.provider_type() != protocol || self.config.use_full_url != input.use_full_url
        {
            return Err(Error::Config(
                "enter a key for this address and protocol".into(),
            ));
        }
        Ok(())
    }

    async fn check_current(&self, connection: &mut SqliteConnection) -> Result<()> {
        let current = Store::binding_on(connection, &self.config.model_hash)
            .await?
            .ok_or(Error::ModelRevoked)?;
        if current.generation != self.generation
            || current.config.credential_ref != self.config.credential_ref
            || current.config.channel_id != self.config.channel_id
            || current.config.updated_at_ms != self.config.updated_at_ms
        {
            return Err(Error::ModelRevoked);
        }
        Ok(())
    }
}

pub(super) const MODEL_COLUMNS: &str = r#"
    model_hash, sort_order, display_name, group_name, model_type, base_url, use_full_url, credential_ref, tooltip_data,
    model_id, reasoning_effort, openai_endpoint, openai_extra_params_enabled,
    openai_extra_params_json, custom_headers_enabled, custom_headers_json,
    anthropic_extra_params_enabled, anthropic_extra_params_json, context_window_tokens,
    max_completion_tokens, anthropic_max_tokens, anthropic_thinking_effort,
    thinking_budget_tokens, created_at_ms, updated_at_ms
"#;

pub(super) const MODEL_CATALOG: &str = "WITH channels AS (
    SELECT channel_id, name, base_url, updated_at_ms, protocol,
           CASE protocol WHEN 'anthropic' THEN 'anthropic' WHEN 'gemini' THEN 'gemini' ELSE 'openai' END AS model_type
    FROM model_channels
), catalog AS (
    SELECT model_hash, display_name, model_id, model_type, openai_endpoint,
           context_window_tokens, sort_order, 1 AS selected, base_url, NULL AS channel_id,
           updated_at_ms, 0 AS selection_generation, group_name
    FROM model_configs
    WHERE NOT EXISTS (
        SELECT 1 FROM channel_models WHERE channel_models.model_hash = model_configs.model_hash
    )
    UNION ALL
    SELECT channel_models.model_hash, COALESCE(model_configs.display_name, channel_models.model_id),
           channel_models.model_id, channels.model_type,
           CASE protocol WHEN 'openai-chat' THEN '/v1/chat/completions' WHEN 'openai-responses' THEN '/v1/responses' ELSE '' END,
           CASE WHEN model_configs.model_type = channels.model_type
                     AND model_configs.model_id = channel_models.model_id
                THEN model_configs.context_window_tokens
                ELSE channel_models.declared_context_window_tokens END,
           channel_models.sort_order, channel_models.selected,
           channels.base_url, channels.channel_id, channels.updated_at_ms,
           channel_models.selection_generation, channels.name
    FROM channel_models JOIN channels USING(channel_id)
    LEFT JOIN model_configs USING(model_hash)
)";

const CATALOG_ORDER: &str = "ORDER BY sort_order, display_name, model_hash";

const GRANTED: &str = "channel_id IS NULL OR EXISTS (
    SELECT 1 FROM channel_grants
    JOIN credentials USING(credential_ref)
    WHERE channel_grants.channel_id = catalog.channel_id AND channel_grants.status = 'enabled'
) AS granted";

const SUMMARY_COLUMNS: &str =
    "model_hash, display_name, model_id, model_type, openai_endpoint, context_window_tokens,
    EXISTS(SELECT 1 FROM service_settings
           WHERE setting_key = ? AND json_extract(value_json, '$') = model_hash) AS is_default";

fn summary(row: &SqliteRow) -> Result<ModelSummary> {
    let model_type = ModelType::from_str(row.try_get("model_type")?)?;
    Ok(ModelSummary {
        model_hash: row.try_get("model_hash")?,
        display_name: row.try_get("display_name")?,
        model_id: row.try_get("model_id")?,
        model_type,
        provider_type: model_type.provider_type(row.try_get("openai_endpoint")?),
        context_window_tokens: optional_u64(row, "context_window_tokens")?,
        is_default: row.try_get("is_default")?,
    })
}

impl Store {
    pub(crate) async fn model_summaries(&self) -> Result<Vec<ModelSummary>> {
        let mut connection = self.pool.acquire().await?;
        Self::summaries_on(&mut connection).await
    }

    pub(super) async fn summaries_on(
        connection: &mut SqliteConnection,
    ) -> Result<Vec<ModelSummary>> {
        let rows = sqlx::query(&format!(
            "{MODEL_CATALOG} SELECT {SUMMARY_COLUMNS} FROM catalog WHERE selected = 1 {CATALOG_ORDER}"
        ))
        .bind(DEFAULT_MODEL_ID_KEY)
        .fetch_all(connection)
        .await?;
        rows.iter().map(summary).collect()
    }

    async fn choices_on(connection: &mut SqliteConnection) -> Result<Vec<ModelSummary>> {
        let rows = sqlx::query(&format!(
            "{MODEL_CATALOG} SELECT {SUMMARY_COLUMNS}, selected
             FROM catalog {CATALOG_ORDER}"
        ))
        .bind(DEFAULT_MODEL_ID_KEY)
        .fetch_all(connection)
        .await?;
        let mut all = rows.iter().map(summary).collect::<Result<Vec<_>>>()?;
        ModelSummary::distinguish_names(&mut all);
        let mut models = Vec::with_capacity(all.len());
        for (row, model) in rows.iter().zip(all) {
            if row.try_get::<bool, _>("selected")? {
                models.push(model);
            }
        }
        Ok(models)
    }

    pub(crate) async fn model_choices(&self) -> Result<Vec<ModelSummary>> {
        Self::choices_on(&mut *self.pool.acquire().await?).await
    }

    pub async fn models(&self) -> Result<Vec<ModelConfig>> {
        Ok(self
            .model_bindings()
            .await?
            .into_iter()
            .map(|m| m.config)
            .collect())
    }

    pub(crate) async fn model_bindings(&self) -> Result<Vec<ModelBinding>> {
        let mut transaction = self.pool.begin().await?;
        let summaries = Self::summaries_on(&mut transaction).await?;
        let mut models = Vec::with_capacity(summaries.len());
        for summary in summaries {
            let binding = Self::binding_on(&mut transaction, &summary.model_hash)
                .await?
                .ok_or_else(|| Error::Store("selected model missing from catalog".into()))?;
            models.push(binding);
        }
        transaction.commit().await?;
        Ok(models)
    }

    pub async fn model(&self, hash: &str) -> Result<Option<ModelConfig>> {
        Ok(self
            .model_binding(hash)
            .await?
            .map(|binding| binding.config))
    }

    pub(crate) async fn model_binding(&self, hash: &str) -> Result<Option<ModelBinding>> {
        let mut transaction = self.pool.begin().await?;
        let binding = Self::binding_on(&mut transaction, hash).await?;
        transaction.commit().await?;
        Ok(binding)
    }

    pub(crate) async fn model_api_key(&self, binding: &ModelBinding) -> Result<String> {
        drop(self.authorize_binding(binding).await?);
        self.credentials
            .read(&binding.config.credential_ref)
            .await
            .map(|mut secret| std::mem::take(&mut *secret))
    }

    pub(crate) async fn authorize_discovery(
        &self,
        binding: &ModelBinding,
    ) -> Result<tokio::sync::RwLockReadGuard<'_, ()>> {
        let guard = self.model_access.read().await;
        binding
            .check_current(&mut *self.pool.acquire().await?)
            .await?;
        Ok(guard)
    }

    /// Read the client-visible catalog and just the selected destination together.
    pub(crate) async fn inference_catalog(
        &self,
        select: impl FnOnce(&[ModelSummary]) -> Option<&ModelSummary>,
    ) -> Result<(Vec<ModelSummary>, Option<ModelBinding>)> {
        let mut transaction = self.pool.begin().await?;
        let models = Self::summaries_on(&mut transaction).await?;
        let binding = if let Some(selected) = select(&models) {
            Some(
                Self::binding_on(&mut transaction, &selected.model_hash)
                    .await?
                    .ok_or(Error::ModelRevoked)?,
            )
        } else {
            None
        };
        transaction.commit().await?;
        Ok((models, binding))
    }

    /// Serialize the final authorization check with model edits. Release the
    /// guard after the first HTTP poll, before waiting for I/O or writing metrics.
    pub(crate) async fn authorize_send(
        &self,
        hash: &str,
        generation: i64,
    ) -> Result<tokio::sync::RwLockReadGuard<'_, ()>> {
        let guard = self.model_access.read().await;
        let allowed: bool = sqlx::query_scalar(
            "SELECT COALESCE(
                (SELECT selected = 1 AND selection_generation = ?2 FROM channel_models WHERE model_hash = ?1),
                ?2 = 0 AND EXISTS(SELECT 1 FROM model_configs WHERE model_hash = ?1)
            )",
        )
        .bind(hash)
        .bind(generation)
        .fetch_one(&self.pool)
        .await?;
        if !allowed {
            return Err(Error::ModelRevoked);
        }
        Ok(guard)
    }

    pub async fn create_model(&self, input: &ModelConfigInput) -> Result<ModelConfig> {
        let mut models = self.create_models(std::slice::from_ref(input)).await?;
        Ok(models.remove(0))
    }

    pub async fn create_models(&self, inputs: &[ModelConfigInput]) -> Result<Vec<ModelConfig>> {
        self.insert_models(inputs, None, None).await
    }

    pub(crate) async fn create_models_from(
        &self,
        source_hash: &str,
        inputs: &[ModelConfigInput],
        revision: Option<&str>,
    ) -> Result<Vec<ModelConfig>> {
        let source = self
            .model_binding(source_hash)
            .await?
            .ok_or(Error::ModelRevoked)?;
        self.insert_models(inputs, Some(&source), revision).await
    }

    async fn insert_models(
        &self,
        inputs: &[ModelConfigInput],
        source: Option<&ModelBinding>,
        revision: Option<&str>,
    ) -> Result<Vec<ModelConfig>> {
        if inputs.is_empty() {
            return Err(Error::Config("at least one model is required".into()));
        }
        let saved_key = if let Some(source) = source {
            source.check_draft(self, revision).await?;
            for input in inputs {
                source.require_scope(input)?;
                if source.config.channel_id.is_some()
                    && source.config.group_name != input.group_name
                {
                    return Err(Error::Config(
                        "enter a new key to create an independent model".into(),
                    ));
                }
                if !input.api_key.is_empty() {
                    return Err(Error::Config("choose a single credential source".into()));
                }
            }
            Some(Zeroizing::new(self.model_api_key(source).await?))
        } else {
            None
        };
        let mut normalized: Vec<(_, _, ModelConfigInput)> = Vec::with_capacity(inputs.len());
        let mut hashes = HashSet::with_capacity(inputs.len());
        for input in inputs {
            let mut draft = input.clone();
            if let Some(key) = &saved_key {
                draft.api_key.clone_from(key);
            }
            let input = normalize_model_input(&draft);
            draft.api_key.zeroize();
            let input = input?;
            let hash = config_hash(&input)?;
            let duplicate = !hashes.insert(hash.clone())
                || sqlx::query_scalar::<_, bool>(
                    "SELECT EXISTS(SELECT 1 FROM model_configs WHERE config_hash = ?)",
                )
                .bind(&hash)
                .fetch_one(&self.pool)
                .await?;
            if duplicate {
                for (_, _, item) in &mut normalized {
                    item.api_key.zeroize();
                }
                return Err(Error::Config("model configurations must be unique".into()));
            }
            normalized.push((new_model_identity(), hash, input));
        }
        let now = now_ms();
        let (guards, mut transaction) = self.channel_transaction().await?;
        if let Some(source) = source {
            source.check_current(&mut transaction).await?;
            require_model_revision(
                &mut transaction,
                source.config.channel_id.as_deref(),
                revision,
            )
            .await?;
        }
        let mut saved = Vec::with_capacity(normalized.len());
        for (model_id, hash, input) in &mut normalized {
            let reference = match source {
                Some(binding) => Ok(binding.config.credential_ref.clone()),
                None => {
                    self.credentials
                        .save_on(&mut transaction, &input.api_key)
                        .await
                }
            };
            input.api_key.zeroize();
            let reference = reference?;
            insert_model(&mut transaction, model_id, hash, input, &reference, now).await?;
            if let Some(channel) = source.and_then(|binding| binding.config.channel_id.as_deref()) {
                let member = sqlx::query(
                    "INSERT INTO channel_models(model_hash, channel_id, model_id, selected, sort_order, created_at_ms)
                     SELECT ?, channel_id, ?, 1, ?, ? FROM model_channels
                     WHERE channel_id = ? AND name = ? AND protocol = ? AND use_full_url = ?
                     ON CONFLICT(channel_id, model_id) DO NOTHING",
                )
                .bind(&*model_id)
                .bind(&input.model_id)
                .bind(input.sort_order)
                .bind(now)
                .bind(channel)
                .bind(&input.group_name)
                .bind(
                    input
                        .model_type
                        .provider_type(&input.openai_endpoint)
                        .as_str(),
                )
                .bind(input.use_full_url)
                .execute(&mut *transaction)
                .await?;
                if member.rows_affected() != 1 {
                    return Err(Error::Config(
                        "channel model must be unique within its channel".into(),
                    ));
                }
            }
            saved.push(
                Self::binding_on(&mut transaction, model_id)
                    .await?
                    .ok_or(Error::ModelRevoked)?
                    .config,
            );
        }
        if saved.is_empty() {
            transaction.commit().await?;
        } else {
            self.commit_channel(guards, transaction, None).await?;
        }
        Ok(saved)
    }

    pub async fn update_model(
        &self,
        current_hash: &str,
        input: &ModelConfigInput,
        revision: Option<&str>,
    ) -> Result<ModelConfig> {
        let current = self
            .model_binding(current_hash)
            .await?
            .ok_or_else(|| Error::RunNotFound(format!("model {current_hash}")))?;
        let mut draft = input.clone();
        let retain = draft.api_key.trim().is_empty();
        current.check_draft(self, revision).await?;
        if retain {
            current.require_scope(&draft)?;
            draft.api_key = self.model_api_key(&current).await?;
        }
        let input = normalize_model_input(&draft);
        draft.api_key.zeroize();
        let mut input = input?;
        let next_hash = config_hash(&input)?;
        let same_key = retain
            || (current.config.channel_id.is_some()
                && current.require_scope(&input).is_ok()
                && self.model_api_key(&current).await.is_ok_and(|mut key| {
                    let matches = key == input.api_key;
                    key.zeroize();
                    matches
                }));
        let now = now_ms();
        let (guards, mut transaction) = self.channel_transaction().await?;
        current.check_current(&mut transaction).await?;
        require_model_revision(
            &mut transaction,
            current.config.channel_id.as_deref(),
            revision,
        )
        .await?;
        let reference = if same_key {
            Ok(current.config.credential_ref.clone())
        } else {
            self.credentials
                .save_on(&mut transaction, &input.api_key)
                .await
        };
        input.api_key.zeroize();
        let reference = reference?;
        let mut cancel_channel = None;
        if let Some(channel_id) = &current.config.channel_id {
            let identity_hash = format!("{next_hash}:{current_hash}");
            cancel_channel = update_channel_model(
                &mut transaction,
                &self.credentials,
                &current.config,
                channel_id,
                &identity_hash,
                &input,
                &reference,
                now,
            )
            .await?;
        } else {
            let duplicate: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM model_configs WHERE config_hash = ? AND model_hash != ?)",
            )
            .bind(&next_hash)
            .bind(current_hash)
            .fetch_one(&mut *transaction)
            .await?;
            if duplicate {
                return Err(Error::Config("model configurations must be unique".into()));
            }
            update_model_config(
                &mut transaction,
                current_hash,
                &next_hash,
                &input,
                &reference,
                now,
            )
            .await?;
        }
        let updated = Self::binding_on(&mut transaction, current_hash)
            .await?
            .ok_or(Error::ModelRevoked)?;
        self.commit_channel(guards, transaction, cancel_channel)
            .await?;
        Ok(updated.config)
    }

    pub async fn delete_model(&self, hash: &str, revision: Option<&str>) -> Result<()> {
        let (guards, mut transaction) = self.channel_transaction().await?;
        let channel: Option<(String, bool)> =
            sqlx::query_as("SELECT channel_id, selected FROM channel_models WHERE model_hash = ?")
                .bind(hash)
                .fetch_optional(&mut *transaction)
                .await?;
        if channel.as_ref().is_some_and(|(_, selected)| !selected) {
            return Err(Error::RunNotFound(format!("model {hash}")));
        }
        require_model_revision(
            &mut transaction,
            channel.as_ref().map(|(id, _)| id.as_str()),
            revision,
        )
        .await?;
        let mut candidate_refs = Vec::new();
        if let Some(model_ref) = sqlx::query_scalar::<_, String>(
            "SELECT credential_ref FROM model_configs WHERE model_hash = ?",
        )
        .bind(hash)
        .fetch_optional(&mut *transaction)
        .await?
        {
            if !model_ref.is_empty() {
                candidate_refs.push(model_ref);
            }
        }
        if channel.is_some() {
            sqlx::query("DELETE FROM channel_models WHERE model_hash = ?")
                .bind(hash)
                .execute(&mut *transaction)
                .await?;
        }
        let result = sqlx::query("DELETE FROM model_configs WHERE model_hash = ?")
            .bind(hash)
            .execute(&mut *transaction)
            .await?;
        if result.rows_affected() != 1 && channel.is_none() {
            return Err(Error::RunNotFound(format!("model {hash}")));
        }
        let mut cancel_channel = None;
        if let Some((channel_id, _)) = channel {
            let empty: bool = sqlx::query_scalar(
                "SELECT NOT EXISTS(SELECT 1 FROM channel_models WHERE channel_id = ?)",
            )
            .bind(&channel_id)
            .fetch_one(&mut *transaction)
            .await?;
            if empty {
                let grant_refs: Vec<String> = sqlx::query_scalar(
                    "SELECT DISTINCT credential_ref FROM channel_grants WHERE channel_id = ?",
                )
                .bind(&channel_id)
                .fetch_all(&mut *transaction)
                .await?;
                candidate_refs.extend(grant_refs);
                sqlx::query("DELETE FROM model_channels WHERE channel_id = ?")
                    .bind(&channel_id)
                    .execute(&mut *transaction)
                    .await?;
                cancel_channel = Some(channel_id);
            }
        }
        candidate_refs.sort();
        candidate_refs.dedup();
        for old_ref in candidate_refs {
            self.credentials
                .delete_if_unreferenced_on(&mut transaction, &old_ref)
                .await?;
        }
        super::channels::selection::reconcile_default_model(&mut transaction, now_ms()).await?;
        self.commit_channel(guards, transaction, cancel_channel)
            .await
    }

    pub async fn reorder_models(&self, model_hashes: &[String]) -> Result<Vec<ModelConfig>> {
        self.reorder_model_catalog(None, model_hashes).await?;
        self.models().await
    }

    pub(crate) async fn reorder_model_catalog(
        &self,
        previous: Option<&[String]>,
        ordered: &[String],
    ) -> Result<()> {
        let _write = self.writes.lock().await;
        let mut transaction = self.pool.begin().await?;
        let catalog: Vec<(String, bool)> = sqlx::query_as(&format!(
            "{MODEL_CATALOG} SELECT model_hash, selected FROM catalog {CATALOG_ORDER}"
        ))
        .fetch_all(&mut *transaction)
        .await?;
        let current = catalog
            .iter()
            .filter_map(|(id, selected)| selected.then_some(id));
        let mut remaining = current.clone().collect::<HashSet<_>>();
        if previous.is_some_and(|snapshot| current.clone().ne(snapshot))
            || ordered.len() != remaining.len()
            || ordered.iter().any(|id| !remaining.remove(id))
        {
            return Err(Error::Config(
                "model configuration changed; refresh and try sorting again".into(),
            ));
        }
        if current.ne(ordered) {
            let mut active = ordered.iter();
            let slots = catalog
                .iter()
                .map(|(id, selected)| {
                    if *selected {
                        active.next().expect("validated active model count")
                    } else {
                        id
                    }
                })
                .collect::<Vec<_>>();
            let positions = serde_json::to_string(&slots)?;
            let channel_count = sqlx::query(
                "UPDATE channel_models SET sort_order = position.key + 1
                 FROM json_each(?) AS position WHERE model_hash = position.value",
            )
            .bind(&positions)
            .execute(&mut *transaction)
            .await?
            .rows_affected();
            let standalone_count = sqlx::query(
                "UPDATE model_configs SET sort_order = position.key + 1
                 FROM json_each(?) AS position WHERE model_hash = position.value
                 AND NOT EXISTS (SELECT 1 FROM channel_models WHERE model_hash = position.value)",
            )
            .bind(&positions)
            .execute(&mut *transaction)
            .await?
            .rows_affected();
            if channel_count + standalone_count != slots.len() as u64 {
                return Err(Error::Store("incomplete model order update".into()));
            }
        }
        transaction.commit().await?;
        Ok(())
    }
}

#[allow(clippy::too_many_arguments)]
async fn update_channel_model(
    transaction: &mut Transaction<'_, Sqlite>,
    credentials: &CredentialStore,
    current: &ModelConfig,
    channel_id: &str,
    next_hash: &str,
    input: &ModelConfigInput,
    reference: &str,
    now: i64,
) -> Result<Option<String>> {
    let model_hash = &current.model_hash;
    let protocol = input.model_type.provider_type(&input.openai_endpoint);
    let mut edited_channel = crate::model::ChannelInput {
        id: None,
        name: input.group_name.clone().unwrap_or_default(),
        protocol,
        base_url: input.base_url.clone(),
        use_full_url: input.use_full_url,
        api_key: String::new(),
    };
    edited_channel.validate()?;
    let destination_changed = current.provider_type() != protocol
        || current.base_url != edited_channel.base_url
        || current.use_full_url != edited_channel.use_full_url;
    let shared_settings_changed = current.group_name.as_ref() != Some(&edited_channel.name)
        || destination_changed
        || current.credential_ref != reference;
    let sibling_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM channel_models WHERE channel_id = ? AND model_hash != ?",
    )
    .bind(channel_id)
    .bind(model_hash)
    .fetch_one(&mut **transaction)
    .await?;

    let mut cancel_channel = None;
    if shared_settings_changed && sibling_count > 0 {
        if current.credential_ref == reference {
            return Err(Error::Config(
                "enter a new key to split a shared channel".into(),
            ));
        }
        let new_channel_id = uuid::Uuid::new_v4().to_string();
        sqlx::query(
            "INSERT INTO model_channels(channel_id, name, protocol, base_url, use_full_url,
                                        created_at_ms, updated_at_ms)
             VALUES(?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&new_channel_id)
        .bind(edited_channel.name)
        .bind(edited_channel.protocol.as_str())
        .bind(edited_channel.base_url)
        .bind(edited_channel.use_full_url)
        .bind(now)
        .bind(now)
        .execute(&mut **transaction)
        .await?;
        grants::replace(transaction, credentials, &new_channel_id, reference).await?;
        sqlx::query(
            "UPDATE channel_models SET channel_id = ?, model_id = ?, sort_order = ?
             WHERE model_hash = ?",
        )
        .bind(&new_channel_id)
        .bind(&input.model_id)
        .bind(input.sort_order)
        .bind(model_hash)
        .execute(&mut **transaction)
        .await?;
    } else {
        if current.credential_ref != reference {
            grants::replace(transaction, credentials, channel_id, reference).await?;
            cancel_channel = Some(channel_id.to_owned());
        }
        sqlx::query(
            "UPDATE model_channels SET name = ?, protocol = ?, base_url = ?, use_full_url = ?,
                                       updated_at_ms = MAX(updated_at_ms + 1, ?) WHERE channel_id = ?",
        )
        .bind(edited_channel.name)
        .bind(edited_channel.protocol.as_str())
        .bind(edited_channel.base_url)
        .bind(edited_channel.use_full_url)
        .bind(now)
        .bind(channel_id)
        .execute(&mut **transaction)
        .await?;
        sqlx::query("UPDATE channel_models SET model_id = ?, sort_order = ? WHERE model_hash = ?")
            .bind(&input.model_id)
            .bind(input.sort_order)
            .bind(model_hash)
            .execute(&mut **transaction)
            .await?;
    }

    let exists: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM model_configs WHERE model_hash = ?)")
            .bind(model_hash)
            .fetch_one(&mut **transaction)
            .await?;
    if exists {
        update_model_config(transaction, model_hash, next_hash, input, reference, now).await?;
    } else {
        insert_model(transaction, model_hash, next_hash, input, reference, now).await?;
    }
    Ok(cancel_channel)
}

async fn update_model_config(
    transaction: &mut Transaction<'_, Sqlite>,
    model_hash: &str,
    next_hash: &str,
    input: &ModelConfigInput,
    reference: &str,
    now: i64,
) -> Result<()> {
    let result = sqlx::query(
        r#"UPDATE model_configs SET
            config_hash = ?, sort_order = ?, display_name = ?, group_name = ?, model_type = ?, base_url = ?,
            use_full_url = ?, credential_ref = ?, tooltip_data = ?, model_id = ?, reasoning_effort = ?,
            openai_endpoint = ?, openai_extra_params_enabled = ?, openai_extra_params_json = ?,
            custom_headers_enabled = ?, custom_headers_json = ?,
            anthropic_extra_params_enabled = ?, anthropic_extra_params_json = ?,
            context_window_tokens = ?, max_completion_tokens = ?, anthropic_max_tokens = ?,
            anthropic_thinking_effort = ?, thinking_budget_tokens = ?, updated_at_ms = MAX(updated_at_ms + 1, ?)
        WHERE model_hash = ?"#,
    )
    .bind(next_hash)
    .bind(input.sort_order)
    .bind(&input.display_name)
    .bind(&input.group_name)
    .bind(input.model_type.as_str())
    .bind(&input.base_url)
    .bind(input.use_full_url)
    .bind(reference)
    .bind(&input.tooltip_data)
    .bind(&input.model_id)
    .bind(&input.reasoning_effort)
    .bind(&input.openai_endpoint)
    .bind(input.openai_extra_params_enabled)
    .bind(serde_json::to_string(&input.openai_extra_params)?)
    .bind(input.custom_headers_enabled)
    .bind(serde_json::to_string(&input.custom_headers)?)
    .bind(input.anthropic_extra_params_enabled)
    .bind(serde_json::to_string(&input.anthropic_extra_params)?)
    .bind(input.context_window_tokens.map(to_i64).transpose()?)
    .bind(input.max_completion_tokens.map(to_i64).transpose()?)
    .bind(input.anthropic_max_tokens.map(to_i64).transpose()?)
    .bind(&input.anthropic_thinking_effort)
    .bind(input.thinking_budget_tokens.map(to_i64).transpose()?)
    .bind(now)
    .bind(model_hash)
    .execute(&mut **transaction)
    .await?;
    if result.rows_affected() != 1 {
        return Err(Error::RunNotFound(format!("model {model_hash}")));
    }
    Ok(())
}

async fn insert_model(
    transaction: &mut Transaction<'_, Sqlite>,
    model_id: &str,
    config_hash: &str,
    input: &ModelConfigInput,
    reference: &str,
    now: i64,
) -> Result<()> {
    sqlx::query(
        r#"INSERT INTO model_configs(
            model_hash, sort_order, display_name, group_name, model_type, base_url, use_full_url, credential_ref, tooltip_data,
            model_id, reasoning_effort, openai_endpoint, openai_extra_params_enabled,
            openai_extra_params_json, custom_headers_enabled, custom_headers_json,
            anthropic_extra_params_enabled, anthropic_extra_params_json, context_window_tokens,
            max_completion_tokens, anthropic_max_tokens, anthropic_thinking_effort,
            thinking_budget_tokens, config_hash, created_at_ms, updated_at_ms
        ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)"#,
    )
    .bind(model_id)
    .bind(input.sort_order)
    .bind(&input.display_name)
    .bind(&input.group_name)
    .bind(input.model_type.as_str())
    .bind(&input.base_url)
    .bind(input.use_full_url)
    .bind(reference)
    .bind(&input.tooltip_data)
    .bind(&input.model_id)
    .bind(&input.reasoning_effort)
    .bind(&input.openai_endpoint)
    .bind(input.openai_extra_params_enabled)
    .bind(serde_json::to_string(&input.openai_extra_params)?)
    .bind(input.custom_headers_enabled)
    .bind(serde_json::to_string(&input.custom_headers)?)
    .bind(input.anthropic_extra_params_enabled)
    .bind(serde_json::to_string(&input.anthropic_extra_params)?)
    .bind(input.context_window_tokens.map(to_i64).transpose()?)
    .bind(input.max_completion_tokens.map(to_i64).transpose()?)
    .bind(input.anthropic_max_tokens.map(to_i64).transpose()?)
    .bind(&input.anthropic_thinking_effort)
    .bind(input.thinking_budget_tokens.map(to_i64).transpose()?)
    .bind(config_hash)
    .bind(now)
    .bind(now)
    .execute(&mut **transaction)
    .await?;
    Ok(())
}

pub(super) fn model_from_row(row: sqlx::sqlite::SqliteRow) -> Result<ModelConfig> {
    Ok(ModelConfig {
        model_hash: row.try_get("model_hash")?,
        sort_order: row.try_get("sort_order")?,
        display_name: row.try_get("display_name")?,
        group_name: row.try_get("group_name")?,
        model_type: ModelType::from_str(row.try_get("model_type")?)?,
        base_url: row.try_get("base_url")?,
        use_full_url: row.try_get("use_full_url")?,
        credential_ref: row.try_get("credential_ref")?,
        channel_id: None,
        tooltip_data: row.try_get("tooltip_data")?,
        model_id: row.try_get("model_id")?,
        reasoning_effort: row.try_get("reasoning_effort")?,
        openai_endpoint: row.try_get("openai_endpoint")?,
        openai_extra_params_enabled: row.try_get("openai_extra_params_enabled")?,
        openai_extra_params: serde_json::from_str(
            row.try_get::<String, _>("openai_extra_params_json")?
                .as_str(),
        )?,
        custom_headers_enabled: row.try_get("custom_headers_enabled")?,
        custom_headers: serde_json::from_str(
            row.try_get::<String, _>("custom_headers_json")?.as_str(),
        )?,
        anthropic_extra_params_enabled: row.try_get("anthropic_extra_params_enabled")?,
        anthropic_extra_params: serde_json::from_str(
            row.try_get::<String, _>("anthropic_extra_params_json")?
                .as_str(),
        )?,
        context_window_tokens: optional_u64(&row, "context_window_tokens")?,
        max_completion_tokens: optional_u64(&row, "max_completion_tokens")?,
        anthropic_max_tokens: optional_u64(&row, "anthropic_max_tokens")?,
        anthropic_thinking_effort: row.try_get("anthropic_thinking_effort")?,
        thinking_budget_tokens: optional_u64(&row, "thinking_budget_tokens")?,
        created_at_ms: row.try_get("created_at_ms")?,
        updated_at_ms: row.try_get("updated_at_ms")?,
    })
}

pub(super) fn optional_u64(row: &sqlx::sqlite::SqliteRow, column: &str) -> Result<Option<u64>> {
    row.try_get::<Option<i64>, _>(column)?
        .map(|value| {
            u64::try_from(value).map_err(|_| Error::Config(format!("{column} cannot be negative")))
        })
        .transpose()
}

fn to_i64(value: u64) -> Result<i64> {
    i64::try_from(value).map_err(|_| Error::Config("token value is too large".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn model_input(group_name: Option<&str>) -> ModelConfigInput {
        ModelConfigInput {
            sort_order: 0,
            display_name: "Test Model".into(),
            group_name: group_name.map(String::from),
            model_type: ModelType::OpenAi,
            base_url: "https://example.com/v1/chat/completions".into(),
            use_full_url: true,
            api_key: "test-key".into(),
            tooltip_data: "Test Model".into(),
            model_id: "test-model".into(),
            reasoning_effort: None,
            openai_endpoint: crate::model::OPENAI_CHAT_ENDPOINT.into(),
            openai_extra_params_enabled: false,
            openai_extra_params: serde_json::json!({}),
            custom_headers_enabled: false,
            custom_headers: serde_json::json!({}),
            anthropic_extra_params_enabled: false,
            anthropic_extra_params: serde_json::json!({}),
            context_window_tokens: None,
            max_completion_tokens: None,
            anthropic_max_tokens: None,
            anthropic_thinking_effort: None,
            thinking_budget_tokens: None,
        }
    }

    #[tokio::test]
    async fn inference_catalog_preserves_the_selected_protocol_and_context_window() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::connect(&format!(
            "sqlite://{}",
            directory.path().join("test.db").display()
        ))
        .await
        .unwrap();
        let mut input = model_input(None);
        input.context_window_tokens = Some(128_000);
        let saved = store.create_model(&input).await.unwrap();
        store
            .set_default_model_id(Some(&saved.model_hash))
            .await
            .unwrap();
        let summaries = store.model_summaries().await.unwrap();
        assert_eq!(summaries.len(), 1);
        let summary = &summaries[0];
        assert_eq!(summary.model_hash, saved.model_hash);
        assert_eq!(summary.model_type, ModelType::OpenAi);
        assert_eq!(
            summary.provider_type,
            crate::model::ProviderType::OpenAiChat
        );
        assert_eq!(summary.context_window_tokens, Some(128_000));
        assert!(summary.is_default);
    }

    /// 分组名是纯展示字段:入库时去除首尾空白、空串归一为 NULL,
    /// 更新分组名不得改变模型身份哈希。
    #[tokio::test]
    async fn group_name_round_trips_without_changing_model_identity() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::connect(&format!(
            "sqlite://{}",
            directory.path().join("test.db").display()
        ))
        .await
        .unwrap();

        let created = store
            .create_model(&model_input(Some("  My Group  ")))
            .await
            .unwrap();
        assert_eq!(created.group_name.as_deref(), Some("My Group"));

        let renamed = store
            .update_model(&created.model_hash, &model_input(Some("Renamed")), None)
            .await
            .unwrap();
        assert_eq!(renamed.model_hash, created.model_hash);
        assert_eq!(renamed.group_name.as_deref(), Some("Renamed"));

        let cleared = store
            .update_model(&created.model_hash, &model_input(Some("   ")), None)
            .await
            .unwrap();
        assert_eq!(cleared.model_hash, created.model_hash);
        assert_eq!(cleared.group_name, None);
    }

    #[tokio::test]
    async fn editing_a_model_keeps_its_identity_and_rejects_duplicate_configs() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::connect(&format!(
            "sqlite://{}",
            directory.path().join("test.db").display()
        ))
        .await
        .unwrap();

        let first = store.create_model(&model_input(None)).await.unwrap();
        let mut second_input = model_input(None);
        second_input.model_id = "second-model".into();
        let second = store.create_model(&second_input).await.unwrap();
        assert_ne!(first.model_hash, second.model_hash);

        let mut edited = model_input(None);
        edited.api_key = "rotated-key".into();
        edited.display_name = "Renamed".into();
        let updated = store
            .update_model(&first.model_hash, &edited, None)
            .await
            .unwrap();
        assert_eq!(updated.model_hash, first.model_hash);
        assert_ne!(updated.credential_ref, first.credential_ref);
        assert!(
            store
                .credentials
                .read(&updated.credential_ref)
                .await
                .unwrap()
                .as_str()
                == "rotated-key"
        );
        assert_eq!(updated.display_name, "Renamed");

        assert!(store.create_model(&edited).await.is_err());
        assert!(store
            .update_model(&second.model_hash, &edited, None)
            .await
            .is_err());
    }

    #[tokio::test]
    async fn deleting_the_default_model_clears_the_setting() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::connect(&format!(
            "sqlite://{}",
            directory.path().join("test.db").display()
        ))
        .await
        .unwrap();

        let model = store.create_model(&model_input(None)).await.unwrap();
        store
            .set_default_model_id(Some(&model.model_hash))
            .await
            .unwrap();
        assert_eq!(
            store.default_model_id().await.unwrap().as_deref(),
            Some(model.model_hash.as_str())
        );

        store.delete_model(&model.model_hash, None).await.unwrap();
        assert_eq!(store.default_model_id().await.unwrap(), None);
        assert_eq!(store.credentials.count().await, 0);
    }

    #[tokio::test]
    async fn editing_a_channel_model_preserves_identity_and_siblings() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::connect(&format!(
            "sqlite://{}",
            directory.path().join("test.db").display()
        ))
        .await
        .unwrap();
        let channel = crate::model::ChannelInput {
            id: None,
            name: "Shared channel".into(),
            protocol: crate::model::ProviderType::OpenAiChat,
            base_url: "https://example.com/v1".into(),
            use_full_url: false,
            api_key: "shared-key".into(),
        };
        store
            .save_channel(channel, &["first-model".into(), "second-model".into()])
            .await
            .unwrap();
        let first = store
            .models()
            .await
            .unwrap()
            .into_iter()
            .find(|model| model.model_id == "first-model")
            .unwrap();
        let second = store
            .models()
            .await
            .unwrap()
            .into_iter()
            .find(|model| model.model_id == "second-model")
            .unwrap();
        store
            .set_default_model_id(Some(&first.model_hash))
            .await
            .unwrap();

        let mut edited = model_input(Some("Shared channel"));
        edited.sort_order = 7;
        edited.display_name = "Renamed first".into();
        edited.tooltip_data = "first notes".into();
        edited.model_id = "renamed-model".into();
        edited.base_url = "https://example.com/v1".into();
        edited.use_full_url = false;
        edited.api_key = "shared-key".into();
        let revision = store.channel_catalog().await.unwrap().0.remove(0).revision;
        let updated = store
            .update_model(&first.model_hash, &edited, Some(&revision))
            .await
            .unwrap();
        assert_eq!(updated.model_hash, first.model_hash);
        assert_eq!(updated.display_name, "Renamed first");
        assert_eq!(updated.model_id, "renamed-model");
        assert_eq!(updated.sort_order, 7);
        assert_eq!(
            store.default_model_id().await.unwrap().as_deref(),
            Some(first.model_hash.as_str())
        );

        let sibling = store.model(&second.model_hash).await.unwrap().unwrap();
        assert_eq!(sibling.model_id, "second-model");
        assert_eq!(sibling.base_url, "https://example.com/v1");
        assert_eq!(sibling.credential_ref, updated.credential_ref);
        assert!(
            store
                .credentials
                .read(&sibling.credential_ref)
                .await
                .unwrap()
                .as_str()
                == "shared-key"
        );
        assert_eq!(store.models().await.unwrap().len(), 2);
    }

    #[tokio::test]
    async fn editing_channel_settings_splits_a_shared_channel() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::connect(&format!(
            "sqlite://{}",
            directory.path().join("test.db").display()
        ))
        .await
        .unwrap();
        store
            .save_channel(
                crate::model::ChannelInput {
                    id: None,
                    name: "Shared channel".into(),
                    protocol: crate::model::ProviderType::OpenAiChat,
                    base_url: "https://example.com/v1".into(),
                    use_full_url: false,
                    api_key: "shared-key".into(),
                },
                &["first-model".into(), "second-model".into()],
            )
            .await
            .unwrap();
        let models = store.models().await.unwrap();
        let first = models
            .iter()
            .find(|model| model.model_id == "first-model")
            .unwrap();
        let second = models
            .iter()
            .find(|model| model.model_id == "second-model")
            .unwrap();
        let first_id = first.model_hash.clone();
        let second_id = second.model_hash.clone();
        let mut edited = model_input(Some("Separate channel"));
        edited.model_id = first.model_id.clone();
        edited.display_name = first.display_name.clone();
        edited.tooltip_data = first.tooltip_data.clone();
        edited.base_url = "https://other.example/v1".into();
        edited.use_full_url = false;
        edited.api_key = "other-key".into();

        let revision = store.channel_catalog().await.unwrap().0.remove(0).revision;
        store
            .update_model(&first_id, &edited, Some(&revision))
            .await
            .unwrap();

        let first = store.model(&first_id).await.unwrap().unwrap();
        let second = store.model(&second_id).await.unwrap().unwrap();
        assert_eq!(first.base_url, "https://other.example/v1");
        assert!(
            store
                .credentials
                .read(&first.credential_ref)
                .await
                .unwrap()
                .as_str()
                == "other-key"
        );
        assert_eq!(second.base_url, "https://example.com/v1");
        assert!(
            store
                .credentials
                .read(&second.credential_ref)
                .await
                .unwrap()
                .as_str()
                == "shared-key"
        );
        let (channels, _) = store.channel_catalog().await.unwrap();
        assert_eq!(channels.len(), 2);
    }

    #[tokio::test]
    async fn deleting_a_channel_model_preserves_call_history_and_clears_its_default() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::connect(&format!(
            "sqlite://{}",
            directory.path().join("test.db").display()
        ))
        .await
        .unwrap();
        store
            .save_channel(
                crate::model::ChannelInput {
                    id: None,
                    name: "Delete channel".into(),
                    protocol: crate::model::ProviderType::OpenAiChat,
                    base_url: "https://example.com/v1".into(),
                    use_full_url: false,
                    api_key: "key".into(),
                },
                &["delete-model".into()],
            )
            .await
            .unwrap();
        let model = store.models().await.unwrap().remove(0);
        store
            .set_default_model_id(Some(&model.model_hash))
            .await
            .unwrap();
        store
            .start_llm_call(&crate::model::NewLlmCall {
                call_id: "call-before-delete".into(),
                run_id: "run-before-delete".into(),
                conversation_id: "conversation-before-delete".into(),
                provider_call_index: 0,
                selection_reason: None,
                model_hash: model.model_hash.clone(),
                provider_type: crate::model::ProviderType::OpenAiChat,
                provider_url: model.base_url.clone(),
                request_type: crate::model::ProviderType::OpenAiChat,
                request_url: model.request_url().unwrap(),
                model_id: model.model_id.clone(),
                display_name: model.display_name.clone(),
                reasoning_effort: None,
                fast: false,
                context_window_tokens: None,
                message_count: 0,
                tool_count: 0,
                detailed: false,
            })
            .await
            .unwrap();

        let revision = store.channel_catalog().await.unwrap().0.remove(0).revision;
        store
            .delete_model(&model.model_hash, Some(&revision))
            .await
            .unwrap();

        let history_hash: String = sqlx::query_scalar(
            "SELECT model_hash FROM llm_calls WHERE call_id = 'call-before-delete'",
        )
        .fetch_one(store.pool())
        .await
        .unwrap();
        assert_eq!(history_hash, model.model_hash);
        assert_eq!(store.default_model_id().await.unwrap(), None);
        assert!(store.model(&model.model_hash).await.unwrap().is_none());
        assert!(store.channel_catalog().await.unwrap().0.is_empty());
        assert_eq!(store.credentials.count().await, 0);
    }
}
