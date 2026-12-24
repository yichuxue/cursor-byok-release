//! Manages the optional `agent-host-daemon` (`daemon.cjs`) proxy hook for
//! Cursor's Agents Window (`grok-agents`).
//!
//! Why `daemon.cjs` tail (right before `runDaemonProcess`) instead of
//! `~/.grok/agent-host-daemon/versions/<gen>/agent-harness.cjs` or file head:
//!
//! 1. `agent-harness.cjs` is cryptographically verified by `daemon.cjs` via
//!    Ed25519 (`manifest.sig`) plus dual SHA-256 checks (`checkPayload` and
//!    `loadPackedEntry`); any byte change causes immediate rejection.
//! 2. `daemon.cjs` is the actual process entrypoint (`grok-agents`), is not
//!    listed in `product.json` checksums, and is only syntax-checked via
//!    `node --check` before launch.
//! 3. On detached launches (`launchd` / `systemd`), `daemon.cjs` runs
//!    `applyEnvironmentFile()` near startup, which clears and replaces
//!    `process.env`. Placing the hook immediately before `runDaemonProcess()`
//!    runs after `applyEnvironmentFile()` and before `keepDaemonEnvOutOfShells`,
//!    `routeNodeHttpThroughEnvProxy`, `createEnvProxyFetch`, and `parseDaemonProcessArgs`.
//! 4. Original file backups and SHA-256 metadata are stored under
//!    `<data_dir>/daemon-patch/` (never inside Cursor's app bundle) so restore
//!    can verify hashes, detect concurrent changes, and never overwrite a
//!    newer clean Cursor update with an older backup.
//! 5. When direct writes to Cursor's install directory are blocked (for example
//!    macOS App Management TCC on `/Applications/Cursor.app`, Windows
//!    `Program Files`, or root-owned Linux packages), changes are staged under
//!    `<data_dir>/daemon-patch/` together with a SHA-256 verified helper script
//!    that can be launched in Terminal / elevated or copied manually.

use std::{
    fmt::Write as _,
    fs::{self, File},
    io::{self, Read as _, Seek as _, SeekFrom},
    path::{Path, PathBuf},
    process::Command,
    time::UNIX_EPOCH,
};

use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use super::{Error, Result, TakeoverIntent};

const MARKER_START: &str = "/* >>> cursor-byok daemon-proxy >>> */";
const MARKER_END: &str = "/* <<< cursor-byok daemon-proxy <<< */";
const HOOK_TEMPLATE: &str = include_str!("daemon_proxy_hook.js");
pub(super) const LATCH_HOOK_TEMPLATE: &str = include_str!("daemon_latch_hook.js");
const STATE_PATH_PLACEHOLDER: &str = "__CBN_STATE_PATH__";
const CA_PATH_PLACEHOLDER: &str = "__CBN_CA_PATH__";
const LATCH_HOOK_PLACEHOLDER: &str = "__CBN_LATCH_HOOK__";
const ENV_DAEMON_PATH: &str = "CURSOR_BYOK_DAEMON_CJS";
const DAEMON_RELATIVE_PATH: &str =
    "extensions/cursor-agent-host/dist/agent-host-daemon/dist/bin/daemon.cjs";
const ENTRY_ANCHORS: [&str; 2] = [
    "void runDaemonProcess(process.argv.slice(2))",
    "runDaemonProcess(process.argv.slice(2))",
];
const BACKUP_SUBDIR: &str = "daemon-patch";
const PENDING_STATE_FILE: &str = "pending.json";
const DIRECT_RESTORE_STATE_FILE: &str = "direct-restore.json";
const APPLY_POSIX_SCRIPT: &str = "apply.sh";
const RESTORE_POSIX_SCRIPT: &str = "restore.sh";
const APPLY_WINDOWS_SCRIPT: &str = "apply.ps1";
const RESTORE_WINDOWS_SCRIPT: &str = "restore.ps1";
/// Tail window used only when a saved `(len, mtime)` metadata fingerprint
/// already matches on disk, avoiding full ~23 MiB reads on steady-state polls.
const FAST_TAIL_BYTES: u64 = 32 * 1024;
#[cfg(target_os = "macos")]
const MACOS_APP_MANAGEMENT_URL: &str =
    "x-apple.systempreferences:com.apple.preference.security?Privacy_AppBundles";

/// Observed on-disk state of Cursor's `daemon.cjs` across discovered installs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentsWindowState {
    /// No `daemon.cjs` installation was found on disk.
    NotFound,
    /// At least one `daemon.cjs` exists and none carries our managed block.
    Disabled,
    /// Every discovered `daemon.cjs` carries our current managed block.
    Enabled,
    /// At least one target carries an older managed block or targets disagree.
    Outdated,
    /// The user previously enabled Agents Window, but `daemon.cjs` is now
    /// clean (for example after a Cursor update overwrote it).
    Overwritten,
    /// At least one target could not be read or inspected.
    Unreadable,
}

/// Outcome of an explicit Agents Window apply or restore request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PatchOutcome {
    /// Every discovered target reached the requested state directly.
    Completed,
    /// At least one target hit OS permissions and a helper script was staged.
    Staged,
}

/// Outcome of launching a staged Agents Window helper script.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PendingCommandOutcome {
    /// Launched the staged helper script.
    Launched,
    /// The staged action was already satisfied on disk before launching
    /// (for example the user ran the script manually).
    AlreadyCompleted(AgentsWindowAction),
}

/// On-disk inspection result together with any staged plan that just finished.
pub(super) struct AgentsWindowInspection {
    pub status: AgentsWindowStatus,
    pub completed_pending: Option<AgentsWindowAction>,
}

/// A staged action waiting for elevated or terminal execution after a direct
/// write was blocked by OS permissions.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentsWindowAction {
    /// Apply or refresh the managed `daemon.cjs` proxy hook.
    Apply,
    /// Strip the managed proxy hook and restore the original `daemon.cjs`.
    Restore,
}

