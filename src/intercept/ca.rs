//! The intercept CA: created once by `anthroxy intercept init`, loaded when
//! the router starts, issuing a short-lived leaf for each intercepted host.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use rcgen::{
    BasicConstraints, CertificateParams, DistinguishedName, DnType, ExtendedKeyUsagePurpose,
    GeneralSubtree, IsCa, Issuer, KeyPair, KeyUsagePurpose, NameConstraints,
};
use tokio_rustls::rustls::ServerConfig;
use tokio_rustls::rustls::pki_types::pem::PemObject;
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};

use super::HOSTS;

/// The CA certificate, the file clients are told to trust.
pub const CERT_FILE: &str = "ca.pem";
/// The CA key, owner-only.
pub const KEY_FILE: &str = "ca.key";

const COMMON_NAME: &str = "anthroxy intercept CA";
const CA_YEARS: i16 = 10;
const LEAF_DAYS: i64 = 30;
/// A leaf this close to its end is replaced before it is handed out.
const RENEW_DAYS: i64 = 7;

#[derive(Debug, thiserror::Error)]
pub enum CaError {
    #[error("{} already exists; remove it to create a new CA", .0.display())]
    Exists(PathBuf),
    #[error("no intercept CA in {}; create one with `anthroxy intercept init`", .0.display())]
    Missing(PathBuf),
    #[error("{}: {source}", path.display())]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("{}: {source}", path.display())]
    Key {
        path: PathBuf,
        #[source]
        source: rcgen::Error,
    },
    #[error("cannot issue a certificate: {0}")]
    Issue(#[from] rcgen::Error),
    #[error("cannot build a TLS configuration: {0}")]
    Tls(#[from] tokio_rustls::rustls::Error),
}

/// Creates a CA in `dir` and returns the certificate's path. An existing key
/// is never replaced.
pub fn init(dir: &Path) -> Result<PathBuf, CaError> {
    let io = |path: &Path| {
        let path = path.to_path_buf();
        move |source| CaError::Io { path, source }
    };
    let (cert_path, key_path) = (dir.join(CERT_FILE), dir.join(KEY_FILE));
    crate::private_fs::create_dir_private(dir).map_err(io(dir))?;
    if key_path.exists() {
        return Err(CaError::Exists(key_path));
    }
    let key = KeyPair::generate()?;
    let mut params = ca_params();
    validity(&mut params, today(), jiff::Span::new().years(CA_YEARS));
    let cert = params.self_signed(&key)?;
    crate::private_fs::write_private(&key_path, key.serialize_pem().as_bytes())
        .map_err(io(&key_path))?;
    std::fs::write(&cert_path, cert.pem()).map_err(io(&cert_path))?;
    Ok(cert_path)
}

/// What the CA certificate says about itself. Issuing needs the name and key
/// usage only, so [`Authority::load`] rebuilds the issuer from these and the
/// key, without parsing the certificate.
fn ca_params() -> CertificateParams {
    let mut params = CertificateParams::default();
    let mut name = DistinguishedName::new();
    name.push(DnType::CommonName, COMMON_NAME);
    params.distinguished_name = name;
    params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    params.name_constraints = Some(NameConstraints {
        permitted_subtrees: HOSTS
            .iter()
            .map(|host| GeneralSubtree::DnsName((*host).to_owned()))
            .collect(),
        excluded_subtrees: Vec::new(),
    });
    params
}

fn today() -> jiff::civil::Date {
    jiff::Timestamp::now()
        .to_zoned(jiff::tz::TimeZone::UTC)
        .date()
}

/// Valid from the start of the day before `today` to the start of `until`.
fn validity(params: &mut CertificateParams, today: jiff::civil::Date, until: jiff::Span) {
    let date = |day: jiff::civil::Date| {
        rcgen::date_time_ymd(i32::from(day.year()), day.month() as u8, day.day() as u8)
    };
    params.not_before = date(today.yesterday().expect("not the first day"));
    params.not_after = date(today.checked_add(until).expect("within range"));
}

/// The CA loaded from its directory, with the leaves it issued so far.
pub struct Authority {
    issuer: Issuer<'static, KeyPair>,
    ca: CertificateDer<'static>,
    leaves: Mutex<HashMap<&'static str, Leaf>>,
}

struct Leaf {
    config: Arc<ServerConfig>,
    issued_on: jiff::civil::Date,
    renew_on: jiff::civil::Date,
}

/// A leaf issued so far, for the console.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct LeafSeen {
    pub host: &'static str,
    pub issued_on: jiff::civil::Date,
    pub renew_on: jiff::civil::Date,
}

impl Authority {
    pub fn load(dir: &Path) -> Result<Self, CaError> {
        let (cert_path, key_path) = (dir.join(CERT_FILE), dir.join(KEY_FILE));
        if !key_path.exists() || !cert_path.exists() {
            return Err(CaError::Missing(dir.to_path_buf()));
        }
        let read = |path: &Path| {
            std::fs::read_to_string(path).map_err(|source| CaError::Io {
                path: path.to_path_buf(),
                source,
            })
        };
        let key = KeyPair::from_pem(&read(&key_path)?).map_err(|source| CaError::Key {
            path: key_path.clone(),
            source,
        })?;
        let ca = CertificateDer::from_pem_slice(read(&cert_path)?.as_bytes()).map_err(|e| {
            CaError::Io {
                path: cert_path.clone(),
                source: std::io::Error::other(e.to_string()),
            }
        })?;
        Ok(Self {
            issuer: Issuer::new(ca_params(), key),
            ca,
            leaves: Mutex::new(HashMap::new()),
        })
    }

