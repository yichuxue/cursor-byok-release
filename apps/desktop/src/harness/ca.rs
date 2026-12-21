//! The local certificate authority that signs certificates for `*.cursor.sh`.
//!
//! It lives in the app's data directory and stays valid for years; Cursor
//! accepts it only once the user has trusted it in the system store, which is
//! why the app can report the state and the command but never escalate itself.

use std::{fs, path::PathBuf};

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

use rcgen::{
    BasicConstraints, CertificateParams, DistinguishedName, DnType, IsCa, Issuer, KeyPair,
    KeyUsagePurpose, PKCS_RSA_SHA256, RsaKeySize,
};
use time::{Duration, OffsetDateTime};
use x509_parser::prelude::FromDer;

use super::{CaState, Error, Result};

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
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TrustProbe {
    System,
    AlwaysTrusted,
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
                if self.trust_probe == TrustProbe::AlwaysTrusted {
                    return Ok(CaState::Ready);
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

    /// The command a user pastes into a terminal to trust this CA. The app
    /// cannot run it: it needs an administrator password.
    pub fn install_command(&self) -> Option<String> {
        let path = self.cert_path().to_string_lossy().replace('\'', "'\\''");
        match std::env::consts::OS {
            "macos" => Some(format!(
                "sudo security add-trusted-cert -d -r trustRoot -p ssl -k /Library/Keychains/System.keychain '{path}'"
            )),
            "windows" => Some(format!(
                "certutil -addstore -f Root \"{}\"",
                self.cert_path().display()
            )),
            "linux" => {
                let anchor = linux_anchor_file();
                Some(format!(
                    "sudo cp '{}' '{}' && sudo {}",
                    path,
                    anchor.display(),
                    linux_refresh_command()
                ))
            }
            _ => None,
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
}
