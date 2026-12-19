//! Exposes the in-process ControlService.
mod diagnostics;
mod discovery;
mod export;
mod service;

pub use crate::store::{
    CallExportLimits, CallExportSummary, StatisticsStoragePreview, StatisticsStorageRows,
    StatisticsStorageScope, UpgradeBackup,
};
pub use crate::store::{
    DiagnosticAggregate, DiagnosticCalls, DiagnosticCount, DiagnosticDatabase, DiagnosticLatency,
    DiagnosticPerformance, LocalDiagnosticData,
};
pub use discovery::DiscoveredModel;
pub use service::{
    CallDetail, CallSummary, ControlService, CursorTraceArtifactDetail, CursorTraceDetail,
    DiscoveredModels, ModelConnectivityResult, ModelDiscoveryInput, ModelTestKind,
    ModelTestReceipt, ObservabilitySettings, StatisticsCleanupPreview,
};
