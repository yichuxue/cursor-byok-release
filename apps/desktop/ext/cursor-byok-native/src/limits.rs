use cursor_server::{Error, store::ModelLimits as StoredLimits};
use nsh_core::prelude::*;

use crate::runtime::Runtime;

const CONFLICT: &str = "model limits conflict";
const UNAVAILABLE: &str = "model limits unavailable";

#[derive(JsObject, Debug, Default, PartialEq, Eq)]
pub struct ModelLimits {
    pub context_window_tokens: String,
    pub max_output_tokens: String,
}

impl From<StoredLimits> for ModelLimits {
    fn from(limits: StoredLimits) -> Self {
        let display =
            |tokens: Option<u64>| tokens.map(|value| value.to_string()).unwrap_or_default();
        Self {
            context_window_tokens: display(limits.context_window_tokens),
            max_output_tokens: display(limits.max_output_tokens),
        }
    }
}

fn tokens(text: &str) -> Result<Option<u64>, &'static str> {
    if text.is_empty() {
        return Ok(None);
    }
    if !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(CONFLICT);
    }
    text.parse().map(Some).map_err(|_| CONFLICT)
}

fn limits_error(error: Error) -> String {
    match error {
        Error::ModelRevoked => "model limits changed",
        Error::Config(_) => CONFLICT,
        _ => UNAVAILABLE,
    }
    .into()
}

impl ModelLimits {
    fn parsed(&self) -> Result<StoredLimits, String> {
        let limits = StoredLimits {
            context_window_tokens: tokens(&self.context_window_tokens)?,
            max_output_tokens: tokens(&self.max_output_tokens)?,
        };
        limits.validate().map_err(limits_error)?;
        Ok(limits)
    }
}

impl Runtime {
    pub async fn model_limits(&self, id: &str, version: &str) -> Result<ModelLimits, String> {
        self.gateway()
            .await
            .map_err(|_| UNAVAILABLE)?
            .control()
            .model_limits(id, version)
            .await
            .map(ModelLimits::from)
            .map_err(limits_error)
    }

    pub async fn set_model_limits(
        &self,
        id: &str,
        version: &str,
        limits: ModelLimits,
    ) -> Result<(), String> {
        let limits = limits.parsed()?;
        self.gateway()
            .await
            .map_err(|_| UNAVAILABLE)?
            .control()
            .set_model_limits(id, version, limits)
            .await
            .map_err(limits_error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{DataDirectory, Gateway};

    fn limits(context: &str, output: &str) -> ModelLimits {
        ModelLimits {
            context_window_tokens: context.into(),
            max_output_tokens: output.into(),
        }
    }

    #[test]
    fn optional_limits_round_trip_independently_at_the_boundaries() {
        for (input, context, output) in [
            (limits("", ""), None, None),
            (limits("1", ""), Some(1), None),
            (limits("", "1"), None, Some(1)),
            (
                limits("2147483647", "2147483647"),
                Some(2_147_483_647),
                Some(2_147_483_647),
            ),
        ] {
            let stored = input.parsed().unwrap();
            assert_eq!(stored.context_window_tokens, context);
            assert_eq!(stored.max_output_tokens, output);
            assert_eq!(ModelLimits::from(stored), input);
        }
    }

    #[test]
    fn invalid_limits_are_rejected_without_echoing_the_input() {
        for invalid in [
            "0",
            "-1",
            "+1",
            " 1",
            "1 ",
            "１",
            "1.5",
            "1e3",
            "2147483648",
            "18446744073709551616",
        ] {
            for input in [limits(invalid, ""), limits("", invalid)] {
                assert_eq!(
                    input.parsed().err().as_deref(),
                    Some("model limits conflict")
                );
            }
        }
        assert_eq!(
            limits("1024", "1025").parsed().err().as_deref(),
            Some("model limits conflict")
        );
    }

    #[test]
    fn limit_errors_only_expose_actionable_categories() {
        assert_eq!(limits_error(Error::ModelRevoked), "model limits changed");
        assert_eq!(
            limits_error(Error::Config("private details".into())),
            "model limits conflict"
        );
        assert_eq!(
            limits_error(Error::Store("private details".into())),
            "model limits unavailable"
        );
    }

    #[tokio::test]
    async fn limit_commands_require_a_running_gateway() {
        let gateway = Instance::new(Gateway {
            runtime: Runtime::new(DataDirectory::Unavailable, String::new()).into(),
        });
        let read = Gateway::model_limits(gateway.clone(), "id".into(), "version".into()).await;
        assert_eq!(read.unwrap_err(), "model limits unavailable");
        let write =
            Gateway::set_model_limits(gateway, "id".into(), "version".into(), limits("", ""));
        assert_eq!(write.await.unwrap_err(), "model limits unavailable");
    }
}
