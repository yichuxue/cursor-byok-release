use std::collections::HashMap;

use sha2::{Digest, Sha256};
use sqlx::SqliteConnection;

use super::{ModelBinding, Store, DEFAULT_MODEL_ID_KEY, MODEL_CATALOG};
use crate::{calls, model::CatalogModel, Error, Result};

mod limits;
#[cfg(test)]
mod tests;

pub use limits::ModelLimits;

#[derive(sqlx::FromRow)]
struct Target {
    model_hash: String,
    channel_id: Option<String>,
    updated_at_ms: i64,
    selection_generation: i64,
    base_url: String,
}

impl Target {
    const SELECT: &'static str =
        "SELECT model_hash, channel_id, updated_at_ms, selection_generation, base_url
         FROM catalog WHERE selected = 1";

    fn version(&self) -> Result<String> {
        let identity = serde_json::to_vec(&(
            &self.model_hash,
            &self.channel_id,
            self.updated_at_ms,
            self.selection_generation,
        ))?;
        Ok(hex::encode(Sha256::digest(identity)))
    }
}

pub(super) fn origin(url: &str) -> Option<String> {
    calls::http_target(url).map(|(scheme, host)| format!("{scheme}://{host}"))
}

impl Store {
    pub(crate) async fn catalog_models_on(
        connection: &mut SqliteConnection,
    ) -> Result<Vec<CatalogModel>> {
        let summaries = Self::choices_on(connection).await?;
        let mut targets =
            sqlx::query_as::<_, Target>(&format!("{MODEL_CATALOG} {}", Target::SELECT))
                .fetch_all(connection)
                .await?
                .into_iter()
                .map(|target| (target.model_hash.clone(), target))
                .collect::<HashMap<_, _>>();
        summaries
            .into_iter()
            .map(|summary| {
                let target = targets
                    .remove(&summary.model_hash)
                    .ok_or_else(|| Error::Store("model missing from catalog".into()))?;
                Ok(CatalogModel {
                    model_hash: summary.model_hash,
                    display_name: summary.display_name,
                    model_id: summary.model_id,
                    provider_type: summary.provider_type,
                    context_window_tokens: summary.context_window_tokens,
                    is_default: summary.is_default,
                    origin: origin(&target.base_url),
                    test_version: target.version()?,
                    channel_id: target.channel_id,
                })
            })
            .collect()
    }

    pub(crate) async fn confirmed_model_binding(
        &self,
        id: &str,
        version: &str,
        recipient: &str,
        require_default: bool,
    ) -> Result<ModelBinding> {
        let mut transaction = self.pool.begin().await?;
        let target = sqlx::query_as::<_, Target>(&format!(
            "{MODEL_CATALOG} {} AND model_hash = ?1 AND (NOT ?2 OR EXISTS (
                SELECT 1 FROM service_settings WHERE setting_key = ?3 AND json_extract(value_json, '$') = ?1
             ))",
            Target::SELECT
        ))
        .bind(id)
        .bind(require_default)
        .bind(DEFAULT_MODEL_ID_KEY)
        .fetch_optional(&mut *transaction)
        .await?
        .ok_or(Error::ModelRevoked)?;
        if target.version()? != version || origin(&target.base_url).as_deref() != Some(recipient) {
            return Err(Error::ModelRevoked);
        }
        let binding = Self::binding_on(&mut transaction, id)
            .await?
            .ok_or(Error::ModelRevoked)?;
        if origin(&binding.config.request_url()?).as_deref() != Some(recipient) {
            return Err(Error::ModelRevoked);
        }
        transaction.commit().await?;
        Ok(binding)
    }
}
