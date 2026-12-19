use tokio::io::AsyncWrite;
use tokio_util::sync::CancellationToken;

use crate::{store::CallFilter, Result};

use super::{CallExportSummary, ControlService};

impl ControlService {
    pub async fn export_calls(
        &self,
        filter: CallFilter<'_>,
        writer: &mut (impl AsyncWrite + Unpin),
        cancellation: &CancellationToken,
    ) -> Result<CallExportSummary> {
        self.store
            .write_call_export(filter, writer, cancellation)
            .await
    }
}
