use crate::Result;

use super::{ControlService, LocalDiagnosticData};

impl ControlService {
    pub async fn local_diagnostics(&self) -> Result<LocalDiagnosticData> {
        self.store.local_diagnostics().await
    }
}
