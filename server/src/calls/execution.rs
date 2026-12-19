use std::time::Duration;

use futures_util::StreamExt;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::{
    model::{ModelInvocation, Usage},
    provider::{CallScope, FinishReason, ModelEvent, Provider, ProviderStream},
    Error, Result,
};

pub(crate) struct Deadline {
    pub at: Instant,
    pub message: &'static str,
}

async fn expires(deadline: Option<&Deadline>) -> &'static str {
    match deadline {
        Some(limit) => {
            tokio::time::sleep_until(limit.at).await;
            limit.message
        }
        None => std::future::pending().await,
    }
}

pub(crate) async fn execute(
    provider: &dyn Provider,
    invocation: ModelInvocation,
    cancellation: CancellationToken,
    deadline: Option<Deadline>,
    on_event: impl FnMut(ModelEvent) -> Result<(), &'static str>,
) -> Result<FinishReason> {
    if cancellation.is_cancelled() {
        return Err(Error::Cancelled);
    }
    if let Some(limit) = &deadline {
        if Instant::now() >= limit.at {
            return Err(Error::Provider(limit.message.into()));
        }
    }
    Execution::new(provider, invocation, cancellation, deadline)
        .run(on_event)
        .await
        .map(|completion| completion.reason)
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Completion {
    pub reason: FinishReason,
    pub usage: Option<Usage>,
}

pub(crate) struct Execution {
    supplier: CancellationToken,
    scope: CallScope,
    stream: Option<ProviderStream>,
    deadline: Option<Deadline>,
}

impl Execution {
    pub(super) fn new(
        provider: &dyn Provider,
        invocation: ModelInvocation,
        cancellation: CancellationToken,
        deadline: Option<Deadline>,
    ) -> Self {
        let supplier = cancellation.child_token();
        let scope = CallScope::validated();
        let stream = (!supplier.is_cancelled())
            .then(|| provider.stream_in_scope(invocation, supplier.clone(), scope.clone()));
        Self {
            supplier,
            scope,
            stream,
            deadline,
        }
    }

    pub(crate) async fn run(
        mut self,
        mut on_event: impl FnMut(ModelEvent) -> Result<(), &'static str>,
    ) -> Result<Completion> {
        loop {
            let ((), finish) = self.next(&mut on_event).await?;
            if let Some(completion) = finish {
                return Ok(completion);
            }
        }
    }

    pub(crate) async fn next<Output>(
        &mut self,
        accept: impl FnOnce(ModelEvent) -> Result<Output, &'static str>,
    ) -> Result<(Output, Option<Completion>)> {
        let stream = self.stream.as_mut().ok_or(Error::Cancelled)?;
        let event = tokio::select! {
            biased;
            _ = self.supplier.cancelled() => None,
            message = expires(self.deadline.as_ref()) => return self.fail("timeout", message).await,
            event = stream.next() => event,
        };
        if self.supplier.is_cancelled() || matches!(event, Some(Err(Error::Cancelled))) {
            self.stop();
            let recorded = tokio::time::timeout(Duration::from_secs(2), self.scope.cancel()).await;
            if let Some(failure) = self.scope.prior_failure() {
                return Err(failure);
            }
            match recorded {
                Ok(Ok(())) => {}
                Ok(Err(_)) => tracing::warn!("LLM cancellation was not confirmed by the store"),
                Err(_) => tracing::warn!("LLM cancellation write still pending after 2 seconds"),
            }
            return Err(Error::Cancelled);
        }
        let event = match event {
            Some(Ok(event)) => event,
            Some(Err(error)) => {
                self.stop();
                let recorded = self.scope.fail("provider", "provider stream failed").await;
                if !matches!(error, Error::Database(_) | Error::Store(_)) {
                    recorded?;
                }
                return Err(error);
            }
            None => {
                return self
                    .fail("provider", "provider stream ended without Done")
                    .await
            }
        };
        if let ModelEvent::Done(reason) = event {
            self.stop();
            let outcome = accept(event);
            let usage = self
                .scope
                .complete(reason, outcome.as_ref().err().copied())
                .await?;
            return outcome
                .map(|output| (output, Some(Completion { reason, usage })))
                .map_err(|message| Error::Provider(message.into()));
        }
        match accept(event) {
            Ok(output) => Ok((output, None)),
            Err(message) => self.fail("provider", message).await,
        }
    }

    async fn fail<Output>(&mut self, kind: &'static str, message: &'static str) -> Result<Output> {
        self.stop();
        self.scope.fail(kind, message).await?;
        Err(Error::Provider(message.into()))
    }

    fn stop(&mut self) {
        self.supplier.cancel();
        drop(self.stream.take());
    }
}

impl Drop for Execution {
    fn drop(&mut self) {
        self.stop();
    }
}
