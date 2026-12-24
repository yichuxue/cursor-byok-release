//! The local certificate authority that signs certificates for `*.cursor.sh`.
//!
//! It lives in the app's data directory and stays valid for years; Cursor
//! accepts it only once the user has trusted it in the system store. Trust
//! installation is triggered only by an explicit user click (presenting the
//! platform's standard authorization or trust prompt — never silently on
//! startup or switch toggles), with a transparent manual terminal command
//! always available as fallback.

#[cfg(any(test, target_os = "macos", target_os = "linux"))]
use std::ffi::OsString;
use std::{
    fs,
    path::{Path, PathBuf},
};

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

#[cfg(any(target_os = "macos", target_os = "linux"))]
use std::process::Command;

#[cfg(test)]
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use rcgen::{
    BasicConstraints, CertificateParams, DistinguishedName, DnType, IsCa, Issuer, KeyPair,
    KeyUsagePurpose, PKCS_RSA_SHA256, RsaKeySize,
};
use serde::Serialize;
use time::{Duration, OffsetDateTime};
use x509_parser::prelude::FromDer;

use super::{CaState, Error, Result};

/// Outcome of an explicit user-triggered CA trust installation attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CaTrustInstallOutcome {
    /// The CA certificate is confirmed trusted in the system store.
    Trusted,
    /// The user canceled the OS authorization or trust confirmation dialog.
    Cancelled,
    /// No platform elevation helper is available (e.g. `pkexec` is missing on
    /// Linux, or the OS is unsupported); fall back to the manual command.
    Unavailable,
    /// Installation failed or completed without making the CA trusted.
    Failed,
}

/// A program and argument vector constructed without shell string interpolation.
#[cfg(any(test, target_os = "macos", target_os = "linux"))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CommandSpec {
    pub(crate) program: String,
    pub(crate) args: Vec<OsString>,
}

/// A loaded issuer, ready to sign leaf certificates.
pub struct LoadedCa {
    issuer: Issuer<'static, KeyPair>,
}

impl LoadedCa {
    /// Takes the issuer the proxy signs leaf certificates with.
    ///
    /// This hands over the CA private key, so the caller must be the thing that
    /// terminates TLS.
    pub fn into_issuer(self) -> Issuer<'static, KeyPair> {
        self.issuer
    }
}

impl std::fmt::Debug for LoadedCa {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The issuer holds a private key; never render it.
        formatter.debug_struct("LoadedCa").finish_non_exhaustive()
    }
}

/// How long a generated CA stays valid. Ten years outlasts any Cursor install,
/// and regenerating would mean asking the user to trust a new CA again.
const CA_LIFETIME: Duration = Duration::days(3652);
/// Backdated `not_before`, so a clock a few minutes slow still accepts the CA.
const CLOCK_SKEW: Duration = Duration::minutes(5);

#[cfg(test)]
#[derive(Clone, Debug)]
enum TrustProbe {
    System,
    AlwaysTrusted,
    Flag(Arc<AtomicBool>),
}

/// Owns the CA files: generating them once, loading them, and telling whether
/// the system trusts them.
#[derive(Debug)]
pub struct CaManager {
    dir: PathBuf,
    #[cfg(test)]
    trust_probe: TrustProbe,
}

impl CaManager {
    /// A manager over an explicit `ca` directory, for tests and for the real data dir.
    pub fn at(dir: PathBuf) -> Self {
        Self {
            dir,
            #[cfg(test)]
            trust_probe: TrustProbe::System,
        }
    }

    /// Test-only constructor that skips the OS trust store lookup once a valid
    /// CA certificate and key exist on disk, allowing full harness lifecycle
    /// tests without touching the host keychain.
    #[cfg(test)]
    pub(super) fn at_trusted_for_test(dir: PathBuf) -> Self {
        Self {
            dir,
            trust_probe: TrustProbe::AlwaysTrusted,
        }
    }

    /// Test-only constructor whose trust status is driven by an in-memory flag,
    /// letting trust installation tests verify state transitions without ever
    /// touching the host keychain.
    #[cfg(test)]
    fn at_with_trust_flag(dir: PathBuf, trusted: Arc<AtomicBool>) -> Self {
        Self {
            dir,
            trust_probe: TrustProbe::Flag(trusted),
        }
    }

    /// The PEM certificate the system trust store holds.
    pub fn cert_path(&self) -> PathBuf {
        self.dir.join("ca.crt")
    }

    /// The PEM private key that signs leaf certificates.
    pub fn key_path(&self) -> PathBuf {
        self.dir.join("ca.key")
    }

