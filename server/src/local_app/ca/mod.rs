//! Installs and manages the local certificate authority.
use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::PathBuf,
};

#[cfg(target_os = "windows")]
mod windows;

#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

use rcgen::{
    BasicConstraints, CertificateParams, DistinguishedName, DnType, IsCa, Issuer, KeyPair,
    KeyUsagePurpose, RsaKeySize, PKCS_RSA_SHA256,
};
use time::{Duration, OffsetDateTime};
use x509_parser::prelude::FromDer;

use crate::{Error, Result};

use super::CaState;

#[derive(Clone)]
pub struct CaManager {
    dir: PathBuf,
}

pub struct LoadedCa {
    pub issuer: Issuer<'static, KeyPair>,
}

impl CaManager {
    pub(super) fn in_directory(dir: PathBuf) -> Self {
        Self { dir }
    }

    fn cert_path(&self) -> PathBuf {
        self.dir.join("ca.crt")
    }
    fn key_path(&self) -> PathBuf {
        self.dir.join("ca.key")
    }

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
                Ok(if is_installed(&cert, &issuer)? {
                    CaState::Ready
                } else {
                    CaState::Untrusted
                })
            }
            _ => Ok(CaState::Invalid),
        }
    }

    pub fn load(&self) -> Result<LoadedCa> {
        let cert = fs::read_to_string(self.cert_path())?;
        let key = fs::read_to_string(self.key_path())?;
        Ok(LoadedCa {
            issuer: parse_issuer(&cert, &key)?,
        })
    }

    pub(super) fn read_cert_pem(&self) -> Result<String> {
        let cert = fs::read_to_string(self.cert_path()).map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                Error::Config("local CA certificate is missing".into())
            } else {
                Error::from(error)
            }
        })?;
        let key = fs::read_to_string(self.key_path()).map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                Error::Config("local CA private key is missing".into())
            } else {
                Error::from(error)
            }
        })?;
        let mut blocks = pem::parse_many(&cert)
            .map_err(|error| Error::Config(format!("parse CA PEM: {error}")))?;
        if blocks.len() != 1 || blocks[0].tag() != "CERTIFICATE" {
            return Err(Error::Config("invalid local CA certificate PEM".into()));
        }
        let _ = parse_issuer(&cert, &key)?;
        let parsed = blocks.pop().expect("checked single PEM block");
        Ok(pem::encode_config(
            &pem::Pem::new("CERTIFICATE", parsed.into_contents()),
            pem::EncodeConfig::new().set_line_ending(pem::LineEnding::LF),
        ))
    }

    pub fn install_command(&self) -> Option<String> {
        let path = self.cert_path().to_string_lossy().replace('\'', "'\\''");
        match std::env::consts::OS {
            "macos" => dirs::home_dir().map(|_| {
                format!(
                    "sudo security add-trusted-cert -d -r trustRoot -p ssl -k /Library/Keychains/System.keychain '{}'",
                    path
                )
            }),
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

    pub fn initialize_local(&self) -> Result<()> {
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
        params.not_before = OffsetDateTime::now_utc() - Duration::minutes(5);
        params.not_after = OffsetDateTime::now_utc() + Duration::days(3652);
        let cert = params
            .self_signed(&key)
            .map_err(|error| Error::Config(format!("generate CA certificate: {error}")))?;
        write_atomic(&self.key_path(), key.serialize_pem().as_bytes(), 0o600)?;
        write_atomic(&self.cert_path(), cert.pem().as_bytes(), 0o644)?;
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
            "CA certificate and private key do not match".into(),
        ));
    }
    if !parsed.validity().is_valid() {
        return Err(Error::Config(
            "CA certificate is outside its validity period".into(),
        ));
    }
    if !parsed
        .basic_constraints()
        .map_err(|error| Error::Config(format!("read CA constraints: {error}")))?
        .is_some_and(|constraints| constraints.value.ca)
    {
        return Err(Error::Config("certificate is not a CA".into()));
    }
    Issuer::from_ca_cert_pem(cert, key)
        .map_err(|error| Error::Config(format!("parse CA certificate: {error}")))
}

