use std::path::PathBuf;

use nsh_core::prelude::*;
use tokio::{fs::File, io::AsyncWriteExt};

use crate::{export::ActiveExport, runtime::Runtime};

#[derive(JsObject)]
pub struct DiagnosticDialog {
    pub title: String,
    pub save_label: String,
}

#[derive(JsObject, Default)]
pub struct DiagnosticResult {
    pub cancelled: bool,
    pub file_name: String,
}

impl DiagnosticResult {
    pub(crate) fn cancelled() -> Self {
        Self {
            cancelled: true,
            ..Default::default()
        }
    }
}

impl Runtime {
    pub(crate) async fn save_diagnostics_to(
        &self,
        path: PathBuf,
        reporting: ActiveExport,
    ) -> Result<DiagnosticResult, String> {
        let report = tokio::select! {
            biased;
            _ = reporting.cancellation.cancelled() => return Ok(DiagnosticResult::cancelled()),
            result = self.local_diagnostic_report() => result?,
        };
        let mut bytes =
            serde_json::to_vec_pretty(&report).map_err(|_| "diagnostic serialization failed")?;
        bytes.push(b'\n');
        if bytes.len() > 1024 * 1024 {
            return Err("diagnostic report exceeds file limit".into());
        }
        let file_name = path
            .file_name()
            .ok_or("invalid diagnostic location")?
            .to_string_lossy()
            .into_owned();
        let parent = path
            .parent()
            .filter(|_| path.is_absolute())
            .ok_or("invalid diagnostic location")?;
        let temporary = tempfile::Builder::new()
            .prefix(".cursor-byok-diagnostics-")
            .tempfile_in(parent)
            .map_err(|_| "diagnostic file unavailable")?;
        let output = temporary
            .reopen()
            .map_err(|_| "diagnostic file unavailable")?;
        let mut file = File::from_std(output);
        tokio::select! {
            biased;
            _ = reporting.cancellation.cancelled() => return Ok(DiagnosticResult::cancelled()),
            result = async {
                file.write_all(&bytes).await?;
                file.sync_all().await
            } => result.map_err(|_| "diagnostic file unavailable")?,
        }
        drop(file);
        if reporting.cancellation.is_cancelled() {
            return Ok(DiagnosticResult::cancelled());
        }
        temporary
            .persist(&path)
            .map_err(|_| "diagnostic file unavailable")?;
        Ok(DiagnosticResult {
            cancelled: false,
            file_name,
        })
    }
}