    /// Missing, untrusted, ready or invalid. `Ready` is the only state in which
    /// takeover may start.
    pub fn state(&self) -> Result<CaState> {
        let cert = fs::read_to_string(self.cert_path());
        let key = fs::read_to_string(self.key_path());
        match (cert, key) {
            (Err(cert_error), Err(key_error))
                if cert_error.kind() == std::io::ErrorKind::NotFound
                    && key_error.kind() == std::io::ErrorKind::NotFound =>
            {
                Ok(CaState::Missing)
            }
            (Ok(cert), Ok(key)) => {
                let Ok(issuer) = parse_issuer(&cert, &key) else {
                    return Ok(CaState::Invalid);
                };
                #[cfg(test)]
                match &self.trust_probe {
                    TrustProbe::AlwaysTrusted => return Ok(CaState::Ready),
                    TrustProbe::Flag(flag) => {
                        return Ok(if flag.load(Ordering::SeqCst) {
                            CaState::Ready
                        } else {
                            CaState::Untrusted
                        });
                    }
                    TrustProbe::System => {}
                }
                Ok(if is_installed(&cert, &issuer)? {
                    CaState::Ready
                } else {
                    CaState::Untrusted
                })
            }
            _ => Ok(CaState::Invalid),
        }
    }

    /// Parses the stored pair into an issuer the proxy can sign leaves with.
    pub fn load(&self) -> Result<LoadedCa> {
        let cert = fs::read_to_string(self.cert_path())?;
        let key = fs::read_to_string(self.key_path())?;
        Ok(LoadedCa {
            issuer: parse_issuer(&cert, &key)?,
        })
    }

    /// The transparent manual terminal command a user can run to trust this
    /// CA, offered as a fallback alongside the explicit one-click trust flow.
    pub fn install_command(&self) -> Option<String> {
        let anchor = linux_anchor_file();
        install_command_for_os(
            std::env::consts::OS,
            &self.cert_path(),
            &anchor,
            linux_refresh_command(),
        )
    }

    /// Ensures a valid local CA exists on disk and triggers the OS trust prompt
    /// for `<data_dir>/ca/ca.crt`, then re-probes [`Self::state`] to verify
    /// whether the certificate is now trusted.
    ///
    /// Must only be invoked from an explicit user action — never silently on
    /// startup, background polling, or takeover switch toggles.
    pub fn install_trust(&self) -> Result<CaTrustInstallOutcome> {
        self.install_trust_with(run_platform_trust_install)
    }

    fn canonical_cert_path(&self) -> Result<PathBuf> {
        let canonical_dir = fs::canonicalize(&self.dir)?;
        let canonical_cert = fs::canonicalize(self.cert_path())?;
        if !canonical_cert.starts_with(&canonical_dir) {
            return Err(Error::Config(
                "local CA certificate path escapes the managed CA directory".into(),
            ));
        }
        Ok(canonical_cert)
    }

    fn install_trust_with(
        &self,
        runner: impl FnOnce(&Path) -> Result<CaTrustInstallOutcome>,
    ) -> Result<CaTrustInstallOutcome> {
        self.initialize()?;
        if self.state()? == CaState::Ready {
            return Ok(CaTrustInstallOutcome::Trusted);
        }
        let cert_path = self.canonical_cert_path()?;
        let exec_outcome = runner(&cert_path)?;
        if exec_outcome != CaTrustInstallOutcome::Trusted {
            return Ok(exec_outcome);
        }
        if self.state()? == CaState::Ready {
            Ok(CaTrustInstallOutcome::Trusted)
        } else {
            // The command reported success, yet the trust store probe still
            // rejects the CA — surface `Failed` instead of claiming success.
            Ok(CaTrustInstallOutcome::Failed)
        }
    }

    /// Generates the CA when missing or invalid. A ready or untrusted valid CA
    /// is left alone, so this is safe to call on every start and recovers
    /// corrupted CA files in one click.
    pub fn initialize(&self) -> Result<()> {
        match self.state()? {
            CaState::Ready => return Ok(()),
            CaState::Missing | CaState::Invalid => self.generate()?,
            CaState::Untrusted => {}
        }
        Ok(())
    }