fn write_atomic(path: &std::path::Path, data: &[u8], _mode: u32) -> Result<()> {
    let temp = path.with_extension(format!("{}.tmp", uuid::Uuid::new_v4()));
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(_mode);
    let mut file = options.open(&temp)?;
    let result = (|| -> Result<()> {
        file.write_all(data)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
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
    params.not_before = OffsetDateTime::now_utc() - Duration::minutes(5);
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

#[cfg(target_os = "macos")]
fn is_installed(cert: &str, issuer: &Issuer<'static, KeyPair>) -> Result<bool> {
    let (trust, _ca_sec) = build_macos_ssl_trust(cert, issuer)?;
    Ok(trust.evaluate_with_error().is_ok())
}

#[cfg(target_os = "windows")]
fn is_installed(cert: &str, _issuer: &Issuer<'static, KeyPair>) -> Result<bool> {
    windows::is_installed(cert)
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
    fn initialize_local_recovers_from_invalid_and_incomplete_ca_files() {
        let dir = tempfile::tempdir().unwrap();
        let manager = CaManager::in_directory(dir.path().join("ca"));
        assert!(matches!(manager.state().unwrap(), CaState::Missing));

        // Corrupted cert + missing key -> Invalid -> regenerated cleanly.
        fs::create_dir_all(&manager.dir).unwrap();
        fs::write(manager.cert_path(), "not-a-valid-pem").unwrap();
        assert!(matches!(manager.state().unwrap(), CaState::Invalid));

        manager.initialize_local().unwrap();
        assert!(matches!(manager.state().unwrap(), CaState::Untrusted));
        manager.load().unwrap();

        #[cfg(unix)]
        {
            let key_mode = fs::metadata(manager.key_path())
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(key_mode, 0o600);
            let dir_mode = fs::metadata(&manager.dir).unwrap().permissions().mode() & 0o777;
            assert_eq!(dir_mode, 0o700);
        }

        // Corrupted key alongside valid cert -> Invalid -> regenerated cleanly.
        fs::write(manager.key_path(), "corrupted-key").unwrap();
        assert!(matches!(manager.state().unwrap(), CaState::Invalid));
        manager.initialize_local().unwrap();
        assert!(matches!(manager.state().unwrap(), CaState::Untrusted));
        manager.load().unwrap();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_ssl_trust_rejects_untrusted_ca_and_accepts_when_anchored() {
        let dir = tempfile::tempdir().unwrap();
        let manager = CaManager::in_directory(dir.path().join("ca"));
        manager.initialize_local().unwrap();

        let cert = fs::read_to_string(manager.cert_path()).unwrap();
        let loaded = manager.load().unwrap();

        // Untrusted against the real macOS trust store (without mutating Keychain).
        assert!(!is_installed(&cert, &loaded.issuer).unwrap());

        // Anchoring the CA in memory verifies the probe leaf passes Apple's SSL policy.
        let (mut trust, ca_sec) = build_macos_ssl_trust(&cert, &loaded.issuer).unwrap();
        trust.set_anchor_certificates(&[ca_sec]).unwrap();
        trust.set_trust_anchor_certificates_only(true).unwrap();
        assert!(trust.evaluate_with_error().is_ok());
    }

    #[test]
    fn read_cert_pem_rejects_multi_block_pems_and_normalizes_crlf() {
        let dir = tempfile::tempdir().unwrap();
        let manager = CaManager::in_directory(dir.path().join("ca"));
        manager.initialize_local().unwrap();

        let original = fs::read_to_string(manager.cert_path()).unwrap();
        let normalized_lf = original.replace("\r\n", "\n");

        let crlf = normalized_lf.replace('\n', "\r\n");
        fs::write(manager.cert_path(), &crlf).unwrap();
        let read_back = manager.read_cert_pem().unwrap();
        assert!(!read_back.contains('\r'));
        assert!(read_back.starts_with("-----BEGIN CERTIFICATE-----\n"));
        assert!(read_back.ends_with("-----END CERTIFICATE-----\n"));
        assert_eq!(
            pem::parse(&read_back).unwrap().contents(),
            pem::parse(&original).unwrap().contents()
        );

        let multi = format!("{normalized_lf}\n{normalized_lf}");
        fs::write(manager.cert_path(), &multi).unwrap();
        assert!(manager.read_cert_pem().is_err());
    }
}
