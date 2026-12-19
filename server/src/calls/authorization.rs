use std::sync::Arc;

use tokio_util::sync::CancellationToken;

use crate::{
    model::NewLlmCall,
    provider::{CallRecorder, CallScope},
    store::{ModelBinding, Store},
    Error, Result,
};

#[cfg(test)]
mod tests;

impl CallScope {
    pub(crate) async fn start_model(
        &self,
        store: &Store,
        call: NewLlmCall,
        binding: &ModelBinding,
        cancellation: &CancellationToken,
    ) -> Result<(CallRecorder, String)> {
        if call.model_hash != binding.config.model_hash {
            return Err(Error::ModelRevoked);
        }
        let mut recorder = self.start(store.clone(), call).await?;
        recorder.preparing_request().await;
        let prepare = async {
            let access = Arc::new(store.call_access(binding).await?);
            recorder.bind_access(access.clone()).await;
            tokio::select! {
                biased;
                _ = access.revoked() => Err(Error::ModelRevoked),
                key = store.credential_for(&access) => key,
            }
        };
        let key = tokio::select! {
            biased;
            _ = cancellation.cancelled() => Err(Error::Cancelled),
            result = prepare => result,
        };
        match key {
            Ok(key) => Ok((recorder, key)),
            Err(error) => {
                recorder.failed(&error).await?;
                Err(error)
            }
        }
    }
}