    fn generate(&self) -> Result<()> {
        fs::create_dir_all(&self.dir)?;
        #[cfg(unix)]
        fs::set_permissions(&self.dir, fs::Permissions::from_mode(0o700))?;

        let key = KeyPair::generate_rsa_for(&PKCS_RSA_SHA256, RsaKeySize::_3072)
            .map_err(|error| Error::Config(format!("generate CA key: {error}")))?;
        let mut params = CertificateParams::new(Vec::<String>::new())
            .map_err(|error| Error::Config(format!("create CA parameters: {error}")))?;
        let mut name = DistinguishedName::new();
        name.push(DnType::CommonName, "Cursor BYOK Local CA");
        name.push(DnType::OrganizationName, "Cursor BYOK");
        params.distinguished_name = name;
        params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
        params.key_usages = vec![
            KeyUsagePurpose::DigitalSignature,
            KeyUsagePurpose::KeyCertSign,
            KeyUsagePurpose::CrlSign,
        ];
        params.not_before = OffsetDateTime::now_utc() - CLOCK_SKEW;
        params.not_after = OffsetDateTime::now_utc() + CA_LIFETIME;
        let cert = params
            .self_signed(&key)
            .map_err(|error| Error::Config(format!("generate CA certificate: {error}")))?;
        crate::storage::write_with_mode(&self.key_path(), key.serialize_pem().as_bytes(), 0o600)?;
        crate::storage::write_with_mode(&self.cert_path(), cert.pem().as_bytes(), 0o644)?;
        tracing::info!(dir = %self.dir.display(), "generated the local CA");
        Ok(())
    }
}

fn parse_issuer(cert: &str, key: &str) -> Result<Issuer<'static, KeyPair>> {
    let key =
        KeyPair::from_pem(key).map_err(|error| Error::Config(format!("parse CA key: {error}")))?;
    let pem = pem::parse(cert).map_err(|error| Error::Config(format!("parse CA PEM: {error}")))?;
    let (_, parsed) = x509_parser::certificate::X509Certificate::from_der(pem.contents())
        .map_err(|error| Error::Config(format!("parse CA X.509 certificate: {error}")))?;
    if parsed.public_key().subject_public_key.data.as_ref() != key.public_key_raw() {
        return Err(Error::Config(
            "the CA certificate and private key do not match".into(),
        ));
    }
    if !parsed.validity().is_valid() {
        return Err(Error::Config(
            "the CA certificate is outside its validity period".into(),
        ));
    }
    if !parsed
        .basic_constraints()
        .map_err(|error| Error::Config(format!("read CA constraints: {error}")))?
        .is_some_and(|constraints| constraints.value.ca)
    {
        return Err(Error::Config("the certificate is not a CA".into()));
    }
    Issuer::from_ca_cert_pem(cert, key)
        .map_err(|error| Error::Config(format!("parse CA certificate: {error}")))
}

#[cfg(target_os = "macos")]
fn build_macos_ssl_trust(
    cert: &str,
    issuer: &Issuer<'static, KeyPair>,
) -> Result<(
    security_framework::trust::SecTrust,
    security_framework::certificate::SecCertificate,
)> {
    use rcgen::{ExtendedKeyUsagePurpose, PKCS_ECDSA_P256_SHA256};
    use security_framework::{
        certificate::SecCertificate, policy::SecPolicy, secure_transport::SslProtocolSide,
        trust::SecTrust,
    };

    let ca_pem =
        pem::parse(cert).map_err(|error| Error::Config(format!("parse CA PEM: {error}")))?;
    let ca_sec = SecCertificate::from_der(ca_pem.contents())
        .map_err(|error| Error::Config(format!("parse macOS CA certificate: {error}")))?;

    let mut params = CertificateParams::new(vec!["api2.cursor.sh".to_owned()])
        .map_err(|error| Error::Config(format!("create probe leaf parameters: {error}")))?;
    let mut dn = DistinguishedName::new();
    dn.push(DnType::CommonName, "api2.cursor.sh");
    params.distinguished_name = dn;
    params.not_before = OffsetDateTime::now_utc() - CLOCK_SKEW;
    params.not_after = OffsetDateTime::now_utc() + Duration::days(1);
    params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    params.use_authority_key_identifier_extension = true;

    let leaf_key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256)
        .map_err(|error| Error::Config(format!("generate probe leaf key: {error}")))?;
    let leaf = params
        .signed_by(&leaf_key, issuer)
        .map_err(|error| Error::Config(format!("sign probe leaf certificate: {error}")))?;
    let leaf_sec = SecCertificate::from_der(leaf.der())
        .map_err(|error| Error::Config(format!("parse macOS probe certificate: {error}")))?;

    let policy = SecPolicy::create_ssl(SslProtocolSide::SERVER, Some("api2.cursor.sh"));
    let mut trust = SecTrust::create_with_certificates(&[leaf_sec, ca_sec.clone()], &[policy])
        .map_err(|error| Error::Config(format!("create macOS SecTrust: {error}")))?;
    let _ = trust.set_network_fetch_allowed(false);
    Ok((trust, ca_sec))
}

