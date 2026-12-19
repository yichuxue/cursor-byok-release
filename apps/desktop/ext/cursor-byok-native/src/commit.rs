use cursor_server::store::{CommitPromptLocale, CommitSettings, DEFAULT_COMMIT_DIFF_LIMIT};
use nsh_core::prelude::*;

use crate::runtime::Runtime;

#[derive(JsObject, Debug, PartialEq, Eq)]
pub struct CommitDraft {
    pub model_id: String,
    pub prompt: String,
    pub locale: String,
    pub diff_limit: i64,
}

impl Runtime {
    pub async fn commit_settings(&self) -> Result<CommitDraft, String> {
        let settings = self
            .gateway()
            .await?
            .control()
            .commit_settings()
            .await
            .map_err(|_| "commit settings unavailable")?;
        Ok(CommitDraft {
            model_id: settings.model_id,
            prompt: settings.prompt,
            locale: match settings.prompt_locale {
                CommitPromptLocale::ZhCn => "zh-CN",
                CommitPromptLocale::EnUs => "en-US",
            }
            .into(),
            diff_limit: settings.diff_limit as i64,
        })
    }

    pub async fn set_commit_settings(&self, draft: CommitDraft) -> Result<(), String> {
        let gateway = self.gateway().await?;
        let diff_limit =
            usize::try_from(draft.diff_limit).map_err(|_| "invalid commit settings")?;
        if draft.model_id.trim() != draft.model_id
            || (!draft.prompt.is_empty() && draft.prompt.trim().is_empty())
            || draft.prompt.len() > 64 * 1024
            || !(1_000..=DEFAULT_COMMIT_DIFF_LIMIT).contains(&diff_limit)
        {
            return Err("invalid commit settings".into());
        }
        let prompt_locale = match draft.locale.as_str() {
            "zh-CN" => CommitPromptLocale::ZhCn,
            "en-US" => CommitPromptLocale::EnUs,
            _ => return Err("invalid commit settings".into()),
        };
        gateway
            .control()
            .set_commit_settings(CommitSettings {
                model_id: draft.model_id,
                prompt: draft.prompt,
                prompt_locale,
                diff_limit,
            })
            .await
            .map(|_| ())
            .map_err(|_| "commit settings save failed".into())
    }
}
