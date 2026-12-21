mod access;
pub(super) mod grants;
pub(super) mod selection;

pub(super) use access::GrantRuntime;
pub(crate) use access::{ChannelGrant, ModelAccess};

use std::collections::{BTreeMap, BTreeSet};

use serde_json::json;
use sha2::{Digest, Sha256};
use sqlx::{sqlite::SqliteRow, Row, Sqlite, SqliteConnection, Transaction};
use tokio::sync::{OwnedMutexGuard, OwnedRwLockWriteGuard};
use zeroize::Zeroize;

use super::{
    models::{MODEL_CATALOG, MODEL_COLUMNS},
    now_ms, ModelBinding, Store,
};
use crate::{
    model::{
        new_model_identity, CatalogModel, ChannelInput, ChannelModel, ChannelSummary, ModelConfig,
        ProviderType,
    },
    Error, Result,
};

const CHANNEL_MODEL: &str =
    "SELECT model_hash, model_id, sort_order, channel_models.created_at_ms, selected, selection_generation,
    channel_models.declared_context_window_tokens,
    model_channels.channel_id, name, protocol, base_url, use_full_url, updated_at_ms, grant_id, credential_ref, generation
    FROM channel_models JOIN model_channels USING(channel_id)
    LEFT JOIN channel_grants ON channel_grants.channel_id = model_channels.channel_id AND status = 'enabled'
    WHERE model_hash = ?
    ORDER BY grant_id DESC LIMIT 1";

const CHANNELS: &str =
    "SELECT channel_id, name, base_url, protocol, use_full_url, updated_at_ms,
        (SELECT json_group_array(json_array(model_hash, model_id, selected, selection_generation) ORDER BY model_id)
         FROM channel_models AS member WHERE member.channel_id = model_channels.channel_id) AS members,
        EXISTS(SELECT 1 FROM channel_grants AS grants
               JOIN credentials USING(credential_ref)
               WHERE grants.channel_id = model_channels.channel_id AND grants.status = 'enabled') AS has_enabled_grant
     FROM model_channels";

#[derive(sqlx::FromRow, serde::Serialize)]
struct ChannelRevision {
    channel_id: String,
    name: String,
    base_url: String,
    protocol: String,
    use_full_url: bool,
    updated_at_ms: i64,
    members: String,
    #[serde(skip)]
    has_enabled_grant: bool,
}

impl ChannelRevision {
    fn revision(&self) -> Result<String> {
        Ok(hex::encode(Sha256::digest(serde_json::to_vec(self)?)))
    }

    fn require_revision(&self, expected: &str) -> Result<()> {
        if self.revision()? != expected {
            return Err(Error::Config(
                "channel changed; refresh and confirm the destination again".into(),
            ));
        }
        Ok(())
    }

    fn matches_destination(&self, input: &ChannelInput) -> bool {
        self.base_url == input.base_url
            && self.protocol == input.protocol.as_str()
            && self.use_full_url == input.use_full_url
    }

    fn summary(self) -> Result<ChannelSummary> {
        let members: Vec<(String, String, i64, i64)> = serde_json::from_str(&self.members)?;
        Ok(ChannelSummary {
            revision: self.revision()?,
            has_enabled_grant: self.has_enabled_grant,
            id: self.channel_id,
            name: self.name,
            protocol: self.protocol.parse()?,
            base_url: self.base_url,
            use_full_url: self.use_full_url,
            models: members
                .into_iter()
                .map(|(id, model, selected, _)| ChannelModel {
                    id,
                    model,
                    selected: selected == 1,
                })
                .collect(),
        })
    }
}

async fn channel_revision(connection: &mut SqliteConnection, id: &str) -> Result<ChannelRevision> {
    sqlx::query_as(&format!("{CHANNELS} WHERE channel_id = ?"))
        .bind(id)
        .fetch_optional(connection)
        .await?
        .ok_or_else(|| Error::Config("unknown channel".into()))
}

pub(super) async fn require_model_revision(
    connection: &mut SqliteConnection,
    channel: Option<&str>,
    expected: Option<&str>,
) -> Result<()> {
    match (channel, expected) {
        (None, None) => Ok(()),
        (Some(id), Some(revision)) => channel_revision(connection, id)
            .await?
            .require_revision(revision),
        _ => Err(Error::Config(
            "expected the original channel revision".into(),
        )),
    }
}

fn validate_draft(input: &ChannelInput, revision: &str) -> Result<()> {
    if input.id.is_none() != revision.is_empty() {
        return Err(Error::Config(
            "expected the original channel revision".into(),
        ));
    }
    Ok(())
}

pub(super) async fn publish_channel(connection: &mut SqliteConnection, id: &str) -> Result<()> {
    let updated = sqlx::query(
        "UPDATE model_channels SET updated_at_ms = MAX(updated_at_ms + 1, ?) WHERE channel_id = ?",
    )
    .bind(now_ms())
    .bind(id)
    .execute(connection)
    .await?;
    if updated.rows_affected() != 1 {
        return Err(Error::Config("unknown channel".into()));
    }
    Ok(())
}

type ChannelGuards = (OwnedRwLockWriteGuard<()>, OwnedMutexGuard<()>);

impl Store {
    pub(crate) async fn require_channel_revision(&self, id: &str, revision: &str) -> Result<()> {
        channel_revision(&mut *self.pool.acquire().await?, id)
            .await?
            .require_revision(revision)
    }

    pub(super) async fn channel_transaction(
        &self,
    ) -> Result<(ChannelGuards, Transaction<'static, Sqlite>)> {
        let access = self.model_access.clone().write_owned().await;
        let write = self.writes.lock_owned().await;
        Ok(((access, write), self.pool.begin().await?))
    }

