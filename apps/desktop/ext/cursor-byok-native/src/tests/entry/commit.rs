use std::{
    sync::{Arc, OnceLock},
    time::Duration,
};

use nsh_core::Points;

use super::{EngineContext, expect_editor_status, launch_in, quit, save_model};
use crate::{
    CommitDraft,
    runtime::Runtime,
    tests::{desktop, draft, edit, provider, recorded_calls, unopened_fixture},
};

fn settings(model: &str) -> CommitDraft {
    CommitDraft {
        model_id: model.into(),
        prompt: "Write a short summary".into(),
        locale: "en-US".into(),
        diff_limit: 1_000,
    }
}

async fn configure(runtime: &Runtime, url: &str) -> Result<String, String> {
    runtime
        .save_channel(draft(url, "Local"), vec!["local-chat".into()])
        .await?;
    let id = runtime.snapshot().await?.models.remove(0).id;
    runtime.set_commit_settings(settings(&id)).await?;
    Ok(id)
}

#[tokio::test]
async fn commit_settings_require_start_and_an_enabled_model() -> Result<(), String> {
    let directory = tempfile::tempdir().unwrap();
    let runtime = unopened_fixture(&directory);
    assert!(runtime.commit_settings().await.is_err());
    assert!(runtime.set_commit_settings(settings("")).await.is_err());
    assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 0);
    runtime.start().await?;
    let initial = runtime.commit_settings().await?;
    assert!(initial.model_id.is_empty() && initial.prompt.is_empty());
    assert_eq!(initial.locale, "zh-CN");
    assert_eq!(initial.diff_limit, 40_000);
    let (url, requests) = provider(false).await;
    let model = configure(&runtime, &url).await?;
    for invalid in [
        settings(" \t"),
        settings("not-a-model"),
        settings("plugin:fixture/provider/model"),
        CommitDraft {
            locale: "other".into(),
            ..settings(&model)
        },
        CommitDraft {
            prompt: "  \n".into(),
            ..settings(&model)
        },
        CommitDraft {
            prompt: "🚀".repeat(16 * 1024) + "!",
            ..settings(&model)
        },
        CommitDraft {
            diff_limit: -1,
            ..settings(&model)
        },
        CommitDraft {
            diff_limit: 999,
            ..settings(&model)
        },
        CommitDraft {
            diff_limit: 40_001,
            ..settings(&model)
        },
    ] {
        let error = runtime.set_commit_settings(invalid).await.unwrap_err();
        assert!(matches!(
            error.as_str(),
            "invalid commit settings" | "commit settings save failed"
        ));
        assert_eq!(runtime.commit_settings().await?, settings(&model));
    }
    runtime.shutdown().await;
    assert!(runtime.commit_settings().await.is_err());

    let restored = desktop(&directory).await;
    assert_eq!(restored.commit_settings().await?, settings(&model));
    restored.set_commit_settings(initial).await?;
    let channel = restored.snapshot().await?.channels.remove(0);
    restored.save_channel(edit(&channel), vec![]).await?;
    let disabled = restored.set_commit_settings(settings(&model)).await;
    assert_eq!(disabled.unwrap_err(), "commit settings save failed");
    assert!(restored.commit_settings().await?.model_id.is_empty());
    assert!(recorded_calls(&restored).await.is_empty());
    assert!(requests.is_empty());
    restored.shutdown().await;
    Ok(())
}

#[test]
fn desktop_entry_saves_and_persists_commit_settings_without_changing_default() -> Result<(), String>
{
    let directory = tempfile::tempdir().unwrap();
    let server = tokio::runtime::Runtime::new().unwrap();
    let (url, requests) = server.block_on(provider(false));
    let context = EngineContext::default().with(OnceLock::<Arc<Runtime>>::new());
    let slot = context.get::<OnceLock<Arc<Runtime>>>().unwrap();
    let mut app = launch_in(&directory, context)?;
    expect_editor_status(&mut app, "Off")?;
    save_model(&mut app, &url)?;
    let runtime = slot.get().unwrap();
    let model = server.block_on(runtime.snapshot())?.models.remove(0);

    app.press("nav-settings")?;
    app.wait_for("settings-scroll")?;
    app.wait_for("commit-edit")?;
    let scroll = app.screen().layout("settings-scroll")?.unwrap();
    let edit_button = app.screen().layout("commit-edit")?.unwrap();
    let offset = edit_button.bounds.origin.y - scroll.bounds.origin.y;
    if offset > Points(1.0) {
        app.scroll("settings-scroll", offset)?;
    }
    app.press("commit-edit")?;
    app.wait_for("commit-model")?;
    app.press("commit-model")?;
    let choice = format!(
        "Local · {} · local-chat",
        url.strip_prefix("http://").unwrap()
    );
    app.press(&choice)?;
    app.type_text("commit-prompt", "Write a concise summary")?;
    app.clear("commit-limit")?;
    app.type_text("commit-limit", "2048")?;
    app.press("commit-save")?;
    app.wait_for_gone("commit-save", Duration::from_secs(5))?;

    let saved = server.block_on(runtime.commit_settings())?;
    assert_eq!(saved.model_id, model.id);
    assert_eq!(saved.prompt, "Write a concise summary");
    assert_eq!(saved.diff_limit, 2048);
    assert!(!server.block_on(runtime.snapshot())?.models[0].is_default);
    assert!(server.block_on(recorded_calls(runtime)).is_empty());
    quit(app)?;
    drop(slot);

    let context = EngineContext::default().with(OnceLock::<Arc<Runtime>>::new());
    let reopened_slot = context.get::<OnceLock<Arc<Runtime>>>().unwrap();
    let mut reopened = launch_in(&directory, context)?;
    expect_editor_status(&mut reopened, "Off")?;
    let restored = server.block_on(reopened_slot.get().unwrap().commit_settings())?;
    assert_eq!(restored, saved);
    quit(reopened)?;
    assert!(requests.is_empty());
    Ok(())
}
