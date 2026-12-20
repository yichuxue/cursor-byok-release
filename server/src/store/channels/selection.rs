use sqlx::SqliteConnection;

use crate::{
    store::{models::MODEL_CATALOG, now_ms, Store, DEFAULT_MODEL_ID_KEY},
    Error, Result,
};

#[cfg(test)]
mod tests;

impl Store {
    pub async fn reconcile_default_model(&self) -> Result<()> {
        let _write = self.writes.lock().await;
        let mut transaction = self.pool.begin().await?;
        let changed = reconcile_default_model(&mut transaction, now_ms()).await?;
        transaction.commit().await?;
        if changed {
            self.call_changes.send_replace(());
        }
        Ok(())
    }

    pub(crate) async fn set_channel_models_enabled(
        &self,
        ids: &[String],
        enabled: bool,
    ) -> Result<usize> {
        if ids.is_empty() || ids.iter().any(|id| id.trim().is_empty()) {
            return Err(Error::Config("select at least one channel model".into()));
        }
        let (guards, mut transaction) = self.channel_transaction().await?;
        let changed = apply(&mut transaction, ids, enabled).await?;
        if changed == 0 {
            transaction.commit().await?;
        } else {
            reconcile_default_model(&mut transaction, now_ms()).await?;
            self.commit_channel(guards, transaction, None).await?;
        }
        Ok(changed)
    }
}

pub(super) async fn apply(
    connection: &mut SqliteConnection,
    ids: &[String],
    enabled: bool,
) -> Result<usize> {
    if ids.is_empty() {
        return Ok(0);
    }
    let batch = serde_json::to_string(ids)?;
    let (known, changes): (i64, i64) = sqlx::query_as(
        "SELECT COUNT(*), COUNT(*) FILTER (WHERE selected != ?2)
         FROM channel_models WHERE model_hash IN (SELECT value FROM json_each(?1))",
    )
    .bind(&batch)
    .bind(enabled)
    .fetch_one(&mut *connection)
    .await?;
    if known as usize != ids.len() {
        return Err(Error::Config("duplicate or unknown channel model".into()));
    }
    if changes == 0 {
        return Ok(0);
    }
    let updated = sqlx::query(
        "UPDATE channel_models SET selected = ?2, selection_generation = selection_generation + (1 - ?2)
         WHERE selected != ?2 AND model_hash IN (SELECT value FROM json_each(?1))",
    )
    .bind(batch)
    .bind(enabled)
    .execute(connection)
    .await?;
    if updated.rows_affected() != changes as u64 {
        return Err(Error::Store("incomplete channel model selection".into()));
    }
    Ok(changes as usize)
}

const SELECTED_CANDIDATES: &str = ", candidates AS (
    SELECT model_hash, model_type, sort_order, display_name,
           (channel_id IS NULL OR EXISTS (
               SELECT 1 FROM channel_grants
               JOIN credentials USING(credential_ref)
               WHERE channel_grants.channel_id = catalog.channel_id
                 AND channel_grants.status = 'enabled'
           )) AS granted
    FROM catalog
    WHERE selected = 1
)";

pub(in crate::store) async fn reconcile_default_model(
    connection: &mut SqliteConnection,
    now: i64,
) -> Result<bool> {
    let valid: bool = sqlx::query_scalar(&format!(
        "{MODEL_CATALOG}{SELECTED_CANDIDATES}
         SELECT EXISTS(
             SELECT 1 FROM candidates AS current
             WHERE current.model_hash = (
                 SELECT json_extract(value_json, '$')
                 FROM service_settings
                 WHERE setting_key = ?1
             )
               AND (current.granted = 1 OR NOT EXISTS(
                   SELECT 1 FROM candidates WHERE granted = 1
               ))
               AND (current.model_type != 'gemini' OR NOT EXISTS(
                   SELECT 1 FROM candidates WHERE granted = 1 AND model_type != 'gemini'
               ))
         )"
    ))
    .bind(DEFAULT_MODEL_ID_KEY)
    .fetch_one(&mut *connection)
    .await?;
    if valid {
        return Ok(false);
    }
    let next: Option<String> = sqlx::query_scalar(&format!(
        "{MODEL_CATALOG}{SELECTED_CANDIDATES}
         SELECT model_hash FROM candidates
         ORDER BY granted DESC, (model_type != 'gemini') DESC, sort_order, display_name, model_hash
         LIMIT 1"
    ))
    .fetch_optional(&mut *connection)
    .await?;
    let stored: Option<String> =
        sqlx::query_scalar("SELECT value_json FROM service_settings WHERE setting_key = ?1")
            .bind(DEFAULT_MODEL_ID_KEY)
            .fetch_optional(&mut *connection)
            .await?;
    let encoded = serde_json::to_string(&next)?;
    if (next.is_none() && stored.as_deref().is_none_or(|value| value == "null"))
        || stored.as_deref() == Some(encoded.as_str())
    {
        return Ok(false);
    }
    sqlx::query(
        "INSERT INTO service_settings(setting_key, value_json, updated_at_ms)
         VALUES(?1, ?2, ?3)
         ON CONFLICT(setting_key) DO UPDATE SET
         value_json = excluded.value_json, updated_at_ms = excluded.updated_at_ms",
    )
    .bind(DEFAULT_MODEL_ID_KEY)
    .bind(encoded)
    .bind(now)
    .execute(&mut *connection)
    .await?;
    Ok(true)
}