    pub(super) async fn commit_channel(
        &self,
        guards: ChannelGuards,
        transaction: Transaction<'static, Sqlite>,
        cancel_channel: Option<String>,
    ) -> Result<()> {
        let runtime = self.grant_runtime.clone();
        let changes = self.call_changes.clone();
        self.pending_cancellations
            .spawn(async move {
                let _guards = guards;
                transaction.commit().await?;
                if let Some(channel_id) = cancel_channel {
                    runtime.cancel_channel(&channel_id);
                }
                changes.send_replace(());
                Ok(())
            })
            .await
            .map_err(|_| Error::Store("channel commit interrupted".into()))?
    }

    pub(crate) async fn channel_catalog(&self) -> Result<(Vec<ChannelSummary>, Vec<CatalogModel>)> {
        let mut transaction = self.pool.begin().await?;
        let channels = sqlx::query_as::<_, ChannelRevision>(&format!(
            "{CHANNELS} ORDER BY created_at_ms, channel_id"
        ))
        .fetch_all(&mut *transaction)
        .await?
        .into_iter()
        .map(ChannelRevision::summary)
        .collect::<Result<Vec<_>>>()?;
        let models = Self::catalog_models_on(&mut transaction).await?;
        transaction.commit().await?;
        Ok((channels, models))
    }

    #[cfg(test)]
    pub(crate) async fn save_channel(&self, input: ChannelInput, models: &[String]) -> Result<()> {
        let revision = match input.id.as_deref() {
            Some(id) => channel_revision(&mut *self.pool.acquire().await?, id)
                .await?
                .revision()?,
            None => String::new(),
        };
        self.save_channel_draft(input, models, &revision, &BTreeMap::new())
            .await
    }

