use std::{
    collections::HashMap,
    sync::{Arc, Weak},
};

use parking_lot::Mutex;
use sqlx::{sqlite::SqliteRow, FromRow, Row};
use tokio::sync::RwLockReadGuard;
use tokio_util::sync::CancellationToken;

use super::{channel_revision, validate_draft, ChannelInput, ModelBinding, Store};
use crate::{Error, Result};

#[derive(Clone, PartialEq, FromRow)]
pub(crate) struct ChannelGrant {
    grant_id: i64,
    channel_id: String,
    credential_ref: String,
    generation: i64,
}

impl ChannelGrant {
    pub(super) fn from_optional_row(row: &SqliteRow) -> Result<Option<Self>> {
        if row.try_get::<Option<i64>, _>("grant_id")?.is_none() {
            return Ok(None);
        }
        Ok(Some(Self::from_row(row)?))
    }
}

#[derive(Default)]
pub(in crate::store) struct GrantRuntime {
    active: Mutex<HashMap<String, Weak<ActiveGrant>>>,
}

impl GrantRuntime {
    fn subscribe(self: &Arc<Self>, channel_id: &str) -> Arc<ActiveGrant> {
        let mut active = self.active.lock();
        if let Some(signal) = active.get(channel_id).and_then(Weak::upgrade) {
            return signal;
        }
        let signal = Arc::new(ActiveGrant {
            channel_id: channel_id.to_owned(),
            runtime: self.clone(),
            revoked: CancellationToken::new(),
        });
        active.insert(channel_id.to_owned(), Arc::downgrade(&signal));
        signal
    }

    pub(super) fn cancel_channel(&self, channel_id: &str) {
        let signal = self.active.lock().remove(channel_id);
        if let Some(signal) = signal.and_then(|weak| weak.upgrade()) {
            signal.revoked.cancel();
        }
    }
}

struct ActiveGrant {
    channel_id: String,
    runtime: Arc<GrantRuntime>,
    revoked: CancellationToken,
}

impl Drop for ActiveGrant {
    fn drop(&mut self) {
        let mut active = self.runtime.active.lock();
        if active
            .get(&self.channel_id)
            .is_some_and(|current| std::ptr::eq(current.as_ptr(), self))
        {
            active.remove(&self.channel_id);
        }
    }
}

pub(crate) struct ModelAccess {
    model_hash: String,
    generation: i64,
    credential: Credential,
}

enum Credential {
    Channel(ChannelGrant, Arc<ActiveGrant>),
    Standalone(String),
}

impl ModelAccess {
    pub(crate) fn channel_grant_id(&self) -> Option<i64> {
        match &self.credential {
            Credential::Channel(grant, _) => Some(grant.grant_id),
            Credential::Standalone(_) => None,
        }
    }

    pub(crate) async fn revoked(&self) {
        match &self.credential {
            Credential::Channel(_, signal) => signal.revoked.cancelled().await,
            Credential::Standalone(_) => std::future::pending().await,
        }
    }
}

impl Store {
    pub(crate) async fn channel_discovery(
        &self,
        input: &ChannelInput,
        revision: &str,
    ) -> Result<Option<String>> {
        validate_draft(input, revision)?;
        let missing = || Error::Config("enter a key for this address and protocol".into());
        let Some(id) = input.id.as_deref() else {
            return if input.api_key.is_empty() {
                Err(missing())
            } else {
                Ok(None)
            };
        };
        let mut transaction = self.pool.begin().await?;
        let current = channel_revision(&mut transaction, id).await?;
        current.require_revision(revision)?;
        if !input.api_key.is_empty() {
            transaction.commit().await?;
            return Ok(None);
        }
        if !current.matches_destination(input) {
            return Err(missing());
        }
        let reference: String = sqlx::query_scalar(
            "SELECT credential_ref FROM channel_grants WHERE channel_id = ? AND status = 'enabled'
             ORDER BY grant_id DESC LIMIT 1",
        )
        .bind(id)
        .fetch_optional(&mut *transaction)
        .await?
        .ok_or_else(missing)?;
        transaction.commit().await?;
        self.credentials
            .read(&reference)
            .await
            .map(|mut secret| Some(std::mem::take(&mut *secret)))
    }

    pub async fn channel_api_key(&self, id: &str) -> Result<Option<String>> {
        let reference: Option<String> = sqlx::query_scalar(
            "SELECT credential_ref FROM channel_grants WHERE channel_id = ? AND status = 'enabled'
             ORDER BY grant_id DESC LIMIT 1",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;
        match reference {
            Some(reference) => self
                .credentials
                .read(&reference)
                .await
                .map(|mut secret| Some(std::mem::take(&mut *secret))),
            None => Ok(None),
        }
    }

    pub(crate) async fn authorize_draft(
        &self,
        id: &str,
        revision: &str,
    ) -> Result<RwLockReadGuard<'_, ()>> {
        let guard = self.model_access.read().await;
        let current = channel_revision(&mut *self.pool.acquire().await?, id).await;
        match current {
            Ok(channel) if channel.revision()? == revision => Ok(guard),
            Ok(_) | Err(Error::Config(_)) => Err(Error::ModelRevoked),
            Err(error) => Err(error),
        }
    }