/// Snapshot of the independent Agents Window (`daemon.cjs`) integration.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentsWindowStatus {
    /// Observed state of discovered `daemon.cjs` files.
    pub state: AgentsWindowState,
    /// Discovered existing `daemon.cjs` paths on this machine.
    pub target_paths: Vec<String>,
    /// Present when direct writing hit a permission error and a verified helper
    /// script is staged and still awaiting execution.
    pub pending_action: Option<AgentsWindowAction>,
    /// Copyable terminal command for the staged script, when `pending_action` is set.
    pub manual_command: Option<String>,
    /// Whether this platform can launch the staged command directly via OS
    /// elevation (Windows UAC `PowerShell` or Linux `pkexec`). On macOS,
    /// `Terminal.app` and `sudo` cannot bypass TCC App Management, so users
    /// grant App Management in System Settings or run the command in an
    /// already-authorized terminal.
    pub can_run_in_terminal: bool,
    /// Whether this platform has macOS App Management privacy settings.
    pub can_open_app_management: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SingleFileState {
    Missing,
    Clean,
    Applied,
    Outdated,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FileFingerprint {
    len: u64,
    mtime_ns: Option<u128>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BackupMetadata {
    target_path: String,
    original_sha256: String,
    patched_sha256: String,
    patched_len: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    patched_mtime_ns: Option<u128>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PendingStagedPlan {
    action: AgentsWindowAction,
    script_path: PathBuf,
    manual_command: String,
    staged_files: Vec<PathBuf>,
}

/// Durable completion evidence written immediately before a direct
/// `set_agents_window(Disabled)` strips `daemon.cjs`. Kept separate from
/// `pending.json` so it can never overwrite an executable staged plan, never
/// expose an empty/fake command, and verifies each target's exact restored
/// SHA-256 so an interrupted direct disable followed by a Cursor update still
/// reports `Overwritten`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DirectRestoreTarget {
    target_path: PathBuf,
    restored_sha256: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DirectRestoreRecord {
    targets: Vec<DirectRestoreTarget>,
}

struct PreparedRestore {
    path: PathBuf,
    before: FileFingerprint,
    contents: String,
    restored_bytes: Vec<u8>,
    before_sha256: String,
    after_sha256: String,
    unix_mode: u32,
}

struct StagedTarget {
    target: PathBuf,
    staged_path: PathBuf,
    before_sha256: String,
    after_sha256: String,
    unix_mode: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum InspectMode {
    /// Observe current on-disk state without writing metadata caches, deleting
    /// backups, or consuming `pending.json` / `direct-restore.json` artifacts.
    ReadOnly,
    /// Inspect and reconcile local metadata caches, backups, and completed
    /// artifacts. Completed `pending.json` / `direct-restore.json` records are
    /// only removed once `persisted_intent_enabled` matches the completed action
    /// (`true` for Apply, `false` for Restore), keeping recoverable evidence on
    /// disk across interleavings and write failures.
    Reconcile { persisted_intent_enabled: bool },
    /// Test-only reconcile for standalone `CursorDaemonPatcher` unit tests that
    /// do not own `harness.json`.
    #[cfg(test)]
    ReconcileWithoutHarnessState,
}

impl InspectMode {
    const fn is_reconcile(self) -> bool {
        !matches!(self, Self::ReadOnly)
    }

    const fn can_consume_completed(self, action: AgentsWindowAction) -> bool {
        match self {
            Self::ReadOnly => false,
            Self::Reconcile {
                persisted_intent_enabled,
            } => matches!(action, AgentsWindowAction::Apply) == persisted_intent_enabled,
            #[cfg(test)]
            Self::ReconcileWithoutHarnessState => true,
        }
    }
}

#[cfg(test)]
type TestPendingLauncher =
    std::sync::Arc<dyn Fn(AgentsWindowAction, &Path) -> Result<()> + Send + Sync>;

#[cfg(test)]
#[derive(Clone)]
struct PendingLauncher(TestPendingLauncher);

#[cfg(test)]
impl std::fmt::Debug for PendingLauncher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PendingLauncher(..)")
    }
}

/// Manages the reversible proxy hook, local backups, and staged fallback
/// scripts for Cursor's `daemon.cjs`.
#[derive(Clone, Debug)]
pub(super) struct CursorDaemonPatcher {
    data_dir: PathBuf,
    targets: Vec<PathBuf>,
    #[cfg(test)]
    test_launcher: Option<PendingLauncher>,
}

impl CursorDaemonPatcher {
    /// Discovers standard Cursor installation paths on this platform plus an
    /// optional `CURSOR_BYOK_DAEMON_CJS` override.
    pub(super) fn managed(data_dir: PathBuf) -> Self {
        Self {
            data_dir,
            targets: discover_daemon_targets(),
            #[cfg(test)]
            test_launcher: None,
        }
    }

    /// Explicit target paths for unit tests; never touches a real Cursor install.
    #[cfg(test)]
    pub(super) fn at(data_dir: PathBuf, targets: Vec<PathBuf>) -> Self {
        Self {
            data_dir,
            targets,
            test_launcher: None,
        }
    }

    /// Replaces the platform elevation launcher in tests without spawning OS prompts.
    #[cfg(all(test, unix))]
    pub(super) fn with_test_launcher<F>(mut self, launcher: F) -> Self
    where
        F: Fn(AgentsWindowAction, &Path) -> Result<()> + Send + Sync + 'static,
    {
        self.test_launcher = Some(PendingLauncher(std::sync::Arc::new(launcher)));
        self
    }

    /// Inspects all discovered targets without modifying Cursor files, and
    /// clears any staged helper artifacts once their desired state is observed.
    #[cfg(test)]
    pub(super) fn status(&self) -> AgentsWindowStatus {
        self.inspect().status
    }

    /// Inspects all discovered targets without modifying Cursor files, returning
    /// both the observed status and whether a previously staged action just
    /// completed on disk.
    #[cfg(test)]
    pub(super) fn inspect(&self) -> AgentsWindowInspection {
        self.inspect_with_mode(InspectMode::ReconcileWithoutHarnessState)
    }

    /// Inspects all discovered targets without modifying Cursor files.
    ///
    /// When `mode` is [`InspectMode::ReadOnly`], shared state under
    /// `<data_dir>/daemon-patch/` (metadata caches, backups, `pending.json`,
    /// `direct-restore.json`, and staged scripts) is never written or removed so
    /// contended/read-only instances cannot consume completion signals owned by
    /// the primary instance.
    pub(super) fn inspect_with_mode(&self, mode: InspectMode) -> AgentsWindowInspection {
        let expected_block = render_managed_block(&self.data_dir);
        let mut target_paths = Vec::new();
        let mut applied = 0usize;
        let mut clean = 0usize;
        let mut state_override = None;

        for target in &self.targets {
            match inspect_target(&self.data_dir, target, &expected_block, mode) {
                Ok(SingleFileState::Missing) => {}
                Ok(SingleFileState::Applied) => {
                    target_paths.push(target.display().to_string());
                    applied += 1;
                }
                Ok(SingleFileState::Clean) => {
                    target_paths.push(target.display().to_string());
                    clean += 1;
                }
                Ok(SingleFileState::Outdated) => {
                    target_paths.push(target.display().to_string());
                    state_override.get_or_insert(AgentsWindowState::Outdated);
                }
                Err(error) => {
                    tracing::warn!(
                        %error,
                        path = %target.display(),
                        "could not inspect Cursor agent-host daemon entrypoint"
                    );
                    target_paths.push(target.display().to_string());
                    state_override = Some(AgentsWindowState::Unreadable);
                }
            }
        }

        let found = target_paths.len();
        let state = if let Some(override_state) = state_override {
            override_state
        } else if found == 0 {
            AgentsWindowState::NotFound
        } else if applied == found {
            AgentsWindowState::Enabled
        } else if clean == found {
            AgentsWindowState::Disabled
        } else {
            AgentsWindowState::Outdated
        };

        let direct_restore = load_direct_restore_state(&self.data_dir, state);
        let (pending_action, manual_command, can_run_in_terminal, completed_pending) =
            if direct_restore == DirectRestoreState::CompletedMatch {
                // SHA-256-verified direct restore supersedes any obsolete
                // pre-restore `pending.json` (for example a blocked `Outdated`
                // Apply staged before the user directly disabled). A newer
                // Apply cannot coexist because `apply_all` clears
                // `direct-restore.json` before staging.
                // Always clear obsolete `pending.json` BEFORE removing
                // `direct-restore.json` so a failed/interrupted cleanup can
                // never leave an executable stale Apply behind.
                if mode.can_consume_completed(AgentsWindowAction::Restore)
                    && clear_pending_artifacts(&self.data_dir)
                {
                    clear_direct_restore_record(&self.data_dir);
                }
                (None, None, false, Some(AgentsWindowAction::Restore))
            } else {
                if direct_restore == DirectRestoreState::StaleOrMismatch && mode.is_reconcile() {
                    clear_direct_restore_record(&self.data_dir);
                }
                match load_active_pending(&self.data_dir, state, mode) {
                    PendingPlanState::Active(plan) => {
                        let can_run = can_launch_pending(&plan);
                        (Some(plan.action), Some(plan.manual_command), can_run, None)
                    }
                    PendingPlanState::Completed(action) => (None, None, false, Some(action)),
                    PendingPlanState::None => (None, None, false, None),
                }
            };

        let restore_awaiting_intent_sync = completed_pending == Some(AgentsWindowAction::Restore)
            && !mode.can_consume_completed(AgentsWindowAction::Restore);
        if mode.is_reconcile()
            && pending_action != Some(AgentsWindowAction::Apply)
            && !restore_awaiting_intent_sync
            && matches!(
                state,
                AgentsWindowState::Disabled | AgentsWindowState::NotFound
            )
        {
            for target in &self.targets {
                remove_backup_files(&self.data_dir, target);
            }
        }

        AgentsWindowInspection {
            status: AgentsWindowStatus {
                state,
                target_paths,
                pending_action,
                manual_command,
                can_run_in_terminal,
                can_open_app_management: cfg!(target_os = "macos"),
            },
            completed_pending,
        }
    }

    /// Applies or strips the managed `daemon.cjs` proxy hook.
    ///
    /// Direct atomic writes are attempted first. When the OS denies writes to
    /// Cursor's installation directory (`PermissionDenied`), verified staged
    /// files and an auditable helper script are written under
    /// `<data_dir>/daemon-patch/` instead of failing, and `inspect()` surfaces
    /// the pending action and command.
    pub(super) fn set_enabled(&self, intent: TakeoverIntent) -> Result<PatchOutcome> {
        match intent {
            TakeoverIntent::Enabled => self.apply_all(),
            TakeoverIntent::Disabled => {
                let outcome = self.restore_all_defer_cleanup()?;
                if outcome == PatchOutcome::Completed {
                    self.finalize_disable();
                }
                Ok(outcome)
            }
        }
    }

    /// Strips the managed `daemon.cjs` proxy hook without deleting completion
    /// evidence (`direct-restore.json`, `pending.json`, or backups) yet.
    ///
    /// Callers that persist `agents_window_enabled = false` in `harness.json`
    /// MUST invoke [`Self::finalize_disable`] only after `harness.json` is
    /// durably written so neither concurrent read-only readers nor crashes/write
    /// failures can misclassify an intentional restore as `Overwritten`.
    pub(super) fn restore_all_defer_cleanup(&self) -> Result<PatchOutcome> {
        let mut prepared = Vec::new();
        for target in &self.targets {
            if let Some(item) = prepare_restore_target(&self.data_dir, target)? {
                prepared.push(item);
            }
        }

        if prepared.is_empty() {
            // No target carries our managed block (already clean / Overwritten
            // dismiss / missing). Leave any existing pending.json untouched
            // until the caller durably persists agents_window_enabled = false.
            return Ok(PatchOutcome::Completed);
        }

        let record = DirectRestoreRecord {
            targets: prepared
                .iter()
                .map(|item| DirectRestoreTarget {
                    target_path: item.path.clone(),
                    restored_sha256: item.after_sha256.clone(),
                })
                .collect(),
        };
        write_direct_restore_record(&self.data_dir, &record)?;

        let mut direct_written = 0usize;
        let mut staged = Vec::new();
        for item in prepared {
            let current = match file_fingerprint(&item.path) {
                Ok(current) => current,
                Err(error) => {
                    if direct_written == 0 {
                        clear_direct_restore_record(&self.data_dir);
                    }
                    return Err(error.into());
                }
            };
            if current != Some(item.before) {
                if direct_written == 0 {
                    clear_direct_restore_record(&self.data_dir);
                }
                return Err(Error::Config(format!(
                    "Cursor daemon file changed while preparing restore: {}",
                    item.path.display()
                )));
            }
            match crate::storage::write_if_unchanged(
                &item.path,
                item.contents.as_bytes(),
                &item.restored_bytes,
            ) {
                Ok(()) => {
                    direct_written += 1;
                    tracing::info!(
                        path = %item.path.display(),
                        "restored Cursor agent-host daemon entrypoint"
                    );
                }
                Err(error) if is_permission_denied(&error) => {
                    tracing::info!(
                        %error,
                        path = %item.path.display(),
                        "direct restore of daemon.cjs blocked by OS permissions; staging helper script"
                    );
                    let staged_path = staged_file_path(&self.data_dir, &item.path);
                    crate::storage::write(&staged_path, &item.restored_bytes)?;
                    staged.push(StagedTarget {
                        target: item.path,
                        staged_path,
                        before_sha256: item.before_sha256,
                        after_sha256: item.after_sha256,
                        unix_mode: item.unix_mode,
                    });
                }
                Err(error) => {
                    if direct_written == 0 {
                        clear_direct_restore_record(&self.data_dir);
                    }
                    return Err(error.into());
                }
            }
        }

        if !staged.is_empty() {
            write_pending_plan(&self.data_dir, AgentsWindowAction::Restore, &staged)?;
            clear_direct_restore_record(&self.data_dir);
            return Ok(PatchOutcome::Staged);
        }

        Ok(PatchOutcome::Completed)
    }

    /// Cleans up obsolete staged pending artifacts, `direct-restore.json`, and
    /// backup files after `agents_window_enabled = false` has been durably
    /// persisted. Obsolete `pending.json` is removed first; `direct-restore.json`
    /// is only removed once `pending.json` is no longer executable on disk.
    pub(super) fn finalize_disable(&self) {
        if clear_pending_artifacts(&self.data_dir) {
            clear_direct_restore_record(&self.data_dir);
        }
        for target in &self.targets {
            remove_backup_files(&self.data_dir, target);
        }
    }

    /// Launches the currently staged helper script using the platform's
    /// elevation dialog (Windows `PowerShell` UAC `RunAs` or Linux `pkexec`).
    ///
    /// Re-verifies `ca_state` before launching an active [`AgentsWindowAction::Apply`]
    /// script so an untrusted/missing/invalid CA cannot trigger elevated patching,
    /// while never blocking [`AgentsWindowAction::Restore`] or already-completed
    /// staged actions that require no further disk writes.
    ///
    /// Uses the first read-only probe's `completed_pending` verdict directly
    /// (covering both SHA-256-verified `direct-restore.json` and completed
    /// `pending.json`) without re-reading `direct-restore.json` or deleting
    /// completion evidence before the caller persists `harness.json`.
    pub(super) fn run_pending_command(
        &self,
        ca_state: super::CaState,
    ) -> Result<PendingCommandOutcome> {
        let probe = self.inspect_with_mode(InspectMode::ReadOnly);
        if let Some(action) = probe.completed_pending {
            return Ok(PendingCommandOutcome::AlreadyCompleted(action));
        }
        match load_active_pending(&self.data_dir, probe.status.state, InspectMode::ReadOnly) {
            PendingPlanState::Completed(action) => {
                Ok(PendingCommandOutcome::AlreadyCompleted(action))
            }
            PendingPlanState::Active(plan) => {
                if plan.action == AgentsWindowAction::Apply && ca_state != super::CaState::Ready {
                    return Err(Error::Config(
                        "trust the local CA before enabling Agents Window takeover".into(),
                    ));
                }
                #[cfg(test)]
                if let Some(launcher) = &self.test_launcher {
                    (launcher.0)(plan.action, &plan.script_path)?;
                    return Ok(PendingCommandOutcome::Launched);
                }
                launch_pending_script(&plan)?;
                Ok(PendingCommandOutcome::Launched)
            }
            PendingPlanState::None => {
                // Only clean a malformed or dangling `pending.json`; never
                // touch `direct-restore.json` or backups without persisted intent.
                if pending_state_path(&self.data_dir).exists() {
                    let _ = clear_pending_artifacts(&self.data_dir);
                }
                Err(Error::Config(
                    "there is no pending Agents Window script to run".into(),
                ))
            }
        }
    }

    /// Opens macOS System Settings -> Privacy & Security -> App Management so
    /// the user can grant this app direct write access to Cursor.app.
    pub(super) fn open_app_management_settings() -> Result<()> {
        open_macos_app_management()
    }

    fn apply_all(&self) -> Result<PatchOutcome> {
        let expected_block = render_managed_block(&self.data_dir);
        let mut found = 0usize;
        let mut staged = Vec::new();

        for target in &self.targets {
            match apply_target(&self.data_dir, target, &expected_block)? {
                TargetApplyOutcome::Missing => {}
                TargetApplyOutcome::Applied => {
                    found += 1;
                }
                TargetApplyOutcome::NeedsPermission(entry) => {
                    found += 1;
                    staged.push(entry);
                }
            }
        }

        if found == 0 {
            clear_pending_artifacts(&self.data_dir);
            return Err(Error::Config(
                "could not find Cursor's agent-host daemon (daemon.cjs) on this machine".into(),
            ));
        }

        if staged.is_empty() {
            clear_direct_restore_record(&self.data_dir);
            clear_pending_artifacts(&self.data_dir);
            return Ok(PatchOutcome::Completed);
        }

        clear_direct_restore_record(&self.data_dir);
        write_pending_plan(&self.data_dir, AgentsWindowAction::Apply, &staged)?;
        Ok(PatchOutcome::Staged)
    }
}

enum TargetApplyOutcome {
    Missing,
    Applied,
    NeedsPermission(StagedTarget),
}

fn inspect_target(
    data_dir: &Path,
    path: &Path,
    expected_block: &str,
    mode: InspectMode,
) -> io::Result<SingleFileState> {
    let Some(fingerprint) = file_fingerprint(path)? else {
        return Ok(SingleFileState::Missing);
    };
    if fast_matches_patched(data_dir, path, fingerprint, expected_block)? {
        return Ok(SingleFileState::Applied);
    }
    let contents = fs::read_to_string(path)?;
    let state = classify_contents(&contents, expected_block);
    if state == SingleFileState::Applied && mode.is_reconcile() {
        // Refresh our own `<data_dir>` fingerprint cache after an out-of-band
        // terminal apply so steady-state polls return to the 16 KiB fast tail.
        let stripped = remove_block(&contents);
        let clean_original = stripped.as_deref().unwrap_or(&contents);
        if let Err(error) = save_metadata(data_dir, path, clean_original, &contents, fingerprint) {
            tracing::debug!(%error, path = %path.display(), "could not refresh daemon patch metadata cache");
        }
    }
    Ok(state)
}

fn apply_target(data_dir: &Path, path: &Path, expected_block: &str) -> Result<TargetApplyOutcome> {
    let Some(before) = file_fingerprint(path)? else {
        return Ok(TargetApplyOutcome::Missing);
    };
    if fast_matches_patched(data_dir, path, before, expected_block)? {
        return Ok(TargetApplyOutcome::Applied);
    }

    let contents = fs::read_to_string(path)?;
    let Some(updated) = upsert_block(&contents, expected_block) else {
        return Err(Error::Config(format!(
            "Cursor daemon entrypoint anchor not found in {}",
            path.display()
        )));
    };

    // An older backup can predate edits outside the managed block. The only
    // valid baseline for this revision is the current file minus our block.
    let stripped = remove_block(&contents);
    let clean_original = stripped.as_deref().unwrap_or(&contents);
    save_original_backup(data_dir, path, clean_original.as_bytes())?;
    if updated == contents {
        save_metadata(data_dir, path, clean_original, &contents, before)?;
        return Ok(TargetApplyOutcome::Applied);
    }

    // Guard against concurrent modification (for example Cursor auto-update
    // replacing daemon.cjs while we read and backed up the file).
    let current = file_fingerprint(path)?;
    if current != Some(before) {
        return Err(Error::Config(format!(
            "Cursor daemon file changed while preparing patch: {}",
            path.display()
        )));
    }

    match crate::storage::write_if_unchanged(path, contents.as_bytes(), updated.as_bytes()) {
        Ok(()) => {
            let after = file_fingerprint(path)?.ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    "daemon.cjs disappeared immediately after writing",
                )
            })?;
            save_metadata(data_dir, path, clean_original, &updated, after)?;
            tracing::info!(
                path = %path.display(),
                "patched Cursor agent-host daemon entrypoint"
            );
            Ok(TargetApplyOutcome::Applied)
        }
        Err(error) if is_permission_denied(&error) => {
            tracing::info!(
                %error,
                path = %path.display(),
                "direct write to daemon.cjs blocked by OS permissions; staging helper script"
            );
            let staged_path = staged_file_path(data_dir, path);
            crate::storage::write(&staged_path, updated.as_bytes())?;
            Ok(TargetApplyOutcome::NeedsPermission(StagedTarget {
                target: path.to_path_buf(),
                staged_path,
                before_sha256: sha256_hex(contents.as_bytes()),
                after_sha256: sha256_hex(updated.as_bytes()),
                unix_mode: file_unix_mode(path),
            }))
        }
        Err(error) => Err(error.into()),
    }
}