    pub(crate) async fn save_channel_draft(
        &self,
        mut input: ChannelInput,
        models: &[String],
        revision: &str,
        declared_contexts: &BTreeMap<String, u64>,
    ) -> Result<()> {
        validate_draft(&input, revision)?;
        input.validate()?;
        let selected_models: BTreeSet<_> = models.iter().map(|model| model.trim()).collect();
        if selected_models.len() != models.len()
            || selected_models.iter().any(|model| {
                model.is_empty() || model.len() > 512 || model.chars().any(char::is_control)
            })
        {
            return Err(Error::Config("invalid channel model selection".into()));
        }
        if selected_models.is_empty() && input.id.is_none() {
            return Err(Error::Config("select at least one model".into()));
        }
        let mut to_insert = selected_models.clone();
        let (guards, mut transaction) = self.channel_transaction().await?;
        let now = now_ms();
        let mut cancel = None;
        let id = match input.id.take() {
            None => {
                if input.api_key.is_empty() {
                    return Err(Error::Config("missing channel key or models".into()));
                }
                let reference = self
                    .credentials
                    .save_on(&mut transaction, &input.api_key)
                    .await;
                input.api_key.zeroize();
                let reference = reference?;
                let id = uuid::Uuid::new_v4().to_string();
                sqlx::query(
                    "INSERT INTO model_channels(channel_id, name, protocol, base_url, use_full_url,
                                                created_at_ms, updated_at_ms) VALUES(?, ?, ?, ?, ?, ?, ?)",
                )
                .bind(&id)
                .bind(&input.name)
                .bind(input.protocol.as_str())
                .bind(&input.base_url)
                .bind(input.use_full_url)
                .bind(now)
                .bind(now)
                .execute(&mut *transaction)
                .await?;
                grants::replace(&mut transaction, &self.credentials, &id, &reference).await?;
                id
            }
            Some(id) => {
                let previous = channel_revision(&mut transaction, &id).await?;
                previous.require_revision(revision)?;
                let changed = !previous.matches_destination(&input);
                if !input.api_key.is_empty() {
                    let reference = self
                        .credentials
                        .save_on(&mut transaction, &input.api_key)
                        .await;
                    input.api_key.zeroize();
                    let reference = reference?;
                    grants::replace(&mut transaction, &self.credentials, &id, &reference).await?;
                    cancel = Some(id.clone());
                } else if changed {
                    return Err(Error::Config(
                        "enter a key for this address and protocol".into(),
                    ));
                }
                if changed {
                    sqlx::query(
                        "UPDATE model_configs SET custom_headers_enabled = 0
                         WHERE custom_headers_enabled <> 0 AND model_hash IN
                           (SELECT model_hash FROM channel_models WHERE channel_id = ?)",
                    )
                    .bind(&id)
                    .execute(&mut *transaction)
                    .await?;
                    sqlx::query(
                        "UPDATE channel_models SET declared_context_window_tokens = NULL
                         WHERE channel_id = ?1",
                    )
                    .bind(&id)
                    .execute(&mut *transaction)
                    .await?;
                }
                let updated = sqlx::query(
                    "UPDATE model_channels SET name = ?1, protocol = ?2,
                        use_full_url = ?3, base_url = ?4, updated_at_ms = MAX(updated_at_ms + 1, ?5)
                     WHERE channel_id = ?6",
                )
                .bind(&input.name)
                .bind(input.protocol.as_str())
                .bind(input.use_full_url)
                .bind(&input.base_url)
                .bind(now)
                .bind(&id)
                .execute(&mut *transaction)
                .await?;
                if updated.rows_affected() != 1 {
                    return Err(Error::Config("unknown channel".into()));
                }
                let current: Vec<(String, String, bool)> = sqlx::query_as(
                    "SELECT model_hash, model_id, selected FROM channel_models WHERE channel_id = ?",
                )
                .bind(&id)
                .fetch_all(&mut *transaction)
                .await?;
                let mut enable = Vec::new();
                let mut disable = Vec::new();
                for (hash, model, enabled) in current {
                    match (enabled, to_insert.remove(model.as_str())) {
                        (true, false) => disable.push(hash),
                        (false, true) => enable.push(hash),
                        _ => {}
                    }
                }
                selection::apply(&mut transaction, &disable, false).await?;
                selection::apply(&mut transaction, &enable, true).await?;
                id
            }
        };
        if !to_insert.is_empty() {
            let mut last_position: i64 = sqlx::query_scalar(&format!(
                "{MODEL_CATALOG} SELECT COALESCE(MAX(sort_order), 0) FROM catalog"
            ))
            .fetch_one(&mut *transaction)
            .await?;
            for model in to_insert {
                last_position = last_position
                    .checked_add(1)
                    .ok_or_else(|| Error::Config("model order exhausted".into()))?;
                sqlx::query(
                    "INSERT INTO channel_models(model_hash, channel_id, model_id, selected, sort_order, created_at_ms)
                     VALUES(?, ?, ?, 1, ?, ?)",
                )
                .bind(format!("ch_{}", new_model_identity()))
                .bind(&id)
                .bind(model)
                .bind(last_position)
                .bind(now)
                .execute(&mut *transaction)
                .await?;
            }
        }
        for (raw_model_id, &tokens) in declared_contexts {
            let model_id = raw_model_id.trim();
            if model_id.is_empty()
                || !selected_models.contains(model_id)
                || !(1..=i32::MAX as u64).contains(&tokens)
            {
                continue;
            }
            sqlx::query(
                "UPDATE channel_models
                 SET declared_context_window_tokens = ?1
                 WHERE channel_id = ?2 AND model_id = ?3 AND selected = 1",
            )
            .bind(tokens as i64)
            .bind(&id)
            .bind(model_id)
            .execute(&mut *transaction)
            .await?;
        }
        selection::reconcile_default_model(&mut transaction, now).await?;
        self.commit_channel(guards, transaction, cancel).await
    }

    pub async fn delete_channel(&self, id: &str, revision: &str) -> Result<()> {
        let id = id.trim();
        let revision = revision.trim();
        if id.is_empty() {
            return Err(Error::Config("unknown channel".into()));
        }
        if revision.is_empty() {
            return Err(Error::Config(
                "expected the original channel revision".into(),
            ));
        }
        let (guards, mut transaction) = self.channel_transaction().await?;
        channel_revision(&mut transaction, id)
            .await?
            .require_revision(revision)?;
        let model_hashes: Vec<String> =
            sqlx::query_scalar("SELECT model_hash FROM channel_models WHERE channel_id = ?")
                .bind(id)
                .fetch_all(&mut *transaction)
                .await?;
        let mut candidate_refs: Vec<String> = sqlx::query_scalar(
            "SELECT DISTINCT credential_ref FROM channel_grants WHERE channel_id = ?",
        )
        .bind(id)
        .fetch_all(&mut *transaction)
        .await?;
        for hash in &model_hashes {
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
        }
        sqlx::query("DELETE FROM channel_models WHERE channel_id = ?")
            .bind(id)
            .execute(&mut *transaction)
            .await?;
        for hash in &model_hashes {
            sqlx::query("DELETE FROM model_configs WHERE model_hash = ?")
                .bind(hash)
                .execute(&mut *transaction)
                .await?;
        }
        sqlx::query("DELETE FROM model_channels WHERE channel_id = ?")
            .bind(id)
            .execute(&mut *transaction)
            .await?;
        candidate_refs.sort();
        candidate_refs.dedup();
        for old_ref in candidate_refs {
            self.credentials
                .delete_if_unreferenced_on(&mut transaction, &old_ref)
                .await?;
        }
        selection::reconcile_default_model(&mut transaction, now_ms()).await?;
        self.commit_channel(guards, transaction, Some(id.to_owned()))
            .await
    }

    pub(super) async fn binding_on(
        connection: &mut SqliteConnection,
        id: &str,
    ) -> Result<Option<ModelBinding>> {
        let row = sqlx::query(CHANNEL_MODEL)
            .bind(id)
            .fetch_optional(&mut *connection)
            .await?;
        if let Some(row) = &row {
            if !row.try_get::<bool, _>("selected")? {
                return Ok(None);
            }
        }
        let legacy = sqlx::query(&format!(
            "SELECT {MODEL_COLUMNS} FROM model_configs WHERE model_hash = ?"
        ))
        .bind(id)
        .fetch_optional(connection)
        .await?
        .map(super::models::model_from_row)
        .transpose()?;
        let Some(row) = row else {
            return Ok(legacy.map(|config| ModelBinding {
                config,
                generation: 0,
                grant: None,
            }));
        };
        let generation = row.try_get("selection_generation")?;
        let grant = ChannelGrant::from_optional_row(&row)?;
        let mut channel = config(&row)?;
        let declared_context_window_tokens =
            super::models::optional_u64(&row, "declared_context_window_tokens")?;
        if let Some(legacy) = legacy {
            if legacy.base_url == channel.base_url
                && legacy.use_full_url == channel.use_full_url
                && legacy.provider_type() == channel.provider_type()
            {
                channel.custom_headers_enabled = legacy.custom_headers_enabled;
                channel.custom_headers = legacy.custom_headers;
            }
            channel.display_name = legacy.display_name;
            channel.tooltip_data = legacy.tooltip_data;
            channel.created_at_ms = legacy.created_at_ms;
            if legacy.model_type == channel.model_type && legacy.model_id == channel.model_id {
                channel.reasoning_effort = legacy.reasoning_effort;
                channel.openai_extra_params_enabled = legacy.openai_extra_params_enabled;
                channel.openai_extra_params = legacy.openai_extra_params;
                channel.anthropic_extra_params_enabled = legacy.anthropic_extra_params_enabled;
                channel.anthropic_extra_params = legacy.anthropic_extra_params;
                channel.context_window_tokens = legacy.context_window_tokens;
                channel.max_completion_tokens = legacy.max_completion_tokens;
                channel.anthropic_max_tokens = legacy.anthropic_max_tokens;
                channel.anthropic_thinking_effort = legacy.anthropic_thinking_effort;
                channel.thinking_budget_tokens = legacy.thinking_budget_tokens;
            } else {
                channel.context_window_tokens = declared_context_window_tokens;
            }
        } else {
            channel.context_window_tokens = declared_context_window_tokens;
        }
        Ok(Some(ModelBinding {
            config: channel,
            generation,
            grant,
        }))
    }
}

