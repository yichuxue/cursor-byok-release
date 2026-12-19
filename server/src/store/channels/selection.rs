use sqlx::SqliteConnection;

use crate::{
    store::{Store, DEFAULT_MODEL_ID_KEY},
    Error, Result,
};

#[cfg(test)]
mod tests;

impl Store {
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
    let (known, changes, includes_default): (i64, i64, bool) = sqlx::query_as(
        "SELECT COUNT(*), COUNT(*) FILTER (WHERE selected != ?2),
                COUNT(*) FILTER (WHERE model_hash = (
                    SELECT json_extract(value_json, '$') FROM service_settings WHERE setting_key = ?3
                )) > 0
         FROM channel_models WHERE model_hash IN (SELECT value FROM json_each(?1))",
    )
    .bind(&batch)
    .bind(enabled)
    .bind(DEFAULT_MODEL_ID_KEY)
    .fetch_one(&mut *connection)
    .await?;
    if known as usize != ids.len() {
        return Err(Error::Config("duplicate or unknown channel model".into()));
    }
    if !enabled && includes_default {
        return Err(Error::Config("cannot disable the default model".into()));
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