    pub(crate) async fn authorize_binding(
        &self,
        binding: &ModelBinding,
    ) -> Result<RwLockReadGuard<'_, ()>> {
        let hash = &binding.config.model_hash;
        match binding.config.channel_id.as_ref() {
            Some(_) => {
                self.authorize_grant(
                    binding.grant.as_ref().ok_or(Error::ModelRevoked)?,
                    None,
                    hash,
                    binding.generation,
                )
                .await
            }
            None => self.authorize_send(hash, binding.generation).await,
        }
    }

    pub(crate) async fn call_access(&self, binding: &ModelBinding) -> Result<ModelAccess> {
        let model_hash = binding.config.model_hash.clone();
        let generation = binding.generation;
        let credential = match binding.config.channel_id.as_deref() {
            Some(channel_id) => {
                let grant = binding.grant.as_ref().ok_or(Error::ModelRevoked)?;
                let permission = self
                    .authorize_grant(grant, None, &model_hash, generation)
                    .await?;
                let signal = self.grant_runtime.subscribe(channel_id);
                drop(permission);
                Credential::Channel(grant.clone(), signal)
            }
            None => {
                drop(self.authorize_send(&model_hash, generation).await?);
                Credential::Standalone(binding.config.credential_ref.clone())
            }
        };
        Ok(ModelAccess {
            model_hash,
            generation,
            credential,
        })
    }

    pub(crate) async fn credential_for(&self, access: &ModelAccess) -> Result<String> {
        let reference = match &access.credential {
            Credential::Channel(grant, signal) => {
                if signal.revoked.is_cancelled() {
                    return Err(Error::ModelRevoked);
                }
                &grant.credential_ref
            }
            Credential::Standalone(reference) => reference,
        };
        self.credentials
            .read(reference)
            .await
            .map(|mut secret| std::mem::take(&mut *secret))
    }

    pub(crate) async fn authorize_access(
        &self,
        access: &ModelAccess,
    ) -> Result<RwLockReadGuard<'_, ()>> {
        match &access.credential {
            Credential::Standalone(_) => {
                self.authorize_send(&access.model_hash, access.generation)
                    .await
            }
            Credential::Channel(grant, signal) => {
                self.authorize_grant(grant, Some(signal), &access.model_hash, access.generation)
                    .await
            }
        }
    }

    async fn authorize_grant(
        &self,
        grant: &ChannelGrant,
        signal: Option<&ActiveGrant>,
        hash: &str,
        generation: i64,
    ) -> Result<RwLockReadGuard<'_, ()>> {
        let guard = self.model_access.read().await;
        if signal.is_some_and(|active| active.revoked.is_cancelled()) {
            return Err(Error::ModelRevoked);
        }
        let allowed: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM channel_grants
                WHERE grant_id = ?1 AND channel_id = ?2 AND credential_ref = ?3 AND generation = ?4
                  AND status = 'enabled')
             AND EXISTS(SELECT 1 FROM channel_models
                WHERE model_hash = ?5 AND selected = 1 AND selection_generation = ?6)",
        )
        .bind(grant.grant_id)
        .bind(&grant.channel_id)
        .bind(&grant.credential_ref)
        .bind(grant.generation)
        .bind(hash)
        .bind(generation)
        .fetch_one(&self.pool)
        .await?;
        allowed.then_some(guard).ok_or(Error::ModelRevoked)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use crate::{
        model::{ChannelInput, ProviderType},
        store::Store,
        Error,
    };

    #[tokio::test]
    async fn stale_binding_is_rejected_after_channel_key_replacement() {
        let directory = tempfile::tempdir().unwrap();
        let url = format!(
            "sqlite://{}",
            directory.path().join("retired-grant.db").display()
        );
        let store = Store::connect(&url).await.unwrap();
        let empty = BTreeMap::new();
        store
            .save_channel_draft(
                ChannelInput {
                    id: None,
                    name: "Primary".into(),
                    protocol: ProviderType::OpenAiChat,
                    base_url: "https://provider.invalid/v1".into(),
                    use_full_url: false,
                    api_key: "initial-key".into(),
                },
                &["model-a".into()],
                "",
                &empty,
            )
            .await
            .unwrap();
        let (channels, models) = store.channel_catalog().await.unwrap();
        let model_hash = &models[0].model_hash;
        let stale_binding = store.model_binding(model_hash).await.unwrap().unwrap();

        store
            .save_channel_draft(
                ChannelInput {
                    id: Some(channels[0].id.clone()),
                    name: channels[0].name.clone(),
                    protocol: channels[0].protocol,
                    base_url: channels[0].base_url.clone(),
                    use_full_url: channels[0].use_full_url,
                    api_key: "rotated-key".into(),
                },
                &["model-a".into()],
                &channels[0].revision,
                &empty,
            )
            .await
            .unwrap();

        assert!(matches!(
            store.call_access(&stale_binding).await,
            Err(Error::ModelRevoked)
        ));
        assert!(matches!(
            store.model_api_key(&stale_binding).await,
            Err(Error::ModelRevoked)
        ));
        assert!(matches!(
            store.authorize_binding(&stale_binding).await,
            Err(Error::ModelRevoked)
        ));

        let fresh = store.model_binding(model_hash).await.unwrap().unwrap();
        let access = store.call_access(&fresh).await.unwrap();
        assert_eq!(store.credential_for(&access).await.unwrap(), "rotated-key");
        assert_eq!(store.model_api_key(&fresh).await.unwrap(), "rotated-key");
        store.close().await;
    }
}