fn config(row: &SqliteRow) -> Result<ModelConfig> {
    let protocol = row
        .try_get::<&str, _>("protocol")?
        .parse::<ProviderType>()?;
    let (model_type, endpoint) = protocol.channel_endpoint()?;
    Ok(ModelConfig {
        model_hash: row.try_get("model_hash")?,
        sort_order: row.try_get("sort_order")?,
        display_name: row.try_get("model_id")?,
        group_name: Some(row.try_get("name")?),
        model_type,
        base_url: row.try_get("base_url")?,
        use_full_url: row.try_get("use_full_url")?,
        credential_ref: row
            .try_get::<Option<String>, _>("credential_ref")?
            .unwrap_or_default(),
        channel_id: Some(row.try_get("channel_id")?),
        tooltip_data: row.try_get("model_id")?,
        model_id: row.try_get("model_id")?,
        reasoning_effort: None,
        openai_endpoint: endpoint.into(),
        openai_extra_params_enabled: false,
        openai_extra_params: json!({}),
        custom_headers_enabled: false,
        custom_headers: json!({}),
        anthropic_extra_params_enabled: false,
        anthropic_extra_params: json!({}),
        context_window_tokens: None,
        max_completion_tokens: None,
        anthropic_max_tokens: None,
        anthropic_thinking_effort: None,
        thinking_budget_tokens: None,
        created_at_ms: row.try_get("created_at_ms")?,
        updated_at_ms: row.try_get("updated_at_ms")?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn channel_input(id: Option<String>) -> ChannelInput {
        ChannelInput {
            id,
            name: "Test channel".into(),
            protocol: ProviderType::OpenAiChat,
            base_url: "https://provider.example/v1".into(),
            use_full_url: false,
            api_key: "fixture-api-key".into(),
        }
    }

    #[tokio::test]
    async fn an_unrelated_default_model_does_not_block_channel_edits() {
        let directory = tempfile::tempdir().unwrap();
        let url = format!(
            "sqlite://{}",
            directory.path().join("channels.db").display()
        );
        let store = Store::connect(&url).await.unwrap();
        let standalone = store
            .create_model(
                &serde_json::from_value(serde_json::json!({
                    "display_name": "Standalone",
                    "type": "openai",
                    "base_url": "https://standalone.example/v1/chat/completions",
                    "use_full_url": true,
                    "api_key": "fixture-standalone",
                    "tooltip_data": "Standalone",
                    "model_id": "standalone-model",
                    "openai_endpoint": "/v1/chat/completions"
                }))
                .unwrap(),
            )
            .await
            .unwrap();
        store
            .set_default_model_id(Some(&standalone.model_hash))
            .await
            .unwrap();
        store
            .save_channel(channel_input(None), &["model".into()])
            .await
            .unwrap();
        let (channels, models) = store.channel_catalog().await.unwrap();
        assert!(models
            .iter()
            .find(|model| model.model_id == "model")
            .is_some_and(|model| !model.is_default));
        store
            .save_channel(channel_input(Some(channels[0].id.clone())), &[])
            .await
            .unwrap();
        assert_eq!(
            store.default_model_id().await.unwrap().as_deref(),
            Some(standalone.model_hash.as_str())
        );
        store.close().await;
    }

    #[tokio::test]
    async fn concurrent_sends_share_access_but_cannot_overtake_revocation() {
        use tokio::time::{timeout, Duration};

        let directory = tempfile::tempdir().unwrap();
        let store = Store::connect(&format!(
            "sqlite://{}",
            directory.path().join("selection.db").display()
        ))
        .await
        .unwrap();
        store
            .save_channel(channel_input(None), &["shared".into()])
            .await
            .unwrap();
        let (channels, models) = store.channel_catalog().await.unwrap();
        let hash = &models[0].model_hash;
        let generation = store.model_binding(hash).await.unwrap().unwrap().generation;
        let first = store.authorize_send(hash, generation).await.unwrap();
        let second = timeout(
            Duration::from_secs(2),
            store.authorize_send(hash, generation),
        )
        .await
        .expect("concurrent sends must not block each other")
        .unwrap();
        drop(
            timeout(Duration::from_secs(2), store.writes.lock())
                .await
                .expect("authorizing sends must not block call recording"),
        );
        let mut retain = channel_input(Some(channels[0].id.clone()));
        retain.api_key.clear();
        let empty = BTreeMap::new();
        let disable = store.save_channel_draft(retain, &[], &channels[0].revision, &empty);
        tokio::pin!(disable);
        assert!(futures_util::poll!(&mut disable).is_pending());
        let queued = store.authorize_send(hash, generation);
        tokio::pin!(queued);
        assert!(futures_util::poll!(&mut queued).is_pending());
        drop(first);
        assert!(futures_util::poll!(&mut disable).is_pending());
        drop(second);
        timeout(Duration::from_secs(2), disable)
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(queued.await, Err(Error::ModelRevoked)));
        store.close().await;
    }

    #[tokio::test]
    async fn a_delayed_credential_rotation_cannot_enable_a_concurrently_revoked_model() {
        use tokio::time::{timeout, Duration};

        let directory = tempfile::tempdir().unwrap();
        let store = Store::connect(&format!(
            "sqlite://{}",
            directory.path().join("rotation.db").display()
        ))
        .await
        .unwrap();
        let names = ["first".into(), "second".into()];
        store
            .save_channel(channel_input(None), &names)
            .await
            .unwrap();
        let (channels, models) = store.channel_catalog().await.unwrap();
        let original = store.model(&models[0].model_hash).await.unwrap().unwrap();
        let mut replacement = channel_input(Some(channels[0].id.clone()));
        replacement.api_key.push_str("-rotated");
        let access = store.model_access.read().await;
        let rotation = store.save_channel(replacement, &names);
        tokio::pin!(rotation);
        timeout(Duration::from_secs(3), async {
            while store.model_access.try_read().is_ok() {
                assert!(futures_util::poll!(&mut rotation).is_pending());
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        let mut transaction = store.pool.begin().await.unwrap();
        selection::apply(&mut transaction, &[models[1].model_hash.clone()], false)
            .await
            .unwrap();
        transaction.commit().await.unwrap();
        drop(access);
        assert!(
            matches!(rotation.await, Err(Error::Config(message)) if message.contains("channel changed"))
        );
        let remaining = store.models().await.unwrap();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].model_hash, original.model_hash);
        assert!(remaining[0].credential_ref == original.credential_ref);
        store.close().await;
    }

    #[tokio::test]
    async fn editing_channel_reuses_existing_model_identities() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::connect(&format!(
            "sqlite://{}",
            directory.path().join("channels.db").display()
        ))
        .await
        .unwrap();

        store
            .save_channel(
                channel_input(None),
                &["model-one".into(), "model-two".into()],
            )
            .await
            .unwrap();
        let (channels, _) = store.channel_catalog().await.unwrap();
        let channel_id = channels[0].id.clone();
        let first_model_id = channels[0]
            .models
            .iter()
            .find(|model| model.model == "model-one")
            .unwrap()
            .id
            .clone();
        let second_model_id = channels[0]
            .models
            .iter()
            .find(|model| model.model == "model-two")
            .unwrap()
            .id
            .clone();
        store
            .set_default_model_id(Some(&first_model_id))
            .await
            .unwrap();

        store
            .save_channel(
                channel_input(Some(channel_id.clone())),
                &["model-one".into()],
            )
            .await
            .unwrap();
        let (channels, _) = store.channel_catalog().await.unwrap();
        assert_eq!(channels[0].models.len(), 2);
        assert!(channels[0]
            .models
            .iter()
            .find(|model| model.model == "model-two")
            .is_some_and(|model| !model.selected));

        store
            .save_channel(
                channel_input(Some(channel_id)),
                &["model-one".into(), "model-two".into()],
            )
            .await
            .unwrap();
        let (channels, _) = store.channel_catalog().await.unwrap();
        assert_eq!(channels[0].models.len(), 2);
        assert!(channels[0].models.iter().all(|model| model.selected));
        assert_eq!(
            channels[0]
                .models
                .iter()
                .find(|model| model.model == "model-one")
                .unwrap()
                .id,
            first_model_id
        );
        assert_eq!(
            channels[0]
                .models
                .iter()
                .find(|model| model.model == "model-two")
                .unwrap()
                .id,
            second_model_id
        );
        assert_eq!(
            store.default_model_id().await.unwrap().as_deref(),
            Some(first_model_id.as_str())
        );
    }

    #[tokio::test]
    async fn single_key_lifecycle_preserves_blank_edits_retires_prior_keys_and_cancels_in_flight() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::connect(&format!(
            "sqlite://{}",
            directory.path().join("single-key.db").display()
        ))
        .await
        .unwrap();

        // Creating a channel stores 1 key in credential store and 1 enabled row.
        let empty = BTreeMap::new();
        store
            .save_channel_draft(channel_input(None), &["m1".into()], "", &empty)
            .await
            .unwrap();
        assert_eq!(store.credentials.count().await, 1);
        let (channels, models) = store.channel_catalog().await.unwrap();
        assert_eq!(channels.len(), 1);
        let channel = &channels[0];
        assert!(channel.has_enabled_grant);
        let model_hash = &models[0].model_hash;
        let initial = store.model_binding(model_hash).await.unwrap().unwrap();
        assert_eq!(
            store.model_api_key(&initial).await.unwrap(),
            "fixture-api-key"
        );

        // Editing with blank key preserves the existing key and does not create a new credential.
        let mut rename = channel_input(Some(channel.id.clone()));
        rename.name = "Renamed channel".into();
        rename.api_key.clear();
        store
            .save_channel_draft(rename, &["m1".into()], &channel.revision, &empty)
            .await
            .unwrap();
        assert_eq!(store.credentials.count().await, 1);
        let renamed = store.model_binding(model_hash).await.unwrap().unwrap();
        assert_eq!(renamed.config.credential_ref, initial.config.credential_ref);
        assert_eq!(
            store.model_api_key(&renamed).await.unwrap(),
            "fixture-api-key"
        );

        // Changing URL, protocol, or use_full_url requires a new key.
        let (channels, _) = store.channel_catalog().await.unwrap();
        let current = &channels[0];
        for (base_url, protocol, use_full_url) in [
            ("https://other.example/v1", ProviderType::OpenAiChat, false),
            (
                "https://provider.example/v1",
                ProviderType::OpenAiResponses,
                false,
            ),
            (
                "https://provider.example/v1",
                ProviderType::OpenAiChat,
                true,
            ),
        ] {
            let invalid = ChannelInput {
                id: Some(current.id.clone()),
                name: current.name.clone(),
                protocol,
                base_url: base_url.into(),
                use_full_url,
                api_key: String::new(),
            };
            assert!(store
                .save_channel_draft(invalid, &["m1".into()], &current.revision, &empty)
                .await
                .is_err());
        }
        assert_eq!(store.credentials.count().await, 1);

        // Simulate an older DB having extra non-retired grants plus an active in-flight call on this
        // channel and an unrelated peer channel.
        let legacy_extra = store.credentials.save("legacy-second").await.unwrap();
        let legacy_disabled = store.credentials.save("legacy-disabled").await.unwrap();
        sqlx::query(
            "INSERT INTO channel_grants(channel_id, label, credential_ref, status)
             VALUES (?1, 'extra', ?2, 'enabled'), (?1, 'old', ?3, 'disabled')",
        )
        .bind(&current.id)
        .bind(&legacy_extra)
        .bind(&legacy_disabled)
        .execute(store.pool())
        .await
        .unwrap();
        // Latest enabled grant (ORDER BY grant_id DESC LIMIT 1) is selected.
        let before_replace = store.model_binding(model_hash).await.unwrap().unwrap();
        assert_eq!(
            store.model_api_key(&before_replace).await.unwrap(),
            "legacy-second"
        );

        let mut peer_input = channel_input(None);
        peer_input.name = "Peer channel".into();
        peer_input.api_key = "peer-key".into();
        store
            .save_channel_draft(peer_input, &["peer-model".into()], "", &empty)
            .await
            .unwrap();
        let (channels, models) = store.channel_catalog().await.unwrap();
        let current = channels.iter().find(|c| c.id == current.id).unwrap();
        let peer_model = models.iter().find(|m| m.model_id == "peer-model").unwrap();
        let peer_binding = store
            .model_binding(&peer_model.model_hash)
            .await
            .unwrap()
            .unwrap();

        let active = store.call_access(&before_replace).await.unwrap();
        let peer_active = store.call_access(&peer_binding).await.unwrap();
        let revoked = active.revoked();
        let peer_revoked = peer_active.revoked();
        tokio::pin!(revoked);
        tokio::pin!(peer_revoked);
        assert!(futures_util::poll!(&mut revoked).is_pending());
        assert!(futures_util::poll!(&mut peer_revoked).is_pending());

        // Replacing the key retires ALL previous non-retired rows so only 1 enabled row exists,
        // updates the destination, and cancels only this channel's in-flight call.
        let replaced = ChannelInput {
            id: Some(current.id.clone()),
            name: current.name.clone(),
            protocol: ProviderType::OpenAiResponses,
            base_url: "https://other.example/v1".into(),
            use_full_url: false,
            api_key: "replacement-key".into(),
        };
        store
            .save_channel_draft(replaced, &["m1".into()], &current.revision, &empty)
            .await
            .unwrap();
        assert!(futures_util::poll!(&mut revoked).is_ready());
        assert!(futures_util::poll!(&mut peer_revoked).is_pending());
        assert!(matches!(
            store.authorize_access(&active).await,
            Err(Error::ModelRevoked)
        ));
        drop(store.authorize_access(&peer_active).await.unwrap());

        let (enabled, non_retired, retired): (i64, i64, i64) = sqlx::query_as(
            "SELECT COUNT(*) FILTER (WHERE status = 'enabled'),
                    COUNT(*) FILTER (WHERE status <> 'retired'),
                    COUNT(*) FILTER (WHERE status = 'retired')
             FROM channel_grants WHERE channel_id = ?",
        )
        .bind(&current.id)
        .fetch_one(store.pool())
        .await
        .unwrap();
        assert_eq!((enabled, non_retired, retired), (1, 1, 3));
        // Only the replacement key and the peer channel key remain in credentials.
        assert_eq!(store.credentials.count().await, 2);

        let updated = store.model_binding(model_hash).await.unwrap().unwrap();
        assert_eq!(
            store.model_api_key(&updated).await.unwrap(),
            "replacement-key"
        );
        assert_eq!(updated.config.base_url, "https://other.example/v1");
        assert_eq!(
            updated.config.provider_type(),
            ProviderType::OpenAiResponses
        );
        store.close().await;
    }

    #[tokio::test]
    async fn failed_channel_writes_delete_newly_created_credentials() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::connect(&format!(
            "sqlite://{}",
            directory.path().join("cleanup.db").display()
        ))
        .await
        .unwrap();
        store
            .save_channel(channel_input(None), &["m1".into()])
            .await
            .unwrap();
        let (channels, _) = store.channel_catalog().await.unwrap();
        let channel = &channels[0];
        let baseline = store.credentials.count().await;

        // Force grant insert failure via trigger so save_channel_draft fails after saving credential.
        sqlx::query(
            "CREATE TRIGGER reject_grant_insert BEFORE INSERT ON channel_grants BEGIN
                SELECT RAISE(ABORT, 'simulated grant write failure');
             END;",
        )
        .execute(store.pool())
        .await
        .unwrap();

        let mut edit = channel_input(Some(channel.id.clone()));
        edit.api_key = "rotated-secret".into();
        let empty = BTreeMap::new();
        assert!(store
            .save_channel_draft(edit, &["m1".into()], &channel.revision, &empty)
            .await
            .is_err());
        assert_eq!(store.credentials.count().await, baseline);

        assert!(store
            .save_channel_draft(channel_input(None), &["m2".into()], "", &empty)
            .await
            .is_err());
        assert_eq!(store.credentials.count().await, baseline);

        store.close().await;
    }

    #[tokio::test]
    async fn save_channel_populates_declared_context_without_overwriting_manual_limits() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::connect(&format!(
            "sqlite://{}",
            directory.path().join("declared-context.db").display()
        ))
        .await
        .unwrap();
        let mut declared = BTreeMap::new();
        declared.insert(" m1 ".into(), 128_000);
        declared.insert("m2".into(), 1_000_000);
        declared.insert("unselected".into(), 64_000);
        declared.insert("m_zero".into(), 0);
        declared.insert("m_huge".into(), i32::MAX as u64 + 1);
        declared.insert("   ".into(), 32_000);
        store
            .save_channel_draft(
                channel_input(None),
                &[" m1 ".into(), "m2".into(), "m_zero".into(), "m_huge".into()],
                "",
                &declared,
            )
            .await
            .unwrap();

        // (a) Fresh fetch + save populates context_window_tokens everywhere without creating model_configs rows.
        let config_rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM model_configs")
            .fetch_one(store.pool())
            .await
            .unwrap();
        assert_eq!(config_rows, 0);

        let (_, models) = store.channel_catalog().await.unwrap();
        let m1 = models.iter().find(|model| model.model_id == "m1").unwrap();
        let m2 = models.iter().find(|model| model.model_id == "m2").unwrap();
        let m_zero = models
            .iter()
            .find(|model| model.model_id == "m_zero")
            .unwrap();
        let m_huge = models
            .iter()
            .find(|model| model.model_id == "m_huge")
            .unwrap();
        // (e) Whitespace-padded key matches trimmed model; out-of-range / unselected entries ignored.
        assert_eq!(m1.context_window_tokens, Some(128_000));
        assert_eq!(m2.context_window_tokens, Some(1_000_000));
        assert_eq!(m_zero.context_window_tokens, None);
        assert_eq!(m_huge.context_window_tokens, None);

        let summaries = store.model_summaries().await.unwrap();
        assert_eq!(
            summaries
                .iter()
                .find(|model| model.model_hash == m1.model_hash)
                .unwrap()
                .context_window_tokens,
            Some(128_000)
        );
        let binding = store.model_binding(&m1.model_hash).await.unwrap().unwrap();
        assert_eq!(binding.config.context_window_tokens, Some(128_000));
        let limits = store
            .model_limits(&m1.model_hash, &m1.test_version)
            .await
            .unwrap();
        assert_eq!(limits.context_window_tokens, Some(128_000));
        assert_eq!(limits.max_output_tokens, None);

        // (b) Switching protocol (openai-chat -> anthropic) cleanly replaces declared context and never errors.
        let (channels, _) = store.channel_catalog().await.unwrap();
        let mut switch_proto = channel_input(Some(channels[0].id.clone()));
        switch_proto.protocol = ProviderType::Anthropic;
        switch_proto.api_key = "anthropic-key".into();
        let mut anthropic_declared = BTreeMap::new();
        anthropic_declared.insert("m1".into(), 200_000);
        store
            .save_channel_draft(
                switch_proto,
                &["m1".into(), "m2".into()],
                &channels[0].revision,
                &anthropic_declared,
            )
            .await
            .unwrap();
        let (_, switched) = store.channel_catalog().await.unwrap();
        let m1_sw = switched.iter().find(|m| m.model_id == "m1").unwrap();
        let m2_sw = switched.iter().find(|m| m.model_id == "m2").unwrap();
        assert_eq!(m1_sw.context_window_tokens, Some(200_000));
        assert_eq!(m2_sw.context_window_tokens, None);
        assert_eq!(
            store
                .model_binding(&m1_sw.model_hash)
                .await
                .unwrap()
                .unwrap()
                .config
                .context_window_tokens,
            Some(200_000)
        );
        assert_eq!(
            store
                .model_limits(&m1_sw.model_hash, &m1_sw.test_version)
                .await
                .unwrap(),
            crate::store::ModelLimits {
                context_window_tokens: Some(200_000),
                max_output_tokens: None,
            }
        );

        // (c) Setting max_output_tokens = 16384 with context_window_tokens = None, then saving
        // with declared_contexts = {"m1": 8192}, must NOT poison model_limits or set_model_limits.
        store
            .set_model_limits(
                &m1_sw.model_hash,
                &m1_sw.test_version,
                crate::store::ModelLimits {
                    context_window_tokens: None,
                    max_output_tokens: Some(16_384),
                },
            )
            .await
            .unwrap();
        let (channels, _) = store.channel_catalog().await.unwrap();
        let make_anthropic_edit = |channel: &ChannelSummary| ChannelInput {
            id: Some(channel.id.clone()),
            name: channel.name.clone(),
            protocol: ProviderType::Anthropic,
            base_url: channel.base_url.clone(),
            use_full_url: channel.use_full_url,
            api_key: String::new(),
        };
        let mut smaller_declared = BTreeMap::new();
        smaller_declared.insert("m1".into(), 8_192);
        smaller_declared.insert("m3".into(), 256_000);
        store
            .save_channel_draft(
                make_anthropic_edit(&channels[0]),
                &["m1".into(), "m2".into(), "m3".into()],
                &channels[0].revision,
                &smaller_declared,
            )
            .await
            .unwrap();
        let (_, after_small) = store.channel_catalog().await.unwrap();
        let m1_after = after_small.iter().find(|m| m.model_id == "m1").unwrap();
        let m3_after = after_small.iter().find(|m| m.model_id == "m3").unwrap();
        assert_eq!(m1_after.context_window_tokens, None);
        assert_eq!(m3_after.context_window_tokens, Some(256_000));
        assert_eq!(
            store
                .model_limits(&m1_after.model_hash, &m1_after.test_version)
                .await
                .unwrap(),
            crate::store::ModelLimits {
                context_window_tokens: None,
                max_output_tokens: Some(16_384),
            }
        );

        // (d) Manually clearing context_window_tokens to None via set_model_limits is NOT
        // resurrected when re-saving the channel with declared_contexts.
        store
            .set_model_limits(
                &m3_after.model_hash,
                &m3_after.test_version,
                crate::store::ModelLimits::default(),
            )
            .await
            .unwrap();
        let (channels, after_clear) = store.channel_catalog().await.unwrap();
        let m3_cleared = after_clear.iter().find(|m| m.model_id == "m3").unwrap();
        assert_eq!(m3_cleared.context_window_tokens, None);
        let mut resurrect = BTreeMap::new();
        resurrect.insert("m3".into(), 512_000);
        store
            .save_channel_draft(
                make_anthropic_edit(&channels[0]),
                &["m1".into(), "m2".into(), "m3".into()],
                &channels[0].revision,
                &resurrect,
            )
            .await
            .unwrap();
        let (_, final_models) = store.channel_catalog().await.unwrap();
        let m3_final = final_models.iter().find(|m| m.model_id == "m3").unwrap();
        assert_eq!(m3_final.context_window_tokens, None);
        assert_eq!(
            store
                .model_binding(&m3_final.model_hash)
                .await
                .unwrap()
                .unwrap()
                .config
                .context_window_tokens,
            None
        );
        assert_eq!(
            store
                .model_limits(&m3_final.model_hash, &m3_final.test_version)
                .await
                .unwrap(),
            crate::store::ModelLimits::default()
        );

        // Ensure set_model_limits on m1 still succeeds after smaller declared_contexts save.
        let m1_final = final_models.iter().find(|m| m.model_id == "m1").unwrap();
        store
            .set_model_limits(
                &m1_final.model_hash,
                &m1_final.test_version,
                crate::store::ModelLimits {
                    context_window_tokens: Some(65_536),
                    max_output_tokens: Some(4_096),
                },
            )
            .await
            .unwrap();
        let (_, updated_m1) = store.channel_catalog().await.unwrap();
        let m1_checked = updated_m1.iter().find(|m| m.model_id == "m1").unwrap();
        assert_eq!(m1_checked.context_window_tokens, Some(65_536));

        // (f) Changing base_url on the same protocol clears stale declared_context_window_tokens,
        // and switching protocol with an existing old-protocol model_configs row does not shadow
        // the new protocol's declared context.
        let (channels, _) = store.channel_catalog().await.unwrap();
        let mut url_changed = make_anthropic_edit(&channels[0]);
        url_changed.base_url = "https://other-anthropic.example/v1".into();
        url_changed.api_key = "other-anthropic-key".into();
        store
            .save_channel_draft(
                url_changed,
                &["m1".into(), "m2".into(), "m3".into()],
                &channels[0].revision,
                &BTreeMap::new(),
            )
            .await
            .unwrap();
        let stale_m3: Option<i64> = sqlx::query_scalar(
            "SELECT declared_context_window_tokens FROM channel_models WHERE model_id = 'm3'",
        )
        .fetch_one(store.pool())
        .await
        .unwrap();
        assert_eq!(stale_m3, None);

        // m1 still has a model_configs row for protocol 'anthropic' (65_536). Switching back to
        // OpenAiChat with a newly declared context (131_072) must surface 131_072 everywhere.
        let (channels, _) = store.channel_catalog().await.unwrap();
        let mut back_to_openai = channel_input(Some(channels[0].id.clone()));
        back_to_openai.api_key = "openai-again-key".into();
        let mut openai_declared = BTreeMap::new();
        openai_declared.insert("m1".into(), 131_072);
        store
            .save_channel_draft(
                back_to_openai,
                &["m1".into(), "m2".into(), "m3".into()],
                &channels[0].revision,
                &openai_declared,
            )
            .await
            .unwrap();
        let (_, switched_back) = store.channel_catalog().await.unwrap();
        let m1_openai = switched_back.iter().find(|m| m.model_id == "m1").unwrap();
        assert_eq!(m1_openai.context_window_tokens, Some(131_072));
        assert_eq!(
            store
                .model_summaries()
                .await
                .unwrap()
                .iter()
                .find(|m| m.model_hash == m1_openai.model_hash)
                .unwrap()
                .context_window_tokens,
            Some(131_072)
        );
        assert_eq!(
            store
                .model_binding(&m1_openai.model_hash)
                .await
                .unwrap()
                .unwrap()
                .config
                .context_window_tokens,
            Some(131_072)
        );
        store.close().await;
    }

    #[tokio::test]
    async fn delete_channel_removes_models_credentials_and_reconciles_default() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::connect(&format!(
            "sqlite://{}",
            dir.path().join("delete-channel.db").display()
        ))
        .await
        .unwrap();
        let mut first_input = channel_input(None);
        first_input.name = "Primary".into();
        first_input.api_key = "primary-secret".into();
        store
            .save_channel(first_input, &["m-a".into(), "m-b".into()])
            .await
            .unwrap();

        let mut second_input = channel_input(None);
        second_input.name = "Backup".into();
        second_input.base_url = "https://backup.example/v1".into();
        second_input.api_key = "backup-secret".into();
        store
            .save_channel(second_input, &["m-c".into()])
            .await
            .unwrap();

        let (channels, models) = store.channel_catalog().await.unwrap();
        assert_eq!(channels.len(), 2);
        let primary = channels.iter().find(|c| c.name == "Primary").unwrap();
        let backup_model = models.iter().find(|m| m.model_id == "m-c").unwrap();
        assert!(models
            .iter()
            .any(|m| m.channel_id.as_deref() == Some(&primary.id) && m.is_default));

        // Wrong revision must be rejected without modifying the channel.
        assert!(store
            .delete_channel(&primary.id, "stale-revision")
            .await
            .is_err());
        assert_eq!(store.channel_catalog().await.unwrap().0.len(), 2);

        // Correct revision deletes the channel, its models, and its grants, and moves default to Backup.
        store
            .delete_channel(&primary.id, &primary.revision)
            .await
            .unwrap();
        let (remaining_channels, remaining_models) = store.channel_catalog().await.unwrap();
        assert_eq!(remaining_channels.len(), 1);
        assert_eq!(remaining_channels[0].name, "Backup");
        assert_eq!(remaining_models.len(), 1);
        assert_eq!(remaining_models[0].model_hash, backup_model.model_hash);
        assert!(remaining_models[0].is_default);
        let remaining_creds: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM credentials")
            .fetch_one(store.pool())
            .await
            .unwrap();
        assert_eq!(remaining_creds, 1);

        // Deleting the last channel clears default model and leaves 0 channels/models/credentials.
        store
            .delete_channel(&remaining_channels[0].id, &remaining_channels[0].revision)
            .await
            .unwrap();
        let (channels_after, models_after) = store.channel_catalog().await.unwrap();
        assert!(channels_after.is_empty());
        assert!(models_after.is_empty());
        assert_eq!(store.default_model_id().await.unwrap(), None);
        let creds_after: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM credentials")
            .fetch_one(store.pool())
            .await
            .unwrap();
        assert_eq!(creds_after, 0);
        store.close().await;
    }
}
