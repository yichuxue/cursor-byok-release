use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
};

use cursor_server::{Error, control::CallExportSummary};
use nsh_core::prelude::*;
use tokio::{fs::File, io::BufWriter};
use tokio_util::sync::CancellationToken;

use crate::{CallQuery, runtime::Runtime};

#[derive(JsObject)]
pub struct CallExportDialog {
    pub title: String,
    pub save_label: String,
}

#[derive(JsObject, Default)]
pub struct CallExportResult {
    pub cancelled: bool,
    pub total_calls: i64,
    pub exported_calls: i64,
    pub exported_attempts: i64,
    pub omitted_attempts: i64,
    pub truncated: bool,
    pub truncation_reasons: Vec<String>,
    pub file_name: String,
}

impl CallExportResult {
    pub(crate) fn cancelled() -> Self {
        Self {
            cancelled: true,
            ..Default::default()
        }
    }

    pub(crate) fn saved(summary: CallExportSummary, file_name: String) -> Self {
        let mut truncation_reasons = Vec::new();
        for reason in summary.truncation_reasons {
            if matches!(
                reason,
                "record_bytes" | "bytes" | "calls" | "attempts_per_call"
            ) && !truncation_reasons.iter().any(|known| known == reason)
            {
                truncation_reasons.push(reason.to_owned());
            }
        }
        Self {
            cancelled: false,
            total_calls: summary.total_calls,
            exported_calls: summary.exported_calls,
            exported_attempts: summary.exported_attempts,
            omitted_attempts: summary.omitted_attempts_in_exported_calls,
            truncated: summary.truncated,
            truncation_reasons,
            file_name,
        }
    }
}

pub(crate) struct ExportState {
    active: Arc<Mutex<Option<CancellationToken>>>,
    busy_error: &'static str,
}

pub(crate) struct ActiveExport {
    active: Arc<Mutex<Option<CancellationToken>>>,
    pub(crate) cancellation: CancellationToken,
}

impl ExportState {
    pub(crate) fn new(busy_error: &'static str) -> Self {
        Self {
            active: Arc::default(),
            busy_error,
        }
    }

    pub(crate) fn start(&self, cancellation: CancellationToken) -> Result<ActiveExport, String> {
        let mut active = self.active.lock().unwrap();
        if active.is_some() {
            return Err(self.busy_error.into());
        }
        *active = Some(cancellation.clone());
        Ok(ActiveExport {
            active: self.active.clone(),
            cancellation,
        })
    }

    pub(crate) fn cancel(&self) {
        if let Some(cancellation) = &*self.active.lock().unwrap() {
            cancellation.cancel();
        }
    }
}

impl Drop for ActiveExport {
    fn drop(&mut self) {
        self.cancellation.cancel();
        self.active.lock().unwrap().take();
    }
}

impl ActiveExport {
    pub(crate) async fn save_dialog_path(
        self,
        answer: impl Future<Output = Result<Option<PathBuf>, String>>,
    ) -> Result<Option<(PathBuf, Self)>, String> {
        let result = answer.await;
        if self.cancellation.is_cancelled() {
            return Ok(None);
        }
        let path = result.map_err(|_| "save dialog unavailable")?;
        Ok(path.map(|path| (path, self)))
    }
}

impl Runtime {
    pub(crate) async fn export_calls_to(
        &self,
        query: CallQuery,
        path: PathBuf,
        exporting: ActiveExport,
    ) -> Result<CallExportResult, String> {
        if exporting.cancellation.is_cancelled() {
            return Ok(CallExportResult::cancelled());
        }
        let filter = query.filter()?;
        let file_name = path
            .file_name()
            .ok_or("invalid export location")?
            .to_string_lossy()
            .into_owned();
        let parent = path
            .parent()
            .filter(|_| path.is_absolute())
            .ok_or("invalid export location")?;
        let gateway = self.gateway().await?;
        let temporary = tempfile::Builder::new()
            .prefix(".cursor-byok-export-")
            .tempfile_in(parent)
            .map_err(|_| "export file unavailable")?;
        let output = temporary.reopen().map_err(|_| "export file unavailable")?;
        let mut writer = BufWriter::new(File::from_std(output));
        let result = gateway
            .control()
            .export_calls(filter, &mut writer, &exporting.cancellation)
            .await;
        let summary = match result {
            Ok(summary) => summary,
            Err(Error::Cancelled) => return Ok(CallExportResult::cancelled()),
            Err(_) => return Err("call export failed".into()),
        };
        tokio::select! {
            biased;
            _ = exporting.cancellation.cancelled() => return Ok(CallExportResult::cancelled()),
            result = writer.get_ref().sync_all() => result.map_err(|_| "export file unavailable")?,
        }
        drop(writer);
        if exporting.cancellation.is_cancelled() {
            return Ok(CallExportResult::cancelled());
        }
        temporary
            .persist(&path)
            .map_err(|_| "export file unavailable")?;
        Ok(CallExportResult::saved(summary, file_name))
    }
}