    /// The TLS configuration presenting a leaf for `host`, one of
    /// [`HOSTS`].
    pub fn server_config(&self, host: &'static str) -> Result<Arc<ServerConfig>, CaError> {
        self.server_config_on(host, today())
    }

    /// [`Self::server_config`] as of `today`: the cached leaf until
    /// [`RENEW_DAYS`] before it ends, a fresh one from then on.
    fn server_config_on(
        &self,
        host: &'static str,
        today: jiff::civil::Date,
    ) -> Result<Arc<ServerConfig>, CaError> {
        let mut leaves = self
            .leaves
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(leaf) = leaves.get(host)
            && today < leaf.renew_on
        {
            return Ok(leaf.config.clone());
        }
        self.issue(host, today).inspect(|config| {
            let renew_on = today
                .checked_add(jiff::Span::new().days(LEAF_DAYS - RENEW_DAYS))
                .expect("within range");
            leaves.insert(
                host,
                Leaf {
                    config: config.clone(),
                    issued_on: today,
                    renew_on,
                },
            );
        })
    }

    /// The leaves issued so far, by host.
    pub fn leaves(&self) -> Vec<LeafSeen> {
        let leaves = self
            .leaves
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut seen: Vec<LeafSeen> = leaves
            .iter()
            .map(|(host, leaf)| LeafSeen {
                host,
                issued_on: leaf.issued_on,
                renew_on: leaf.renew_on,
            })
            .collect();
        seen.sort_by_key(|leaf| leaf.host);
        seen
    }

    /// The CA certificate.
    pub fn certificate(&self) -> &CertificateDer<'static> {
        &self.ca
    }

    /// The CA certificate's SHA-256 fingerprint, as a trust store shows it:
    /// upper-case hex pairs joined by colons.
    pub fn fingerprint(&self) -> String {
        ring::digest::digest(&ring::digest::SHA256, &self.ca)
            .as_ref()
            .iter()
            .map(|byte| format!("{byte:02X}"))
            .collect::<Vec<_>>()
            .join(":")
    }

