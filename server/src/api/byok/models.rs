use std::collections::HashMap;

use serde_json::{json, Value};

use crate::{
    store::{ModelBinding, PublicModel, Store},
    Result,
};

pub(super) async fn list(
    store: &Store,
    requested: Option<&str>,
) -> Result<(Vec<PublicModel>, Option<ModelBinding>)> {
    store.public_models(requested).await
}

pub(super) fn response(models: &[PublicModel], require_grant: bool) -> Value {
    let mut counts = HashMap::new();
    for model in models {
        *counts.entry(&model.public_id).or_insert(0_usize) += 1;
    }
    let unique = models.iter().filter(|model| {
        counts[&model.public_id] == 1 && model.selected && (!require_grant || model.granted)
    });
    json!({"object":"list","data":unique.map(|model| json!({
        "id":model.public_id,"object":"model","created":0,"owned_by":"cursor-byok",
        "name":model.display_name
    })).collect::<Vec<_>>()})
}