fn prepare_restore_target(data_dir: &Path, path: &Path) -> Result<Option<PreparedRestore>> {
    let Some(before) = file_fingerprint(path)? else {
        return Ok(None);
    };

    // Always read the full file when stripping so appended content past any
    // tail window can never hide a managed block.
    let contents = fs::read_to_string(path)?;
    let Some(stripped) = remove_block(&contents) else {
        // File does not carry our block (e.g. already clean or replaced by a
        // newer Cursor update). Never overwrite it with an older backup.
        return Ok(None);
    };

    let restored_bytes = choose_restore_bytes(data_dir, path, &contents, &stripped);
    let before_sha256 = sha256_hex(contents.as_bytes());
    let after_sha256 = sha256_hex(&restored_bytes);
    let unix_mode = file_unix_mode(path);
    Ok(Some(PreparedRestore {
        path: path.to_path_buf(),
        before,
        contents,
        restored_bytes,
        before_sha256,
        after_sha256,
        unix_mode,
    }))
}

fn is_permission_denied(error: &io::Error) -> bool {
    if error.kind() == io::ErrorKind::PermissionDenied {
        return true;
    }
    #[cfg(unix)]
    {
        // macOS App Management TCC reports EPERM (1) and read-only / root dirs report EACCES (13).
        matches!(error.raw_os_error(), Some(1 | 13))
    }
    #[cfg(not(unix))]
    {
        false
    }
}

#[cfg(unix)]
fn file_unix_mode(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(path).map_or(0o644, |meta| meta.permissions().mode() & 0o777)
}

#[cfg(not(unix))]
fn file_unix_mode(_path: &Path) -> u32 {
    0o644
}

fn patch_dir(data_dir: &Path) -> PathBuf {
    data_dir.join(BACKUP_SUBDIR)
}

fn pending_state_path(data_dir: &Path) -> PathBuf {
    patch_dir(data_dir).join(PENDING_STATE_FILE)
}

fn direct_restore_state_path(data_dir: &Path) -> PathBuf {
    patch_dir(data_dir).join(DIRECT_RESTORE_STATE_FILE)
}

fn write_direct_restore_record(data_dir: &Path, record: &DirectRestoreRecord) -> Result<()> {
    let dir = patch_dir(data_dir);
    fs::create_dir_all(&dir)?;
    let mut json = serde_json::to_vec_pretty(record)?;
    json.push(b'\n');
    crate::storage::write(&direct_restore_state_path(data_dir), &json)?;
    Ok(())
}