    /// A fresh leaf for `host`, whatever the host, valid from the day before
    /// `today` for [`LEAF_DAYS`].
    fn issue(&self, host: &str, today: jiff::civil::Date) -> Result<Arc<ServerConfig>, CaError> {
        let key = KeyPair::generate()?;
        let mut params = CertificateParams::new(vec![host.to_owned()])?;
        params.distinguished_name = DistinguishedName::new();
        params.distinguished_name.push(DnType::CommonName, host);
        params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        params.use_authority_key_identifier_extension = true;
        validity(&mut params, today, jiff::Span::new().days(LEAF_DAYS));
        let cert = params.signed_by(&key, &self.issuer)?;
        let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.serialize_der()));
        let mut config = ServerConfig::builder_with_provider(Arc::new(
            tokio_rustls::rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()?
        .with_no_client_auth()
        .with_single_cert(vec![cert.der().clone(), self.ca.clone()], key)?;
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        Ok(Arc::new(config))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::intercept::API_HOST;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio_rustls::rustls::pki_types::ServerName;
    use tokio_rustls::rustls::{ClientConfig, RootCertStore};
    use tokio_rustls::{TlsAcceptor, TlsConnector};

    fn trusting(dir: &Path) -> ClientConfig {
        let pem = std::fs::read(dir.join(CERT_FILE)).unwrap();
        let mut roots = RootCertStore::empty();
        for cert in rustls_pemfile(&pem) {
            roots.add(cert).unwrap();
        }
        ClientConfig::builder()
            .with_root_certificates(roots)
            .with_no_client_auth()
    }

    fn rustls_pemfile(pem: &[u8]) -> Vec<CertificateDer<'static>> {
        CertificateDer::pem_slice_iter(pem)
            .map(Result::unwrap)
            .collect()
    }

    /// Completes a handshake for `name` against `server`; the error is the
    /// client's.
    async fn handshake(
        server: Arc<ServerConfig>,
        client: ClientConfig,
        name: &'static str,
    ) -> Result<(), std::io::Error> {
        let (a, b) = tokio::io::duplex(64 * 1024);
        let accept = tokio::spawn(async move {
            let mut tls = TlsAcceptor::from(server).accept(a).await?;
            tls.write_all(b"ok").await?;
            tls.shutdown().await
        });
        let mut tls = TlsConnector::from(Arc::new(client))
            .connect(ServerName::try_from(name).unwrap(), b)
            .await?;
        let mut got = Vec::new();
        tls.read_to_end(&mut got).await?;
        assert_eq!(got, b"ok");
        let _ = accept.await;
        Ok(())
    }

    #[test]
    fn init_writes_the_key_owner_only_and_never_replaces_it() {
        let dir = tempfile::tempdir().unwrap();
        let ca_dir = dir.path().join("intercept");
        let cert = init(&ca_dir).expect("first init creates the CA");
        assert_eq!(cert, ca_dir.join(CERT_FILE));
        assert!(
            std::fs::read_to_string(&cert)
                .unwrap()
                .contains("BEGIN CERTIFICATE")
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(ca_dir.join(KEY_FILE))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        let key = std::fs::read(ca_dir.join(KEY_FILE)).unwrap();
        assert!(matches!(init(&ca_dir), Err(CaError::Exists(_))));
        assert_eq!(std::fs::read(ca_dir.join(KEY_FILE)).unwrap(), key);
    }

    #[test]
    fn load_without_a_ca_names_the_command_that_makes_one() {
        let dir = tempfile::tempdir().unwrap();
        let error = Authority::load(dir.path()).err().unwrap();
        assert!(
            error.to_string().contains("anthroxy intercept init"),
            "{error}"
        );
    }

    #[tokio::test]
    async fn a_leaf_for_each_intercepted_host_verifies_against_the_ca() {
        let dir = tempfile::tempdir().unwrap();
        init(dir.path()).unwrap();
        let authority = Authority::load(dir.path()).unwrap();
        for host in HOSTS {
            let server = authority.server_config(host).unwrap();
            assert_eq!(server.alpn_protocols, vec![b"http/1.1".to_vec()]);
            handshake(server, trusting(dir.path()), host)
                .await
                .unwrap_or_else(|e| panic!("{host}: {e}"));
        }
    }

    #[tokio::test]
    async fn the_ca_cannot_vouch_for_another_host() {
        let dir = tempfile::tempdir().unwrap();
        init(dir.path()).unwrap();
        let authority = Authority::load(dir.path()).unwrap();
        let forged = authority.issue("example.com", today()).unwrap();
        let error = handshake(forged, trusting(dir.path()), "example.com")
            .await
            .unwrap_err();
        assert!(
            error.to_string().to_lowercase().contains("name"),
            "rejected for its name constraint: {error}"
        );
    }

    #[test]
    fn a_leaf_is_reissued_a_week_before_it_ends() {
        let dir = tempfile::tempdir().unwrap();
        init(dir.path()).unwrap();
        let authority = Authority::load(dir.path()).unwrap();
        let day = |offset: i64| today().checked_add(jiff::Span::new().days(offset)).unwrap();
        let leaf = |offset| authority.server_config_on(API_HOST, day(offset)).unwrap();
        let first = leaf(0);
        assert!(Arc::ptr_eq(&first, &leaf(LEAF_DAYS - RENEW_DAYS - 1)));
        let renewed = leaf(LEAF_DAYS - RENEW_DAYS);
        assert!(!Arc::ptr_eq(&first, &renewed));
        assert!(Arc::ptr_eq(&renewed, &leaf(LEAF_DAYS - RENEW_DAYS + 1)));
        assert!(Arc::ptr_eq(
            &authority.server_config(API_HOST).unwrap(),
            &renewed
        ));
    }
}
