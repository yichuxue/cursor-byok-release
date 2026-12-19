use sqlx::Row;

use super::{ModelBinding, Store, CATALOG_ORDER, GRANTED, MODEL_CATALOG};
use crate::{Error, Result};

pub(crate) struct PublicModel {
    pub public_id: String,
    pub internal_id: String,
    pub display_name: String,
    pub selected: bool,
    pub granted: bool,
}

fn public_name(group: Option<&str>, url: &str, model: &str) -> Result<String> {
    if let Some(group) = group.filter(|name| !name.trim().is_empty()) {
        return Ok(format!("{group}/{model}"));
    }
    url::Url::parse(url)
        .ok()
        .and_then(|url| url.host_str().map(|host| format!("{host}/{model}")))
        .ok_or_else(|| Error::Config("missing public model group".into()))
}

fn selected<'a>(requested: Option<&str>, models: &'a [PublicModel]) -> Option<&'a str> {
    match models {
        [model] if requested.is_some() && model.selected => Some(&model.internal_id),
        _ => None,
    }
}

impl Store {
    pub(crate) async fn public_models(
        &self,
        requested: Option<&str>,
    ) -> Result<(Vec<PublicModel>, Option<ModelBinding>)> {
        let mut models = Vec::new();
        let mut transaction = self.pool.begin().await?;
        let rows = sqlx::query(&format!(
            "{MODEL_CATALOG} SELECT model_hash, model_id, display_name, group_name, base_url,
                selected, {GRANTED} FROM catalog
             WHERE ?1 IS NULL OR group_name IS NULL OR TRIM(group_name) = ''
                OR group_name || '/' || model_id = ?1
             {CATALOG_ORDER}"
        ))
        .bind(requested)
        .fetch_all(&mut *transaction)
        .await?;
        for row in rows {
            let public_id = public_name(
                row.try_get("group_name")?,
                row.try_get("base_url")?,
                row.try_get("model_id")?,
            )?;
            if requested.is_none_or(|id| id == public_id) {
                models.push(PublicModel {
                    public_id,
                    internal_id: row.try_get("model_hash")?,
                    display_name: row.try_get("display_name")?,
                    selected: row.try_get("selected")?,
                    granted: row.try_get("granted")?,
                });
            }
        }
        let binding = match selected(requested, &models) {
            Some(id) => Some(
                Self::binding_on(&mut transaction, id)
                    .await?
                    .ok_or(Error::ModelRevoked)?,
            ),
            None => None,
        };
        transaction.commit().await?;
        Ok((models, binding))
    }
}