fn clear_direct_restore_record(data_dir: &Path) {
    remove_if_present(&direct_restore_state_path(data_dir));
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DirectRestoreState {
    None,
    CompletedMatch,
    StaleOrMismatch,
}

fn load_direct_restore_state(data_dir: &Path, observed: AgentsWindowState) -> DirectRestoreState {
    let path = direct_restore_state_path(data_dir);
    let raw = match fs::read_to_string(&path) {
        Ok(raw) => raw,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return DirectRestoreState::None,
        Err(error) => {
            tracing::debug!(%error, path = %path.display(), "could not read direct restore journal");
            return DirectRestoreState::None;
        }
    };
    let Ok(record) = serde_json::from_str::<DirectRestoreRecord>(&raw) else {
        return DirectRestoreState::StaleOrMismatch;
    };
    if record.targets.is_empty() || observed != AgentsWindowState::Disabled {
        return DirectRestoreState::StaleOrMismatch;
    }
    let all_match = record.targets.iter().all(|entry| {
        fs::read(&entry.target_path).is_ok_and(|bytes| sha256_hex(&bytes) == entry.restored_sha256)
    });
    if all_match {
        DirectRestoreState::CompletedMatch
    } else {
        DirectRestoreState::StaleOrMismatch
    }
}

fn staged_file_path(data_dir: &Path, target: &Path) -> PathBuf {
    patch_dir(data_dir).join(format!("{}.staged", backup_key(target)))
}

fn write_pending_plan(
    data_dir: &Path,
    action: AgentsWindowAction,
    targets: &[StagedTarget],
) -> Result<()> {
    let dir = patch_dir(data_dir);
    fs::create_dir_all(&dir)?;

    let staged_files: Vec<PathBuf> = targets
        .iter()
        .map(|item| item.staged_path.clone())
        .collect();

    let (script_path, manual_command) = if cfg!(target_os = "windows") {
        let script_name = match action {
            AgentsWindowAction::Apply => APPLY_WINDOWS_SCRIPT,
            AgentsWindowAction::Restore => RESTORE_WINDOWS_SCRIPT,
        };
        let script_path = dir.join(script_name);
        let script = render_windows_script(action, targets);
        crate::storage::write(&script_path, script.as_bytes())?;
        let command = format!(
            "powershell -NoProfile -ExecutionPolicy Bypass -File {}",
            ps_quote(&script_path)
        );
        (script_path, command)
    } else {
        let script_name = match action {
            AgentsWindowAction::Apply => APPLY_POSIX_SCRIPT,
            AgentsWindowAction::Restore => RESTORE_POSIX_SCRIPT,
        };
        let script_path = dir.join(script_name);
        let script = render_posix_script(action, targets);
        crate::storage::write_with_mode(&script_path, script.as_bytes(), 0o755)?;
        let command = format!("sh {}", posix_quote(&script_path));
        (script_path, command)
    };

    let plan = PendingStagedPlan {
        action,
        script_path,
        manual_command,
        staged_files,
    };
    let mut json = serde_json::to_vec_pretty(&plan)?;
    json.push(b'\n');
    crate::storage::write(&pending_state_path(data_dir), &json)?;
    Ok(())
}

enum PendingPlanState {
    None,
    Active(PendingStagedPlan),
    Completed(AgentsWindowAction),
}

fn load_active_pending(
    data_dir: &Path,
    observed: AgentsWindowState,
    mode: InspectMode,
) -> PendingPlanState {
    let path = pending_state_path(data_dir);
    let raw = match fs::read_to_string(&path) {
        Ok(raw) => raw,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return PendingPlanState::None,
        Err(error) => {
            tracing::debug!(%error, path = %path.display(), "could not read pending daemon patch plan");
            return PendingPlanState::None;
        }
    };
    let Ok(plan) = serde_json::from_str::<PendingStagedPlan>(&raw) else {
        if mode.is_reconcile() {
            clear_pending_artifacts(data_dir);
        }
        return PendingPlanState::None;
    };

    let satisfied = match plan.action {
        AgentsWindowAction::Apply => observed == AgentsWindowState::Enabled,
        AgentsWindowAction::Restore => {
            matches!(
                observed,
                AgentsWindowState::Disabled | AgentsWindowState::NotFound
            )
        }
    };
    if satisfied {
        if mode.can_consume_completed(plan.action) {
            clear_pending_artifacts(data_dir);
        }
        return PendingPlanState::Completed(plan.action);
    }
    if !plan.script_path.is_file() || plan.staged_files.iter().any(|staged| !staged.is_file()) {
        if mode.is_reconcile() {
            clear_pending_artifacts(data_dir);
        }
        return PendingPlanState::None;
    }

    PendingPlanState::Active(plan)
}

fn clear_pending_artifacts(data_dir: &Path) -> bool {
    let dir = patch_dir(data_dir);
    let pending_path = pending_state_path(data_dir);
    let staged_files = fs::read_to_string(&pending_path)
        .ok()
        .and_then(|raw| serde_json::from_str::<PendingStagedPlan>(&raw).ok())
        .map(|plan| plan.staged_files)
        .unwrap_or_default();

    // Delete `pending.json` first so the obsolete plan ceases to be executable
    // before removing scripts and staged payloads.
    let pending_cleared = remove_if_present(&pending_path);
    for staged in staged_files {
        let _ = remove_if_present(&staged);
    }
    for name in [
        APPLY_POSIX_SCRIPT,
        RESTORE_POSIX_SCRIPT,
        "apply.command",
        "restore.command",
        APPLY_WINDOWS_SCRIPT,
        RESTORE_WINDOWS_SCRIPT,
    ] {
        let _ = remove_if_present(&dir.join(name));
    }
    pending_cleared && !pending_path.exists()
}

fn remove_if_present(path: &Path) -> bool {
    match fs::remove_file(path) {
        Ok(()) => true,
        Err(error) if error.kind() == io::ErrorKind::NotFound => true,
        Err(error) => {
            tracing::debug!(%error, path = %path.display(), "could not remove staged daemon patch file");
            false
        }
    }
}

fn can_launch_pending(plan: &PendingStagedPlan) -> bool {
    cfg!(any(target_os = "windows", target_os = "linux")) && plan.script_path.is_file()
}

#[cfg(target_os = "macos")]
fn launch_pending_script(_plan: &PendingStagedPlan) -> Result<()> {
    Err(Error::Config(
        "macOS App Management blocks Terminal.app and sudo too; enable this app in System Settings -> Privacy & Security -> App Management and retry, or copy the command into an already-authorized terminal"
            .into(),
    ))
}

#[cfg(target_os = "windows")]
fn launch_pending_script(plan: &PendingStagedPlan) -> Result<()> {
    let command = format!(
        "Start-Process powershell -Verb RunAs -Wait -ArgumentList @('-NoProfile','-ExecutionPolicy','Bypass','-File',{})",
        ps_quote(&plan.script_path)
    );
    let status = Command::new("powershell")
        .args(["-NoProfile", "-Command", &command])
        .status()?;
    if !status.success() {
        return Err(Error::Process(format!(
            "elevated PowerShell exited with {status}"
        )));
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn launch_pending_script(plan: &PendingStagedPlan) -> Result<()> {
    let status = Command::new("pkexec")
        .arg("sh")
        .arg(&plan.script_path)
        .status()?;
    if !status.success() {
        return Err(Error::Process(format!(
            "pkexec exited with {status}; copy and run the command in a terminal instead"
        )));
    }
    Ok(())
}

#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
fn launch_pending_script(_plan: &PendingStagedPlan) -> Result<()> {
    Err(Error::Config(
        "launching the staged script automatically is not supported on this platform".into(),
    ))
}

#[cfg(target_os = "macos")]
fn open_macos_app_management() -> Result<()> {
    let status = Command::new("open")
        .arg(MACOS_APP_MANAGEMENT_URL)
        .status()?;
    if !status.success() {
        return Err(Error::Process(format!(
            "could not open macOS App Management settings (exit status {status})"
        )));
    }
    Ok(())
}

#[cfg(not(target_os = "macos"))]
fn open_macos_app_management() -> Result<()> {
    Err(Error::Config(
        "App Management privacy settings are only available on macOS".into(),
    ))
}

fn render_posix_script(action: AgentsWindowAction, targets: &[StagedTarget]) -> String {
    let verb = match action {
        AgentsWindowAction::Apply => "apply",
        AgentsWindowAction::Restore => "restore",
    };
    let mut script = String::from(
        "#!/bin/sh\n\
# Managed by Cursor BYOK. Verifies SHA-256 before replacing daemon.cjs.\n\
set -eu\n\
\n\
sha256_file() {\n\
  if command -v shasum >/dev/null 2>&1; then\n\
    shasum -a 256 \"$1\" | awk '{print $1}'\n\
  elif command -v sha256sum >/dev/null 2>&1; then\n\
    sha256sum \"$1\" | awk '{print $1}'\n\
  else\n\
    echo \"[cursor-byok] neither shasum nor sha256sum is available\" >&2\n\
    exit 1\n\
  fi\n\
}\n\
\n\
replace_checked() {\n\
  target=\"$1\"\n\
  staged=\"$2\"\n\
  before_hash=\"$3\"\n\
  after_hash=\"$4\"\n\
  mode=\"$5\"\n\
  if [ ! -f \"$target\" ]; then\n\
    echo \"[cursor-byok] target file not found: $target\" >&2\n\
    exit 1\n\
  fi\n\
  if [ ! -f \"$staged\" ]; then\n\
    echo \"[cursor-byok] staged file missing: $staged\" >&2\n\
    exit 1\n\
  fi\n\
  staged_hash=\"$(sha256_file \"$staged\")\"\n\
  if [ \"$staged_hash\" != \"$after_hash\" ]; then\n\
    echo \"[cursor-byok] staged file hash mismatch; aborting\" >&2\n\
    exit 1\n\
  fi\n\
  current_hash=\"$(sha256_file \"$target\")\"\n\
  if [ \"$current_hash\" = \"$after_hash\" ]; then\n\
    echo \"[cursor-byok] already up to date: $target\"\n\
    return 0\n\
  fi\n\
  if [ \"$current_hash\" != \"$before_hash\" ]; then\n\
    echo \"[cursor-byok] target changed since staging; aborting without writing: $target\" >&2\n\
    exit 1\n\
  fi\n\
  target_dir=\"$(dirname \"$target\")\"\n\
  tmp=\"$target_dir/.daemon.cjs.cbn.$$.tmp\"\n\
  use_sudo=0\n\
  if [ ! -w \"$target_dir\" ]; then\n\
    if [ \"$(uname -s)\" = \"Darwin\" ]; then\n\
      dir_uid=\"$(stat -f %u \"$target_dir\" 2>/dev/null || echo '')\"\n\
      my_uid=\"$(id -u)\"\n\
      if [ -n \"$dir_uid\" ] && [ \"$dir_uid\" = \"$my_uid\" ]; then\n\
        echo \"[cursor-byok] macOS App Management blocked writing to $target_dir (sudo cannot bypass TCC).\" >&2\n\
        echo \"[cursor-byok] Grant App Management to Cursor BYOK (or this terminal) in System Settings -> Privacy & Security -> App Management, then retry.\" >&2\n\
        exit 1\n\
      fi\n\
    fi\n\
    use_sudo=1\n\
  fi\n\
  if [ \"$use_sudo\" -eq 0 ]; then\n\
    trap 'rm -f \"$tmp\"' EXIT INT TERM\n\
    cp \"$staged\" \"$tmp\"\n\
    chmod \"$mode\" \"$tmp\"\n\
    mv -f \"$tmp\" \"$target\"\n\
    trap - EXIT INT TERM\n\
  else\n\
    trap 'sudo rm -f \"$tmp\"' EXIT INT TERM\n\
    sudo cp \"$staged\" \"$tmp\"\n\
    sudo chmod \"$mode\" \"$tmp\"\n\
    sudo mv -f \"$tmp\" \"$target\"\n\
    trap - EXIT INT TERM\n\
  fi\n\
  echo \"[cursor-byok] updated: $target\"\n\
}\n\n",
    );
    for item in targets {
        let _ = writeln!(
            script,
            "replace_checked {} {} {} {} {:04o}",
            posix_quote(&item.target),
            posix_quote(&item.staged_path),
            posix_quote_str(&item.before_sha256),
            posix_quote_str(&item.after_sha256),
            item.unix_mode,
        );
    }
    let _ = writeln!(
        script,
        "\necho \"[cursor-byok] Agents Window {verb} completed. Return to Cursor BYOK and refresh status.\""
    );
    script
}

fn render_windows_script(action: AgentsWindowAction, targets: &[StagedTarget]) -> String {
    let verb = match action {
        AgentsWindowAction::Apply => "apply",
        AgentsWindowAction::Restore => "restore",
    };
    let mut script = String::from(
        "# Managed by Cursor BYOK. Verifies SHA-256 before replacing daemon.cjs.\r\n\
$ErrorActionPreference = 'Stop'\r\n\
function Replace-Checked {\r\n\
  param([string]$Target, [string]$Staged, [string]$BeforeHash, [string]$AfterHash)\r\n\
  if (-not (Test-Path -LiteralPath $Target -PathType Leaf)) { throw \"Target file not found: $Target\" }\r\n\
  if (-not (Test-Path -LiteralPath $Staged -PathType Leaf)) { throw \"Staged file missing: $Staged\" }\r\n\
  $stagedHash = (Get-FileHash -Algorithm SHA256 -LiteralPath $Staged).Hash.ToLowerInvariant()\r\n\
  if ($stagedHash -ne $AfterHash) { throw \"Staged file hash mismatch; aborting\" }\r\n\
  $currentHash = (Get-FileHash -Algorithm SHA256 -LiteralPath $Target).Hash.ToLowerInvariant()\r\n\
  if ($currentHash -eq $AfterHash) { Write-Host \"[cursor-byok] already up to date: $Target\"; return }\r\n\
  if ($currentHash -ne $BeforeHash) { throw \"Target changed since staging; aborting without writing: $Target\" }\r\n\
  $dir = Split-Path -Parent $Target\r\n\
  $tmp = Join-Path $dir (\".daemon.cjs.cbn.\" + [Guid]::NewGuid().ToString('N') + \".tmp\")\r\n\
  try {\r\n\
    Copy-Item -LiteralPath $Staged -Destination $tmp -Force\r\n\
    Move-Item -LiteralPath $tmp -Destination $Target -Force\r\n\
  } finally {\r\n\
    if (Test-Path -LiteralPath $tmp) { Remove-Item -LiteralPath $tmp -Force -ErrorAction SilentlyContinue }\r\n\
  }\r\n\
  Write-Host \"[cursor-byok] updated: $Target\"\r\n\
}\r\n\r\n",
    );
    for item in targets {
        let _ = write!(
            script,
            "Replace-Checked -Target {} -Staged {} -BeforeHash {} -AfterHash {}\r\n",
            ps_quote(&item.target),
            ps_quote(&item.staged_path),
            ps_quote_str(&item.before_sha256),
            ps_quote_str(&item.after_sha256),
        );
    }
    let _ = write!(
        script,
        "\r\nWrite-Host \"[cursor-byok] Agents Window {verb} completed. Return to Cursor BYOK and refresh status.\"\r\n"
    );
    script
}

fn posix_quote(path: &Path) -> String {
    posix_quote_str(&path.to_string_lossy())
}

fn posix_quote_str(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn ps_quote(path: &Path) -> String {
    ps_quote_str(&path.to_string_lossy())
}

fn ps_quote_str(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

fn choose_restore_bytes(
    data_dir: &Path,
    path: &Path,
    current_contents: &str,
    stripped: &str,
) -> Vec<u8> {
    if let Some(meta) = load_metadata(data_dir, path)
        && sha256_hex(current_contents.as_bytes()) == meta.patched_sha256
        && let Ok(backup_bytes) = fs::read(backup_file_path(data_dir, path))
        && backup_bytes == stripped.as_bytes()
        && sha256_hex(&backup_bytes) == meta.original_sha256
    {
        return backup_bytes;
    }
    stripped.as_bytes().to_vec()
}

fn classify_contents(contents: &str, expected_block: &str) -> SingleFileState {
    match find_marker_span(contents) {
        Some((start, end)) if &contents[start..end] == expected_block => SingleFileState::Applied,
        Some(_) => SingleFileState::Outdated,
        None => SingleFileState::Clean,
    }
}

fn fast_matches_patched(
    data_dir: &Path,
    path: &Path,
    fingerprint: FileFingerprint,
    expected_block: &str,
) -> io::Result<bool> {
    let Some(meta) = load_metadata(data_dir, path) else {
        return Ok(false);
    };
    if meta.patched_len != fingerprint.len || meta.patched_mtime_ns != fingerprint.mtime_ns {
        return Ok(false);
    }
    let Some(tail) = read_tail(path, FAST_TAIL_BYTES)? else {
        return Ok(false);
    };
    Ok(tail.contains(expected_block))
}

fn file_fingerprint(path: &Path) -> io::Result<Option<FileFingerprint>> {
    let metadata = match fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    if !metadata.is_file() {
        return Ok(None);
    }
    let mtime_ns = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_nanos());
    Ok(Some(FileFingerprint {
        len: metadata.len(),
        mtime_ns,
    }))
}

fn read_tail(path: &Path, limit: u64) -> io::Result<Option<String>> {
    let mut file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Ok(None);
    }
    let start = metadata.len().saturating_sub(limit);
    file.seek(SeekFrom::Start(start))?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok(Some(String::from_utf8_lossy(&bytes).into_owned()))
}

fn backup_key(target: &Path) -> String {
    let mut hasher = Sha256::new();
    hasher.update(target.to_string_lossy().as_bytes());
    hex::encode(hasher.finalize())[..16].to_owned()
}

fn backup_file_path(data_dir: &Path, target: &Path) -> PathBuf {
    patch_dir(data_dir).join(format!("{}.orig", backup_key(target)))
}

fn metadata_file_path(data_dir: &Path, target: &Path) -> PathBuf {
    patch_dir(data_dir).join(format!("{}.json", backup_key(target)))
}

fn load_metadata(data_dir: &Path, target: &Path) -> Option<BackupMetadata> {
    let raw = fs::read_to_string(metadata_file_path(data_dir, target)).ok()?;
    serde_json::from_str(&raw).ok()
}

fn save_original_backup(data_dir: &Path, target: &Path, original: &[u8]) -> io::Result<()> {
    let path = backup_file_path(data_dir, target);
    crate::storage::write(&path, original)
}

fn save_metadata(
    data_dir: &Path,
    target: &Path,
    clean_original: &str,
    patched: &str,
    fingerprint: FileFingerprint,
) -> io::Result<()> {
    let meta = BackupMetadata {
        target_path: target.display().to_string(),
        original_sha256: sha256_hex(clean_original.as_bytes()),
        patched_sha256: sha256_hex(patched.as_bytes()),
        patched_len: fingerprint.len,
        patched_mtime_ns: fingerprint.mtime_ns,
    };
    let mut json = serde_json::to_vec_pretty(&meta)
        .map_err(|error| io::Error::other(format!("serialize daemon patch metadata: {error}")))?;
    json.push(b'\n');
    crate::storage::write(&metadata_file_path(data_dir, target), &json)
}

fn remove_backup_files(data_dir: &Path, target: &Path) {
    for path in [
        backup_file_path(data_dir, target),
        metadata_file_path(data_dir, target),
    ] {
        remove_if_present(&path);
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

fn find_marker_span(contents: &str) -> Option<(usize, usize)> {
    let start = contents.rfind(MARKER_START)?;
    let after_start = start + MARKER_START.len();
    let end_rel = contents[after_start..].find(MARKER_END)?;
    let end = after_start + end_rel + MARKER_END.len();
    Some((start, end))
}

fn find_entry_anchor(contents: &str) -> Option<usize> {
    ENTRY_ANCHORS
        .iter()
        .find_map(|anchor| contents.rfind(anchor))
}

fn upsert_block(contents: &str, block: &str) -> Option<String> {
    if let Some((start, end)) = find_marker_span(contents) {
        if &contents[start..end] == block {
            return Some(contents.to_owned());
        }
        let mut out = String::with_capacity(contents.len() + block.len());
        out.push_str(&contents[..start]);
        out.push_str(block);
        out.push_str(&contents[end..]);
        return Some(out);
    }
    let anchor = find_entry_anchor(contents)?;
    let mut out = String::with_capacity(contents.len() + block.len());
    out.push_str(&contents[..anchor]);
    out.push_str(block);
    out.push_str(&contents[anchor..]);
    Some(out)
}

fn remove_block(contents: &str) -> Option<String> {
    let (start, end) = find_marker_span(contents)?;
    let mut out = String::with_capacity(contents.len().saturating_sub(end - start));
    out.push_str(&contents[..start]);
    out.push_str(&contents[end..]);
    Some(out)
}

fn js_string_literal(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let json = serde_json::to_string(raw.as_ref()).expect("serializing a string never fails");
    json.replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
}

/// Renders the self-contained CJS hook from [`HOOK_TEMPLATE`] inserted right
/// before `void runDaemonProcess(process.argv.slice(2))`.
fn render_managed_block(data_dir: &Path) -> String {
    let state_path = js_string_literal(&data_dir.join("harness.json"));
    let ca_path = js_string_literal(&data_dir.join("ca").join("ca.crt"));
    let body = HOOK_TEMPLATE
        .replace(STATE_PATH_PLACEHOLDER, &state_path)
        .replace(CA_PATH_PLACEHOLDER, &ca_path)
        .replace(LATCH_HOOK_PLACEHOLDER, LATCH_HOOK_TEMPLATE);
    format!("{MARKER_START}\n{body}{MARKER_END}")
}

fn discover_daemon_targets() -> Vec<PathBuf> {
    let mut targets = Vec::new();
    if let Some(explicit) = std::env::var_os(ENV_DAEMON_PATH) {
        let path = PathBuf::from(explicit);
        if !path.as_os_str().is_empty() {
            push_unique(&mut targets, path);
        }
    }
    let home = dirs::home_dir();
    for app_dir in platform_app_dirs(home.as_deref()) {
        push_unique(&mut targets, app_dir.join(DAEMON_RELATIVE_PATH));
    }
    targets
}

fn push_unique(targets: &mut Vec<PathBuf>, candidate: PathBuf) {
    if !targets.contains(&candidate) {
        targets.push(candidate);
    }
}

#[cfg(target_os = "macos")]
fn platform_app_dirs(home: Option<&Path>) -> Vec<PathBuf> {
    let mut dirs = vec![
        PathBuf::from("/Applications/Cursor.app/Contents/Resources/app"),
        PathBuf::from("/Applications/Grok Build.app/Contents/Resources/app"),
    ];
    if let Some(home) = home {
        dirs.push(home.join("Applications/Cursor.app/Contents/Resources/app"));
        dirs.push(home.join("Applications/Grok Build.app/Contents/Resources/app"));
    }
    dirs
}

#[cfg(target_os = "windows")]
fn platform_app_dirs(home: Option<&Path>) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA") {
        let base = PathBuf::from(local_app_data).join("Programs");
        dirs.push(base.join("cursor/resources/app"));
        dirs.push(base.join("Grok Build/resources/app"));
    } else if let Some(home) = home {
        let base = home.join("AppData/Local/Programs");
        dirs.push(base.join("cursor/resources/app"));
        dirs.push(base.join("Grok Build/resources/app"));
    }
    if let Some(program_files) = std::env::var_os("ProgramFiles") {
        let base = PathBuf::from(program_files);
        dirs.push(base.join("cursor/resources/app"));
        dirs.push(base.join("Grok Build/resources/app"));
    }
    dirs
}

#[cfg(target_os = "linux")]
fn platform_app_dirs(home: Option<&Path>) -> Vec<PathBuf> {
    let mut dirs = vec![
        PathBuf::from("/usr/share/cursor/resources/app"),
        PathBuf::from("/opt/Cursor/resources/app"),
        PathBuf::from("/opt/cursor/resources/app"),
    ];
    if let Some(home) = home {
        dirs.push(home.join(".local/share/cursor/resources/app"));
    }
    dirs
}

#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
fn platform_app_dirs(_home: Option<&Path>) -> Vec<PathBuf> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_DAEMON: &str = r#"#!/usr/bin/env node
"use strict";
function applyEnvironmentFile(env) {
  for (const k of Object.keys(env)) { delete env[k]; }
  env.PATH = "/usr/bin";
  env.NO_PROXY = "*.corp.local, *.cursor.sh, *, .sh, api2.cursor.sh:443, https://api3.cursor.sh/v1";
  env.ALL_PROXY = "socks5://127.0.0.1:7890";
}
applyEnvironmentFile(process.env);
async function runDaemonProcess(argv, env = process.env) {
  const http = require("node:http");
  const https = require("node:https");
  const tls = require("node:tls");
  const payload = {
    argv,
    HTTPS_PROXY: env.HTTPS_PROXY ?? null,
    HTTP_PROXY: env.HTTP_PROXY ?? null,
    https_proxy: env.https_proxy ?? null,
    http_proxy: env.http_proxy ?? null,
    ALL_PROXY: env.ALL_PROXY ?? null,
    all_proxy: env.all_proxy ?? null,
    NO_PROXY: env.NO_PROXY ?? null,
    no_proxy: env.no_proxy ?? null,
    NODE_EXTRA_CA_CERTS: env.NODE_EXTRA_CA_CERTS ?? null,
    NODE_USE_ENV_PROXY: env.NODE_USE_ENV_PROXY ?? null,
    NODE_USE_SYSTEM_CA: env.NODE_USE_SYSTEM_CA ?? null,
    GROK_HTTP_COMPATIBILITY: env.GROK_HTTP_COMPATIBILITY ?? null,
    AGENT_HOST_DAEMON_LAUNCHER_ADDED_ENV: env.AGENT_HOST_DAEMON_LAUNCHER_ADDED_ENV ?? null,
    httpAgentProxyEnv: http.globalAgent.options?.proxyEnv ?? null,
    httpsAgentProxyEnv: https.globalAgent.options?.proxyEnv ?? null,
    hasDefaultCaMethod: typeof tls.getCACertificates === "function" && typeof tls.setDefaultCACertificates === "function",
  };
  process.stdout.write(JSON.stringify(payload));
  return 0;
}
void runDaemonProcess(process.argv.slice(2)).then(exitCode=>{if(exitCode!==0){process.exit(exitCode)}});
"#;

    fn find_node_binary() -> PathBuf {
        let cursor_node =
            PathBuf::from("/Applications/Cursor.app/Contents/Resources/app/resources/helpers/node");
        if cursor_node.is_file() {
            return cursor_node;
        }
        let found = Command::new("node")
            .arg("-v")
            .output()
            .is_ok_and(|out| out.status.success());
        assert!(
            found,
            "Node.js must be installed (or Cursor bundled node present) to verify daemon_proxy_hook.js"
        );
        PathBuf::from("node")
    }

    fn run_daemon_json(node: &Path, daemon: &Path, args: &[&str]) -> serde_json::Value {
        let output = Command::new(node).arg(daemon).args(args).output().unwrap();
        assert!(
            output.status.success(),
            "daemon run failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).unwrap()
    }

    #[test]
    fn patches_idempotently_saves_verified_backup_and_restores_bit_for_bit() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let daemon = dir.path().join("daemon.cjs");
        fs::write(&daemon, SAMPLE_DAEMON).unwrap();

        let patcher = CursorDaemonPatcher::at(data_dir.clone(), vec![daemon.clone()]);
        assert_eq!(patcher.status().state, AgentsWindowState::Disabled);

        patcher.set_enabled(TakeoverIntent::Enabled).unwrap();
        assert_eq!(patcher.status().state, AgentsWindowState::Enabled);
        assert!(backup_file_path(&data_dir, &daemon).is_file());
        assert!(metadata_file_path(&data_dir, &daemon).is_file());

        let rewritten = fs::read_to_string(&daemon).unwrap();
        let marker_pos = rewritten.find(MARKER_START).unwrap();
        let fn_pos = rewritten.find("async function runDaemonProcess(").unwrap();
        let call_pos = rewritten
            .rfind("void runDaemonProcess(process.argv.slice(2))")
            .unwrap();
        assert!(marker_pos > fn_pos && marker_pos < call_pos);

        // Second call hits fast fingerprint path and performs no write.
        let mtime = fs::metadata(&daemon).unwrap().modified().unwrap();
        patcher.set_enabled(TakeoverIntent::Enabled).unwrap();
        assert_eq!(fs::metadata(&daemon).unwrap().modified().unwrap(), mtime);

        // Switching data_dir marks state outdated and refreshes in place.
        let moved_dir = dir.path().join("other-data");
        let moved = CursorDaemonPatcher::at(moved_dir.clone(), vec![daemon.clone()]);
        assert_eq!(moved.status().state, AgentsWindowState::Outdated);
        moved.set_enabled(TakeoverIntent::Enabled).unwrap();
        let refreshed = fs::read_to_string(&daemon).unwrap();
        assert_eq!(refreshed.matches(MARKER_START).count(), 1);
        assert_eq!(refreshed.matches(MARKER_END).count(), 1);
        assert!(refreshed.contains("other-data"));
        // Backup stored under moved_dir must hold the clean unpatched original, not patched text.
        assert_eq!(
            fs::read_to_string(backup_file_path(&moved_dir, &daemon)).unwrap(),
            SAMPLE_DAEMON
        );

        // Stripping restores exact original bytes and cleans up backup files.
        moved.set_enabled(TakeoverIntent::Disabled).unwrap();
        assert_eq!(fs::read_to_string(&daemon).unwrap(), SAMPLE_DAEMON);
        assert!(!backup_file_path(&moved_dir, &daemon).exists());
        assert!(!metadata_file_path(&moved_dir, &daemon).exists());
        assert_eq!(moved.status().state, AgentsWindowState::Disabled);
        moved.set_enabled(TakeoverIntent::Disabled).unwrap();
    }

    #[test]
    fn strip_finds_marker_even_when_large_content_was_appended_past_fast_tail() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let daemon = dir.path().join("daemon.cjs");
        fs::write(&daemon, SAMPLE_DAEMON).unwrap();

        let patcher = CursorDaemonPatcher::at(data_dir, vec![daemon.clone()]);
        patcher.set_enabled(TakeoverIntent::Enabled).unwrap();

        // Append > 32 KiB after our block so the marker falls outside FAST_TAIL_BYTES.
        let appended = format!(
            "{}// {}\n",
            fs::read_to_string(&daemon).unwrap(),
            "z".repeat(32 * 1024)
        );
        fs::write(&daemon, &appended).unwrap();

        patcher.set_enabled(TakeoverIntent::Disabled).unwrap();
        let restored = fs::read_to_string(&daemon).unwrap();
        assert!(!restored.contains(MARKER_START));
        assert!(restored.ends_with(&format!("// {}\n", "z".repeat(32 * 1024))));
    }

    #[test]
    fn refresh_then_strip_preserves_external_edits_outside_the_block() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let daemon = dir.path().join("daemon.cjs");
        fs::write(&daemon, SAMPLE_DAEMON).unwrap();
        let older = format!("{MARKER_START}\n// older version\n{MARKER_END}");
        apply_target(&data, &daemon, &older).unwrap();
        let previous = fs::read_to_string(&daemon).unwrap();
        let edited = format!("{previous}// external change\n");
        fs::write(&daemon, &edited).unwrap();

        let patcher = CursorDaemonPatcher::at(data.clone(), vec![daemon.clone()]);
        patcher.set_enabled(TakeoverIntent::Enabled).unwrap();
        let expected = format!("{SAMPLE_DAEMON}// external change\n");
        assert_eq!(
            fs::read_to_string(backup_file_path(&data, &daemon)).unwrap(),
            expected
        );
        patcher.set_enabled(TakeoverIntent::Disabled).unwrap();
        assert_eq!(fs::read_to_string(&daemon).unwrap(), expected);
    }

    #[test]
    fn strip_never_overwrites_a_newer_clean_cursor_update_with_an_old_backup() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let daemon = dir.path().join("daemon.cjs");
        fs::write(&daemon, SAMPLE_DAEMON).unwrap();

        let patcher = CursorDaemonPatcher::at(data_dir.clone(), vec![daemon.clone()]);
        patcher.set_enabled(TakeoverIntent::Enabled).unwrap();
        assert!(backup_file_path(&data_dir, &daemon).is_file());

        // Simulate Cursor auto-updating to a newer clean version.
        let newer = format!("// Cursor 3.99.0\n{SAMPLE_DAEMON}");
        fs::write(&daemon, &newer).unwrap();

        patcher.set_enabled(TakeoverIntent::Disabled).unwrap();
        assert_eq!(fs::read_to_string(&daemon).unwrap(), newer);
        assert!(!backup_file_path(&data_dir, &daemon).exists());
    }

    #[test]
    fn reports_not_found_for_missing_and_error_for_unrecognized_entrypoint() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing.cjs");
        let missing_patcher = CursorDaemonPatcher::at(dir.path().join("data"), vec![missing]);
        assert_eq!(missing_patcher.status().state, AgentsWindowState::NotFound);
        assert!(
            missing_patcher
                .set_enabled(TakeoverIntent::Enabled)
                .is_err()
        );
        missing_patcher
            .set_enabled(TakeoverIntent::Disabled)
            .unwrap();

        let unknown = dir.path().join("unknown.cjs");
        fs::write(&unknown, "console.log('not daemon');\n").unwrap();
        let unknown_patcher =
            CursorDaemonPatcher::at(dir.path().join("data"), vec![unknown.clone()]);
        assert_eq!(unknown_patcher.status().state, AgentsWindowState::Disabled);
        assert!(
            unknown_patcher
                .set_enabled(TakeoverIntent::Enabled)
                .is_err()
        );
        assert_eq!(
            fs::read_to_string(&unknown).unwrap(),
            "console.log('not daemon');\n"
        );
    }

    #[cfg(unix)]
    #[test]
    fn permission_denied_stages_verified_posix_apply_and_restore_scripts() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data dir");
        let app_dir = dir.path().join("cursor app");
        fs::create_dir_all(&app_dir).unwrap();
        let daemon = app_dir.join("daemon.cjs");
        fs::write(&daemon, SAMPLE_DAEMON).unwrap();

        let patcher = CursorDaemonPatcher::at(data_dir.clone(), vec![daemon.clone()]);

        // Block direct writes to simulate macOS App Management EPERM / root-owned dirs.
        fs::set_permissions(&app_dir, fs::Permissions::from_mode(0o555)).unwrap();

        patcher.set_enabled(TakeoverIntent::Enabled).unwrap();
        let pending_apply = patcher.status();
        assert_eq!(pending_apply.state, AgentsWindowState::Disabled);
        assert_eq!(
            pending_apply.pending_action,
            Some(AgentsWindowAction::Apply)
        );
        let apply_cmd = pending_apply.manual_command.as_deref().unwrap();
        assert!(apply_cmd.contains(APPLY_POSIX_SCRIPT), "{apply_cmd}");

        // On macOS, a user-owned non-writable directory signals App Management TCC
        // rather than root ownership; the script must fail fast without calling sudo.
        #[cfg(target_os = "macos")]
        {
            assert!(!pending_apply.can_run_in_terminal);
            let blocked = Command::new("sh")
                .arg(patch_dir(&data_dir).join(APPLY_POSIX_SCRIPT))
                .output()
                .unwrap();
            assert!(!blocked.status.success());
            let stderr = String::from_utf8_lossy(&blocked.stderr);
            assert!(stderr.contains("App Management"), "{stderr}");
        }

        // Restore write permission and verify the staged script rejects concurrent edits.
        fs::set_permissions(&app_dir, fs::Permissions::from_mode(0o755)).unwrap();
        let modified = format!("// concurrent update\n{SAMPLE_DAEMON}");
        fs::write(&daemon, &modified).unwrap();
        let rejected = Command::new("sh")
            .arg(patch_dir(&data_dir).join(APPLY_POSIX_SCRIPT))
            .output()
            .unwrap();
        assert!(
            !rejected.status.success(),
            "staged script must abort when target changed"
        );
        assert_eq!(fs::read_to_string(&daemon).unwrap(), modified);

        // Put back the expected original and run the staged apply script.
        fs::write(&daemon, SAMPLE_DAEMON).unwrap();
        let applied = Command::new("sh")
            .arg(patch_dir(&data_dir).join(APPLY_POSIX_SCRIPT))
            .output()
            .unwrap();
        assert!(
            applied.status.success(),
            "staged apply script failed: {}",
            String::from_utf8_lossy(&applied.stderr)
        );

        // Status detects Applied, refreshes metadata cache, and clears pending artifacts.
        let after_apply = patcher.status();
        assert_eq!(after_apply.state, AgentsWindowState::Enabled);
        assert_eq!(after_apply.pending_action, None);
        assert_eq!(after_apply.manual_command, None);
        assert!(!pending_state_path(&data_dir).exists());
        assert!(metadata_file_path(&data_dir, &daemon).is_file());

        // Block direct writes again and trigger staged restore.
        fs::set_permissions(&app_dir, fs::Permissions::from_mode(0o555)).unwrap();
        patcher.set_enabled(TakeoverIntent::Disabled).unwrap();
        let pending_restore = patcher.status();
        assert_eq!(pending_restore.state, AgentsWindowState::Enabled);
        assert_eq!(
            pending_restore.pending_action,
            Some(AgentsWindowAction::Restore)
        );
        let restore_cmd = pending_restore.manual_command.as_deref().unwrap();
        assert!(restore_cmd.contains(RESTORE_POSIX_SCRIPT), "{restore_cmd}");

        // Execute staged restore script and verify bit-for-bit restoration and cleanup.
        fs::set_permissions(&app_dir, fs::Permissions::from_mode(0o755)).unwrap();
        let restored = Command::new("sh")
            .arg(patch_dir(&data_dir).join(RESTORE_POSIX_SCRIPT))
            .output()
            .unwrap();
        assert!(
            restored.status.success(),
            "staged restore script failed: {}",
            String::from_utf8_lossy(&restored.stderr)
        );
        assert_eq!(fs::read_to_string(&daemon).unwrap(), SAMPLE_DAEMON);

        let after_restore = patcher.status();
        assert_eq!(after_restore.state, AgentsWindowState::Disabled);
        assert_eq!(after_restore.pending_action, None);
        assert!(!pending_state_path(&data_dir).exists());
        assert!(!backup_file_path(&data_dir, &daemon).exists());
        assert!(!metadata_file_path(&data_dir, &daemon).exists());
    }

    #[test]
    fn patched_daemon_runtime_injects_proxy_when_enabled_and_is_noop_when_disabled() {
        let node = find_node_binary();
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data dir");
        let ca_path = data_dir.join("ca").join("ca.crt");
        fs::create_dir_all(ca_path.parent().unwrap()).unwrap();
        fs::write(
            &ca_path,
            "-----BEGIN CERTIFICATE-----\nTEST\n-----END CERTIFICATE-----\n",
        )
        .unwrap();
        let state_path = data_dir.join("harness.json");
        let daemon = dir.path().join("daemon.cjs");
        fs::write(&daemon, SAMPLE_DAEMON).unwrap();

        let patcher = CursorDaemonPatcher::at(data_dir, vec![daemon.clone()]);
        patcher.set_enabled(TakeoverIntent::Enabled).unwrap();

        let check = Command::new(&node)
            .args(["--check"])
            .arg(&daemon)
            .output()
            .unwrap();
        assert!(
            check.status.success(),
            "node --check failed: {}",
            String::from_utf8_lossy(&check.stderr)
        );

        let daemon_args = [
            "--listen",
            "unix:///tmp/test.sock",
            "--http-compatibility",
            "http2",
        ];

        // 1) Enabled: injects proxy env after applyEnvironmentFile, sanitizes NO_PROXY,
        //    marks vars as launcher-added so agent shells strip them, and forces http1.1.
        fs::write(&state_path, r#"{"enabled": true, "proxyPort": 45678}"#).unwrap();
        let result = run_daemon_json(&node, &daemon, &daemon_args);
        assert_eq!(result["HTTPS_PROXY"], "http://127.0.0.1:45678");
        assert_eq!(result["HTTP_PROXY"], "http://127.0.0.1:45678");
        assert_eq!(result["https_proxy"], "http://127.0.0.1:45678");
        assert_eq!(result["http_proxy"], "http://127.0.0.1:45678");
        assert_eq!(result["ALL_PROXY"], serde_json::Value::Null);
        assert_eq!(result["all_proxy"], serde_json::Value::Null);
        assert_eq!(result["NO_PROXY"], "*.corp.local,localhost,127.0.0.1,::1");
        assert_eq!(result["no_proxy"], "*.corp.local,localhost,127.0.0.1,::1");
        assert_eq!(
            result["NODE_EXTRA_CA_CERTS"],
            ca_path.to_string_lossy().as_ref()
        );
        assert_eq!(result["NODE_USE_ENV_PROXY"], "1");
        assert_eq!(result["NODE_USE_SYSTEM_CA"], "1");
        assert_eq!(result["GROK_HTTP_COMPATIBILITY"], "http1.1");
        let launcher_added = result["AGENT_HOST_DAEMON_LAUNCHER_ADDED_ENV"]
            .as_str()
            .unwrap();
        for var in [
            "HTTPS_PROXY",
            "HTTP_PROXY",
            "NO_PROXY",
            "NODE_EXTRA_CA_CERTS",
        ] {
            assert!(
                launcher_added.split(',').any(|item| item == var),
                "missing {var} in AGENT_HOST_DAEMON_LAUNCHER_ADDED_ENV: {launcher_added}"
            );
        }
        assert_eq!(
            result["argv"],
            serde_json::json!([
                "--listen",
                "unix:///tmp/test.sock",
                "--http-compatibility",
                "http1.1"
            ])
        );
        if result["httpsAgentProxyEnv"].is_object() {
            assert_eq!(
                result["httpsAgentProxyEnv"]["https_proxy"],
                "http://127.0.0.1:45678"
            );
            assert_eq!(
                result["httpsAgentProxyEnv"]["no_proxy"],
                "*.corp.local,localhost,127.0.0.1,::1"
            );
        }

        // 2) Disabled: immediate no-op; daemon connects directly with original argv/env.
        fs::write(&state_path, r#"{"enabled": false, "proxyPort": 45678}"#).unwrap();
        let disabled = run_daemon_json(&node, &daemon, &daemon_args);
        assert_eq!(disabled["HTTPS_PROXY"], serde_json::Value::Null);
        assert_eq!(disabled["NODE_EXTRA_CA_CERTS"], serde_json::Value::Null);
        assert_eq!(disabled["ALL_PROXY"], "socks5://127.0.0.1:7890");
        assert_eq!(disabled["argv"], serde_json::json!(daemon_args));

        // 3) Help flag: never appends --http-compatibility to `--help`.
        fs::write(&state_path, r#"{"enabled": true, "proxyPort": 45678}"#).unwrap();
        let help = run_daemon_json(&node, &daemon, &["--help"]);
        assert_eq!(help["argv"], serde_json::json!(["--help"]));
    }

    const SAMPLE_LATCH_DAEMON: &str = r#"#!/usr/bin/env node
var RUN_INFERENCE_NOT_ENROLLED_MESSAGE, LocalLoopEnrollmentLatch, init_local_loop_enrollment_denial = () => {
  RUN_INFERENCE_NOT_ENROLLED_MESSAGE = "InferenceService.RunInference is not enabled for this account";
  LocalLoopEnrollmentLatch = class {
    constructor() { this.latched = false; this.denials = 0; this.gateReadOff = false; }
    get holding() { return this.latched; }
    recordDenial() { if (!this.latched) { this.latched = true; this.denials += 1; this.gateReadOff = false; } }
    observeGate(gateOn) {
      return this.latched
        ? (gateOn ? (this.gateReadOff && this.denials === 1 && (this.latched = false)) : (this.gateReadOff = true), this.latched)
        : false;
    }
  };
};
function createSharedLoopTurnRouter(options) {
  return async (runOptions) => {
    const enrolled = Boolean(runOptions.runOptions.localLoopGateEnabled);
    const latched = options.enrollmentLatch?.observeGate(enrolled) === true;
    if (!enrolled) return { runtime: "connect", reason: "gate-off" };
    if (latched) return { runtime: "connect", reason: "enrollment-denied" };
    return { runtime: "managed-local", reason: "eligible" };
  };
}
var RoutingHostAgentAdapter, init_routing_host_agent_adapter = () => {
  RoutingHostAgentAdapter = class {
    constructor(connect, route, managedLocal, latch) {
      this.connect = connect;
      this.route = route;
      this.managedLocal = managedLocal;
      this.enrollmentLatch = latch;
    }
    async run(options) {
      const decision = await this.route(options);
      if (decision.runtime === "connect") {
        return { runtime: "connect", reason: decision.reason, retried: false, modelId: options.runOptions.requestedModel.modelId };
      }
      return this.runOnLocalLoop(options, this.managedLocal, this.enrollmentLatch);
    }
    async runOnLocalLoop(options, managedLocal, latch) {
      try {
        return await managedLocal.run(options);
      } catch (err) {
        if (!err || err.code !== "permission_denied" || err.rawMessage !== RUN_INFERENCE_NOT_ENROLLED_MESSAGE) {
          throw err;
        }
        latch.recordDenial();
        return { runtime: "connect", reason: "enrollment-denied", retried: true, modelId: options.runOptions.requestedModel.modelId };
      }
    }
  };
};
async function runDaemonProcess() {
  const seen = [];
  init_local_loop_enrollment_denial();
  init_routing_host_agent_adapter();
  const rootLatch = new LocalLoopEnrollmentLatch();
  const route = createSharedLoopTurnRouter({ enrollmentLatch: rootLatch });
  const managedLocal = {
    async run(options) {
      const modelId = options.runOptions.requestedModel.modelId;
      if (modelId === "claude-4.5-sonnet") {
        const err = new Error(RUN_INFERENCE_NOT_ENROLLED_MESSAGE);
        err.code = "permission_denied";
        err.rawMessage = RUN_INFERENCE_NOT_ENROLLED_MESSAGE;
        throw err;
      }
      return { runtime: "managed-local", reason: "eligible", retried: false, modelId };
    }
  };
  const adapter = new RoutingHostAgentAdapter({}, route, managedLocal, rootLatch);
  const turn = (modelId) => ({ runOptions: { localLoopGateEnabled: true, requestedModel: { modelId } } });

  const officialFirst = await adapter.run(turn("claude-4.5-sonnet"));
  const officialSecond = await adapter.run(turn("claude-4.5-sonnet"));
  const byokAfter = await adapter.run(turn("custom:p/gpt-6.3-astra"));
  const enrolledOfficialAfter = await adapter.run(turn("grok-4.7"));
  const [concOfficial, concByok] = await Promise.all([
    adapter.run(turn("claude-4.5-sonnet")),
    adapter.run(turn("custom:p/claude-opus-5-5")),
  ]);

  const http = require("node:http");
  const server = http.createServer((req, res) => {
    seen.push({ path: req.url, latch: req.headers["x-cursor-byok-per-model-latch"] ?? null });
    res.writeHead(200);
    res.end("ok");
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const port = server.address().port;
  const probe = (url, headers = {}) => new Promise((resolve, reject) => {
    const req = http.request(url, {
      method: "POST",
      headers,
      createConnection: () => require("node:net").connect(port, "127.0.0.1"),
    }, (res) => {
      res.resume();
      res.on("end", resolve);
    });
    req.on("error", reject);
    req.end();
  });
  await probe("http://api2.cursor.sh/aiserver.v1.InferenceService/RunInferenceSSE");
  await probe("http://api2.cursor.sh/aiserver.v1.BidiService/BidiAppend");
  await probe("http://api2.cursor.sh/aiserver.v1.AiService/AvailableModels");
  await probe("http://example.com/aiserver.v1.BidiService/BidiAppend");
  server.close();

  process.stdout.write(JSON.stringify({
    officialFirst,
    officialSecond,
    byokAfter,
    enrolledOfficialAfter,
    concOfficial,
    concByok,
    seen,
  }));
  return 0;
}
void runDaemonProcess(process.argv.slice(2)).then(exitCode=>{if(exitCode!==0){process.exit(exitCode)}});
"#;

    #[test]
    fn patched_daemon_isolates_enrollment_latch_per_model_and_scopes_capability_header() {
        let node = find_node_binary();
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let ca_path = data_dir.join("ca").join("ca.crt");
        fs::create_dir_all(ca_path.parent().unwrap()).unwrap();
        fs::write(
            &ca_path,
            "-----BEGIN CERTIFICATE-----\nTEST\n-----END CERTIFICATE-----\n",
        )
        .unwrap();
        let state_path = data_dir.join("harness.json");
        let daemon = dir.path().join("daemon.cjs");
        fs::write(&daemon, SAMPLE_LATCH_DAEMON).unwrap();

        let patcher = CursorDaemonPatcher::at(data_dir, vec![daemon.clone()]);
        patcher.set_enabled(TakeoverIntent::Enabled).unwrap();

        // Enabled: official model falls back cleanly to connect without latching BYOK or other official models.
        fs::write(&state_path, r#"{"enabled": true, "proxyPort": 45678}"#).unwrap();
        let enabled = run_daemon_json(&node, &daemon, &[]);
        assert_eq!(enabled["officialFirst"]["runtime"], "connect");
        assert_eq!(enabled["officialFirst"]["retried"], true);
        assert_eq!(enabled["officialSecond"]["runtime"], "connect");
        assert_eq!(enabled["officialSecond"]["retried"], false);
        assert_eq!(enabled["byokAfter"]["runtime"], "managed-local");
        assert_eq!(enabled["enrolledOfficialAfter"]["runtime"], "managed-local");
        assert_eq!(enabled["concOfficial"]["runtime"], "connect");
        assert_eq!(enabled["concByok"]["runtime"], "managed-local");

        let seen = enabled["seen"].as_array().unwrap();
        assert_eq!(seen.len(), 4);
        assert_eq!(
            seen[0]["path"],
            "/aiserver.v1.InferenceService/RunInferenceSSE"
        );
        assert_eq!(seen[0]["latch"], "1");
        assert_eq!(seen[1]["path"], "/aiserver.v1.BidiService/BidiAppend");
        assert_eq!(seen[1]["latch"], "1");
        assert_eq!(seen[2]["path"], "/aiserver.v1.AiService/AvailableModels");
        assert_eq!(seen[2]["latch"], serde_json::Value::Null);
        assert_eq!(seen[3]["path"], "/aiserver.v1.BidiService/BidiAppend");
        assert_eq!(seen[3]["latch"], serde_json::Value::Null);

        // Disabled: no per-model isolation and no internal capability header.
        fs::write(&state_path, r#"{"enabled": false, "proxyPort": 45678}"#).unwrap();
        let disabled = run_daemon_json(&node, &daemon, &[]);
        assert_eq!(disabled["officialFirst"]["runtime"], "connect");
        assert_eq!(disabled["byokAfter"]["runtime"], "connect");
        for entry in disabled["seen"].as_array().unwrap() {
            assert_eq!(entry["latch"], serde_json::Value::Null);
        }

        // Fail-closed: if a future Cursor daemon omits the router/adapter symbols,
        // the hook must never advertise `x-cursor-byok-per-model-latch`.
        let unknown_daemon = dir.path().join("daemon-unknown.cjs");
        fs::write(
            &unknown_daemon,
            r#"#!/usr/bin/env node
async function runDaemonProcess() {
  const http = require("node:http");
  let latch = null;
  const server = http.createServer((req, res) => {
    latch = req.headers["x-cursor-byok-per-model-latch"] ?? null;
    res.writeHead(200);
    res.end("ok");
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const port = server.address().port;
  await new Promise((resolve, reject) => {
    const req = http.request("http://api2.cursor.sh/aiserver.v1.InferenceService/RunInferenceSSE", {
      method: "POST",
      createConnection: () => require("node:net").connect(port, "127.0.0.1"),
    }, (res) => { res.resume(); res.on("end", resolve); });
    req.on("error", reject);
    req.end();
  });
  server.close();
  process.stdout.write(JSON.stringify({ latch }));
  return 0;
}
void runDaemonProcess(process.argv.slice(2)).then(exitCode=>{if(exitCode!==0){process.exit(exitCode)}});
"#,
        )
        .unwrap();
        let unknown_patcher =
            CursorDaemonPatcher::at(dir.path().join("data"), vec![unknown_daemon.clone()]);
        unknown_patcher
            .set_enabled(TakeoverIntent::Enabled)
            .unwrap();
        fs::write(&state_path, r#"{"enabled": true, "proxyPort": 45678}"#).unwrap();
        let unknown = run_daemon_json(&node, &unknown_daemon, &[]);
        assert_eq!(unknown["latch"], serde_json::Value::Null);
    }
}