/// Whether the system trusts this CA: `SecTrust` SSL verification against
/// `api2.cursor.sh` on macOS, `LocalMachine` + `CurrentUser` Root stores on
/// Windows, or the anchor file on Linux.
#[cfg(target_os = "macos")]
fn is_installed(cert: &str, issuer: &Issuer<'static, KeyPair>) -> Result<bool> {
    let (trust, _ca_sec) = build_macos_ssl_trust(cert, issuer)?;
    Ok(trust.evaluate_with_error().is_ok())
}

#[cfg(target_os = "windows")]
fn is_installed(cert: &str, _issuer: &Issuer<'static, KeyPair>) -> Result<bool> {
    super::windows::is_installed(cert)
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn is_installed(cert: &str, _issuer: &Issuer<'static, KeyPair>) -> Result<bool> {
    match fs::read_to_string(linux_anchor_file()) {
        Ok(installed) => Ok(installed.trim() == cert.trim()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

const LINUX_ANCHOR_NAME: &str = "cursor-byok-local-ca.crt";

#[cfg(any(test, target_os = "macos"))]
const MACOS_INSTALL_APPLESCRIPT: &str = "do shell script \"/usr/bin/security add-trusted-cert -d -r trustRoot -p ssl -k /Library/Keychains/System.keychain \" & quoted form of item 1 of argv with administrator privileges";

fn install_command_for_os(
    os: &str,
    cert_path: &Path,
    anchor_path: &Path,
    refresh_command: &str,
) -> Option<String> {
    match os {
        "macos" => {
            let escaped = cert_path.to_string_lossy().replace('\'', "'\\''");
            Some(format!(
                "sudo security add-trusted-cert -d -r trustRoot -p ssl -k /Library/Keychains/System.keychain '{escaped}'"
            ))
        }
        "windows" => {
            let escaped = cert_path.to_string_lossy().replace('"', "\"\"");
            Some(format!("certutil -user -addstore -f Root \"{escaped}\""))
        }
        "linux" => {
            let escaped_cert = cert_path.to_string_lossy().replace('\'', "'\\''");
            let escaped_anchor = anchor_path.to_string_lossy().replace('\'', "'\\''");
            Some(format!(
                "sudo cp -- '{escaped_cert}' '{escaped_anchor}' && sudo {refresh_command}"
            ))
        }
        _ => None,
    }
}

/// Builds the macOS `/usr/bin/osascript` command that prompts for administrator
/// credentials via macOS's standard dialog while passing `cert_path` strictly
/// through `argv` (never interpolated into the `AppleScript` source).
#[cfg(any(test, target_os = "macos"))]
pub(crate) fn macos_install_command(cert_path: &Path) -> CommandSpec {
    CommandSpec {
        program: "/usr/bin/osascript".to_owned(),
        args: vec![
            OsString::from("-e"),
            OsString::from("on run argv"),
            OsString::from("-e"),
            OsString::from(MACOS_INSTALL_APPLESCRIPT),
            OsString::from("-e"),
            OsString::from("end run"),
            OsString::from("--"),
            cert_path.as_os_str().to_os_string(),
        ],
    }
}

/// Builds the Linux `pkexec` command that copies `cert_path` (`$1`) to
/// `anchor_path` (`$2`) and refreshes the system CA bundle without
/// interpolating either path into the shell script. If refreshing fails, the
/// newly copied anchor file is removed so trust detection cannot misreport
/// `CaState::Ready`.
#[cfg(any(test, target_os = "linux"))]
pub(crate) fn linux_install_command(
    cert_path: &Path,
    anchor_path: &Path,
    refresh_command: &'static str,
) -> CommandSpec {
    let script = format!(
        "mkdir -p -- \"$(dirname -- \"$2\")\" && cp -- \"$1\" \"$2\" && {{ (chmod -- 644 \"$2\" && {refresh_command}) || {{ rm -f -- \"$2\"; exit 1; }}; }}"
    );
    CommandSpec {
        program: "pkexec".to_owned(),
        args: vec![
            OsString::from("sh"),
            OsString::from("-c"),
            OsString::from(script),
            OsString::from("sh"),
            cert_path.as_os_str().to_os_string(),
            anchor_path.as_os_str().to_os_string(),
        ],
    }
}

#[cfg(any(test, target_os = "macos"))]
fn classify_macos_install_output(exit_code: Option<i32>, stderr: &str) -> CaTrustInstallOutcome {
    if exit_code == Some(0) {
        return CaTrustInstallOutcome::Trusted;
    }
    let lower = stderr.to_ascii_lowercase();
    if lower.contains("user canceled")
        || lower.contains("user cancelled")
        || stderr.contains("(-128)")
        || stderr
            .split(|ch: char| !ch.is_ascii_alphanumeric() && ch != '-')
            .any(|token| token == "-128")
    {
        return CaTrustInstallOutcome::Cancelled;
    }
    CaTrustInstallOutcome::Failed
}

#[cfg(any(test, target_os = "linux"))]
fn classify_linux_install_output(exit_code: Option<i32>, stderr: &str) -> CaTrustInstallOutcome {
    if exit_code == Some(0) {
        return CaTrustInstallOutcome::Trusted;
    }
    let lower = stderr.to_ascii_lowercase();
    if exit_code == Some(126)
        || lower.contains("dismissed")
        || lower.contains("user canceled")
        || lower.contains("user cancelled")
        || lower.contains("canceled by user")
        || lower.contains("cancelled by user")
    {
        return CaTrustInstallOutcome::Cancelled;
    }
    CaTrustInstallOutcome::Failed
}

#[cfg(target_os = "macos")]
#[expect(
    clippy::unnecessary_wraps,
    reason = "Windows CryptoAPI installation returns Result; every platform shares one signature"
)]
fn run_platform_trust_install(cert_path: &Path) -> Result<CaTrustInstallOutcome> {
    let spec = macos_install_command(cert_path);
    let output = match Command::new(&spec.program).args(&spec.args).output() {
        Ok(output) => output,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            tracing::warn!("osascript is not available for one-click CA trust installation");
            return Ok(CaTrustInstallOutcome::Unavailable);
        }
        Err(error) => {
            tracing::warn!(%error, "could not launch osascript for CA trust installation");
            return Ok(CaTrustInstallOutcome::Failed);
        }
    };
    let stderr = String::from_utf8_lossy(&output.stderr);
    let outcome = classify_macos_install_output(output.status.code(), &stderr);
    if outcome != CaTrustInstallOutcome::Trusted {
        tracing::warn!(
            status = ?output.status.code(),
            ?outcome,
            stderr = stderr.trim(),
            "macOS CA trust installation did not complete"
        );
    }
    Ok(outcome)
}

#[cfg(target_os = "windows")]
fn run_platform_trust_install(cert_path: &Path) -> Result<CaTrustInstallOutcome> {
    let cert_pem = fs::read_to_string(cert_path)?;
    super::windows::install_trust(&cert_pem)
}

#[cfg(target_os = "linux")]
#[expect(
    clippy::unnecessary_wraps,
    reason = "Windows CryptoAPI installation returns Result; every platform shares one signature"
)]
fn run_platform_trust_install(cert_path: &Path) -> Result<CaTrustInstallOutcome> {
    let anchor = linux_anchor_file();
    let spec = linux_install_command(cert_path, &anchor, linux_refresh_command());
    let output = match Command::new(&spec.program).args(&spec.args).output() {
        Ok(output) => output,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            tracing::warn!("pkexec is not available for one-click CA trust installation");
            return Ok(CaTrustInstallOutcome::Unavailable);
        }
        Err(error) => {
            tracing::warn!(%error, "could not launch pkexec for CA trust installation");
            return Ok(CaTrustInstallOutcome::Failed);
        }
    };
    let stderr = String::from_utf8_lossy(&output.stderr);
    let outcome = classify_linux_install_output(output.status.code(), &stderr);
    if outcome != CaTrustInstallOutcome::Trusted {
        tracing::warn!(
            status = ?output.status.code(),
            ?outcome,
            stderr = stderr.trim(),
            "Linux CA trust installation did not complete"
        );
    }
    Ok(outcome)
}

#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
#[expect(
    clippy::unnecessary_wraps,
    reason = "Windows CryptoAPI installation returns Result; every platform shares one signature"
)]
fn run_platform_trust_install(_cert_path: &Path) -> Result<CaTrustInstallOutcome> {
    Ok(CaTrustInstallOutcome::Unavailable)
}

fn linux_anchor_file() -> PathBuf {
    if PathBuf::from("/etc/pki/ca-trust/source/anchors").is_dir() {
        PathBuf::from("/etc/pki/ca-trust/source/anchors").join(LINUX_ANCHOR_NAME)
    } else if PathBuf::from("/etc/ca-certificates/trust-source/anchors").is_dir() {
        PathBuf::from("/etc/ca-certificates/trust-source/anchors").join(LINUX_ANCHOR_NAME)
    } else {
        PathBuf::from("/usr/local/share/ca-certificates").join(LINUX_ANCHOR_NAME)
    }
}

fn linux_refresh_command() -> &'static str {
    match linux_anchor_file().parent().and_then(|dir| dir.to_str()) {
        Some("/usr/local/share/ca-certificates") => "update-ca-certificates",
        _ => "update-ca-trust extract",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_once_then_loads_the_same_issuer() {
        let dir = tempfile::tempdir().unwrap();
        let ca = CaManager::at(dir.path().join("ca"));

        assert_eq!(ca.state().unwrap(), CaState::Missing);
        ca.initialize().unwrap();
        let generated = fs::read_to_string(ca.cert_path()).unwrap();

        let pem = pem::parse(&generated).unwrap();
        let (_, parsed) =
            x509_parser::certificate::X509Certificate::from_der(pem.contents()).unwrap();
        assert!(
            parsed
                .subject()
                .iter_common_name()
                .any(|cn| cn.as_str().ok() == Some("Cursor BYOK Local CA"))
        );

        ca.initialize().unwrap();
        assert_eq!(fs::read_to_string(ca.cert_path()).unwrap(), generated);
        assert!(ca.load().is_ok());
    }

    #[test]
    fn a_key_that_does_not_match_the_certificate_is_invalid_and_initialize_recovers() {
        let dir = tempfile::tempdir().unwrap();
        let ca = CaManager::at(dir.path().join("ca"));
        ca.initialize().unwrap();

        let other = KeyPair::generate_rsa_for(&PKCS_RSA_SHA256, RsaKeySize::_3072).unwrap();
        fs::write(ca.key_path(), other.serialize_pem()).unwrap();

        assert_eq!(ca.state().unwrap(), CaState::Invalid);
        assert!(ca.load().is_err());

        // `initialize` regenerates invalid / incomplete CA pairs cleanly.
        ca.initialize().unwrap();
        assert_eq!(ca.state().unwrap(), CaState::Untrusted);
        assert!(ca.load().is_ok());

        // Missing key + corrupted cert -> Invalid -> regenerated cleanly.
        fs::remove_file(ca.key_path()).unwrap();
        fs::write(ca.cert_path(), "not-a-valid-pem").unwrap();
        assert_eq!(ca.state().unwrap(), CaState::Invalid);
        ca.initialize().unwrap();
        assert_eq!(ca.state().unwrap(), CaState::Untrusted);
        assert!(ca.load().is_ok());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_ssl_trust_rejects_untrusted_ca_and_accepts_when_anchored() {
        let dir = tempfile::tempdir().unwrap();
        let ca = CaManager::at(dir.path().join("ca"));
        ca.initialize().unwrap();

        let cert = fs::read_to_string(ca.cert_path()).unwrap();
        let loaded = ca.load().unwrap();

        assert!(!is_installed(&cert, &loaded.issuer).unwrap());

        let (mut trust, ca_sec) = build_macos_ssl_trust(&cert, &loaded.issuer).unwrap();
        trust.set_anchor_certificates(&[ca_sec]).unwrap();
        trust.set_trust_anchor_certificates_only(true).unwrap();
        assert!(trust.evaluate_with_error().is_ok());
    }

    #[test]
    fn macos_install_command_passes_tricky_paths_strictly_through_argv() {
        let tricky = PathBuf::from("/Users/o'reilly \"quoted\"/$(id)/`uname`/-dash/ca.crt");
        let spec = macos_install_command(&tricky);
        assert_eq!(spec.program, "/usr/bin/osascript");
        assert_eq!(
            spec.args,
            vec![
                OsString::from("-e"),
                OsString::from("on run argv"),
                OsString::from("-e"),
                OsString::from(MACOS_INSTALL_APPLESCRIPT),
                OsString::from("-e"),
                OsString::from("end run"),
                OsString::from("--"),
                tricky.as_os_str().to_os_string(),
            ]
        );
        // None of the `-e` script fragments may interpolate the path.
        for script_arg in &spec.args[..6] {
            let text = script_arg.to_string_lossy();
            assert!(!text.contains("o'reilly"), "path leaked into AppleScript");
            assert!(
                !text.contains("$(id)"),
                "shell subshell leaked into AppleScript"
            );
        }
    }

    #[test]
    fn linux_install_command_passes_paths_strictly_as_positional_argv_and_rolls_back_on_refresh_error()
     {
        let tricky_cert = PathBuf::from("/home/a'b \"c\"/$(id)/`id`/-ca.crt");
        let anchor = PathBuf::from("/usr/local/share/ca-certificates/cursor-byok-local-ca.crt");
        let spec = linux_install_command(&tricky_cert, &anchor, "update-ca-certificates");
        assert_eq!(spec.program, "pkexec");
        assert_eq!(spec.args[0], OsString::from("sh"));
        assert_eq!(spec.args[1], OsString::from("-c"));
        let script = spec.args[2].to_string_lossy();
        assert!(
            script.contains("cp -- \"$1\" \"$2\""),
            "script must copy via positional args with --"
        );
        assert!(
            script.contains("update-ca-certificates")
                && script.contains("|| { rm -f -- \"$2\"; exit 1; }"),
            "script must refresh CA bundle and roll back anchor on failure: {script}"
        );
        assert!(
            !script.contains("a'b") && !script.contains("$(id)") && !script.contains("`id`"),
            "cert path must never be interpolated into shell script"
        );
        assert_eq!(spec.args[3], OsString::from("sh"));
        assert_eq!(spec.args[4], tricky_cert.as_os_str());
        assert_eq!(spec.args[5], anchor.as_os_str());

        let rhel_spec = linux_install_command(
            &tricky_cert,
            Path::new("/etc/pki/ca-trust/source/anchors/cursor-byok-local-ca.crt"),
            "update-ca-trust extract",
        );
        assert!(
            rhel_spec.args[2]
                .to_string_lossy()
                .contains("update-ca-trust extract"),
            "RHEL/Fedora refresh command should be preserved"
        );

        #[cfg(unix)]
        {
            let tmp = tempfile::tempdir().unwrap();
            let src = tmp.path().join("ca.crt");
            let dst = tmp.path().join("anchors").join("cursor-byok-local-ca.crt");
            fs::write(&src, "test-cert").unwrap();
            let failing = linux_install_command(&src, &dst, "false");
            let status = Command::new(&failing.args[0])
                .args(&failing.args[1..])
                .status()
                .unwrap();
            assert!(!status.success(), "failed refresh must exit non-zero");
            assert!(
                !dst.exists(),
                "failed refresh must roll back the copied anchor file"
            );

            let succeeding = linux_install_command(&src, &dst, "true");
            let status = Command::new(&succeeding.args[0])
                .args(&succeeding.args[1..])
                .status()
                .unwrap();
            assert!(status.success(), "successful refresh must exit zero");
            assert!(dst.is_file(), "successful refresh keeps the anchor file");
        }
    }

    #[test]
    fn manual_install_commands_cover_all_platforms_and_escape_quotes() {
        let cert = Path::new("/tmp/o'reilly \"dev\"/ca.crt");
        let anchor = Path::new("/usr/local/share/ca-certificates/cursor-byok-local-ca.crt");

        let mac = install_command_for_os("macos", cert, anchor, "update-ca-certificates").unwrap();
        assert!(
            mac.contains("'/tmp/o'\\''reilly \"dev\"/ca.crt'"),
            "macOS manual command must escape single quotes: {mac}"
        );

        let win = install_command_for_os(
            "windows",
            Path::new(r#"C:\Users\o"b\ca.crt"#),
            anchor,
            "update-ca-certificates",
        )
        .unwrap();
        assert_eq!(
            win,
            r#"certutil -user -addstore -f Root "C:\Users\o""b\ca.crt""#
        );

        let linux =
            install_command_for_os("linux", cert, anchor, "update-ca-certificates").unwrap();
        assert_eq!(
            linux,
            "sudo cp -- '/tmp/o'\\''reilly \"dev\"/ca.crt' '/usr/local/share/ca-certificates/cursor-byok-local-ca.crt' && sudo update-ca-certificates"
        );

        assert_eq!(
            install_command_for_os("freebsd", cert, anchor, "update-ca-certificates"),
            None
        );
    }

    #[test]
    fn classifies_macos_and_linux_install_cancellation_and_failures() {
        assert_eq!(
            classify_macos_install_output(Some(0), ""),
            CaTrustInstallOutcome::Trusted
        );
        assert_eq!(
            classify_macos_install_output(
                Some(1),
                "36:145: execution error: User canceled. (-128)\n"
            ),
            CaTrustInstallOutcome::Cancelled
        );
        assert_eq!(
            classify_macos_install_output(Some(1), "User cancelled"),
            CaTrustInstallOutcome::Cancelled
        );
        assert_eq!(
            classify_macos_install_output(Some(1), "error code -128"),
            CaTrustInstallOutcome::Cancelled
        );
        assert_eq!(
            classify_macos_install_output(Some(1), "SecTrustSettingsSetTrustSettings: CSSMERR"),
            CaTrustInstallOutcome::Failed
        );

        assert_eq!(
            classify_linux_install_output(Some(0), ""),
            CaTrustInstallOutcome::Trusted
        );
        assert_eq!(
            classify_linux_install_output(
                Some(126),
                "Error executing command as another user: Request dismissed"
            ),
            CaTrustInstallOutcome::Cancelled
        );
        assert_eq!(
            classify_linux_install_output(Some(1), "Authentication dialog dismissed"),
            CaTrustInstallOutcome::Cancelled
        );
        assert_eq!(
            classify_linux_install_output(Some(127), "Not authorized"),
            CaTrustInstallOutcome::Failed
        );
    }

    #[test]
    fn install_trust_initializes_missing_or_invalid_ca_and_verifies_post_state() {
        let dir = tempfile::tempdir().unwrap();
        let trusted = Arc::new(AtomicBool::new(false));
        let ca = CaManager::at_with_trust_flag(dir.path().join("ca"), Arc::clone(&trusted));

        // 1. Missing -> auto-initializes, invokes runner with canonical path,
        //    and returns Trusted once the trust probe confirms Ready.
        assert_eq!(ca.state().unwrap(), CaState::Missing);
        let outcome = ca
            .install_trust_with(|path| {
                let expected = fs::canonicalize(ca.cert_path()).unwrap();
                assert_eq!(path, expected.as_path());
                assert!(path.is_file(), "CA certificate must exist before elevation");
                trusted.store(true, Ordering::SeqCst);
                Ok(CaTrustInstallOutcome::Trusted)
            })
            .unwrap();
        assert_eq!(outcome, CaTrustInstallOutcome::Trusted);
        assert_eq!(ca.state().unwrap(), CaState::Ready);

        // 2. Ready -> skips runner entirely.
        let outcome = ca
            .install_trust_with(|_| panic!("runner must not run when CA is already trusted"))
            .unwrap();
        assert_eq!(outcome, CaTrustInstallOutcome::Trusted);

        // 3. Invalid -> regenerates a valid cert; user cancel yields Cancelled
        //    while leaving the freshly generated cert ready for manual fallback.
        trusted.store(false, Ordering::SeqCst);
        fs::write(ca.cert_path(), "corrupted").unwrap();
        assert_eq!(ca.state().unwrap(), CaState::Invalid);
        let outcome = ca
            .install_trust_with(|path| {
                assert!(path.is_file(), "regenerated CA must be on disk");
                Ok(CaTrustInstallOutcome::Cancelled)
            })
            .unwrap();
        assert_eq!(outcome, CaTrustInstallOutcome::Cancelled);
        assert_eq!(ca.state().unwrap(), CaState::Untrusted);
        let saved_cert = fs::read_to_string(ca.cert_path()).unwrap();

        // 4. Untrusted -> keeps existing cert untouched; if runner exits 0 yet
        //    the trust probe still reports untrusted, downgrade to Failed.
        let outcome = ca
            .install_trust_with(|_| Ok(CaTrustInstallOutcome::Trusted))
            .unwrap();
        assert_eq!(outcome, CaTrustInstallOutcome::Failed);
        assert_eq!(fs::read_to_string(ca.cert_path()).unwrap(), saved_cert);

        // 5. Failed runner outcome is never overridden to Trusted even if the
        //    probe flips true (e.g., a partial anchor write before refresh failed).
        let outcome = ca
            .install_trust_with(|_| {
                trusted.store(true, Ordering::SeqCst);
                Ok(CaTrustInstallOutcome::Failed)
            })
            .unwrap();
        assert_eq!(outcome, CaTrustInstallOutcome::Failed);
        trusted.store(false, Ordering::SeqCst);

        // 6. Unavailable passes through cleanly without touching the cert.
        let outcome = ca
            .install_trust_with(|_| Ok(CaTrustInstallOutcome::Unavailable))
            .unwrap();
        assert_eq!(outcome, CaTrustInstallOutcome::Unavailable);

        // 7. Symlinked cert escaping the managed CA directory is rejected.
        #[cfg(unix)]
        {
            let outside = dir.path().join("outside.crt");
            fs::write(&outside, &saved_cert).unwrap();
            fs::remove_file(ca.cert_path()).unwrap();
            std::os::unix::fs::symlink(&outside, ca.cert_path()).unwrap();
            let err = ca
                .install_trust_with(|_| panic!("runner must not execute for escaped symlink"))
                .unwrap_err();
            assert!(
                err.to_string().contains("escapes the managed CA directory"),
                "unexpected error: {err}"
            );
        }
    }
}
