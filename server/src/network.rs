//! Owns reusable outbound HTTP clients configured from persisted proxy settings.

use std::{
    hash::{Hash, Hasher},
    sync::Arc,
    time::{Duration, Instant},
};

use tokio::sync::RwLock;

use crate::{
    store::{ProxySettingsSecret, Store},
    Error, Result,
};

#[cfg(test)]
mod outbound;

const LOCAL_NO_PROXY: &str = concat!(
    "localhost,localhost.,127.0.0.0/8,::1,::ffff:127.0.0.0/104,",
    "10.0.0.0/8,172.16.0.0/12,192.168.0.0/16,169.254.0.0/16,fe80::/10",
);

/// How often cached clients re-check the effective proxy configuration.
///
/// reqwest resolves the OS system proxy once when a `Client` is built and
/// freezes it into the connector, so a running process never notices when a
/// system-wide proxy is toggled (e.g. Clash on/off or a port change).
const FINGERPRINT_CHECK_INTERVAL: Duration = Duration::from_secs(2);
/// A dead local proxy or upstream node should fail quickly so Cursor can retry
/// instead of showing a reconnecting state for the OS-level TCP timeout.
const OUTBOUND_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Detect half-open proxy connections after sleep/wake before the next RPC.
const OUTBOUND_TCP_KEEPALIVE: Duration = Duration::from_secs(30);
/// Drop stale pooled connections sooner; a long-lived pool otherwise reuses a
/// connection the local proxy closed while the machine was suspended.
const OUTBOUND_POOL_IDLE_TIMEOUT: Duration = Duration::from_secs(30);
const PROVIDER_USER_AGENT: &str = concat!("cursor-byok/", env!("CARGO_PKG_VERSION"));

#[derive(Clone)]
pub struct NetworkClients {
    store: Store,
    cache: Arc<RwLock<ClientCache>>,
}

#[derive(Default)]
struct ClientCache {
    default: Option<reqwest::Client>,
    cursor: Option<reqwest::Client>,
    provider: Option<(Duration, reqwest::Client)>,
    route: Option<CachedProxy>,
}

struct CachedProxy {
    fingerprint: u64,
    checked_at: Instant,
    loopback_port: Option<u16>,
    proxy: Option<reqwest::Proxy>,
}

#[derive(Clone, Copy)]
enum ClientKind {
    Default,
    Cursor,
    Provider(Duration),
}

impl ClientCache {
    fn get(&self, kind: ClientKind) -> Option<&reqwest::Client> {
        match kind {
            ClientKind::Default => self.default.as_ref(),
            ClientKind::Cursor => self.cursor.as_ref(),
            ClientKind::Provider(timeout) => self
                .provider
                .as_ref()
                .filter(|(cached, _)| *cached == timeout)
                .map(|(_, client)| client),
        }
    }
}

impl NetworkClients {
    pub fn new(store: Store) -> Self {
        Self {
            store,
            cache: Arc::new(RwLock::new(ClientCache::default())),
        }
    }

    pub async fn default_client(&self) -> Result<reqwest::Client> {
        self.client(ClientKind::Default).await
    }

    pub async fn cursor_client(&self) -> Result<reqwest::Client> {
        self.client(ClientKind::Cursor).await
    }

    pub async fn provider_client(&self, timeout: Duration) -> Result<reqwest::Client> {
        self.client(ClientKind::Provider(timeout)).await
    }

    pub async fn invalidate(&self) {
        *self.cache.write().await = ClientCache::default();
    }

    async fn client(&self, kind: ClientKind) -> Result<reqwest::Client> {
        {
            let cache = self.cache.read().await;
            if let (Some(proxy), Some(client)) = (&cache.route, cache.get(kind)) {
                if proxy.checked_at.elapsed() < FINGERPRINT_CHECK_INTERVAL {
                    // The local listener can move even when the proxy settings haven't changed.
                    check_local_port(&self.store, proxy.loopback_port).await?;
                    return Ok(client.clone());
                }
            }
        }
        let mut cache = self.cache.write().await;
        if cache
            .route
            .as_ref()
            .is_none_or(|proxy| proxy.checked_at.elapsed() >= FINGERPRINT_CHECK_INTERVAL)
        {
            // Build the matcher and the fingerprint from the same configuration snapshot.
            let settings = self.store.proxy_settings_secret().await?;
            let fingerprint = proxy_fingerprint(&settings);
            if cache
                .route
                .as_ref()
                .is_some_and(|proxy| proxy.fingerprint != fingerprint)
            {
                tracing::info!("proxy configuration changed; rebuilding cached HTTP clients");
                *cache = ClientCache::default();
            }
            let (proxy, loopback_port) = configured_proxy(&settings)?;
            cache.route = Some(CachedProxy {
                fingerprint,
                checked_at: Instant::now(),
                loopback_port,
                proxy,
            });
        }
        let route = cache.route.as_ref().expect("initialized under write lock");
        check_local_port(&self.store, route.loopback_port).await?;
        if let Some(client) = cache.get(kind) {
            return Ok(client.clone());
        }
        let builder = http_builder(route.proxy.clone());
        let builder = match kind {
            ClientKind::Default => builder,
            ClientKind::Cursor => builder.redirect(reqwest::redirect::Policy::none()),
            ClientKind::Provider(timeout) => builder
                .user_agent(PROVIDER_USER_AGENT)
                .retry(reqwest::retry::never())
                .timeout(timeout)
                .redirect(reqwest::redirect::Policy::none()),
        };
        let client = builder.build()?;
        match kind {
            ClientKind::Default => cache.default = Some(client.clone()),
            ClientKind::Cursor => cache.cursor = Some(client.clone()),
            ClientKind::Provider(timeout) => cache.provider = Some((timeout, client.clone())),
        }
        Ok(client)
    }
}

fn proxy_fingerprint(settings: &ProxySettingsSecret) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    settings.mode.is_custom().hash(&mut hasher);
    if settings.mode.is_custom() {
        settings.address.hash(&mut hasher);
        settings.auth_enabled.hash(&mut hasher);
        settings.username.hash(&mut hasher);
        settings.password.hash(&mut hasher);
    } else {
        #[cfg(target_os = "macos")]
        macos::hash_system_proxy(&mut hasher);
    }
    hasher.finish()
}

#[cfg(target_os = "macos")]
mod macos {
    use std::hash::Hasher;

    use system_configuration::core_foundation::base::CFType;
    use system_configuration::core_foundation::dictionary::CFDictionary;
    use system_configuration::core_foundation::number::CFNumber;
    use system_configuration::core_foundation::string::{CFString, CFStringRef};
    use system_configuration::dynamic_store::SCDynamicStoreBuilder;
    use system_configuration::sys::schema_definitions::{
        kSCPropNetProxiesHTTPEnable, kSCPropNetProxiesHTTPPort, kSCPropNetProxiesHTTPProxy,
        kSCPropNetProxiesHTTPSEnable, kSCPropNetProxiesHTTPSPort, kSCPropNetProxiesHTTPSProxy,
    };

    pub fn hash_system_proxy(hasher: &mut impl Hasher) {
        let Some(store) = SCDynamicStoreBuilder::new("cursor-byok").build() else {
            return;
        };
        let Some(proxies) = store.get_proxies() else {
            return;
        };
        unsafe {
            hash_setting(
                &proxies,
                kSCPropNetProxiesHTTPEnable,
                kSCPropNetProxiesHTTPProxy,
                kSCPropNetProxiesHTTPPort,
                hasher,
            );
            hash_setting(
                &proxies,
                kSCPropNetProxiesHTTPSEnable,
                kSCPropNetProxiesHTTPSProxy,
                kSCPropNetProxiesHTTPSPort,
                hasher,
            );
        }
    }

    fn hash_setting(
        proxies: &CFDictionary<CFString, CFType>,
        enable_key: CFStringRef,
        host_key: CFStringRef,
        port_key: CFStringRef,
        hasher: &mut impl Hasher,
    ) {
        let enabled = proxies
            .find(enable_key)
            .and_then(|flag| flag.downcast::<CFNumber>())
            .and_then(|flag| flag.to_i32())
            .unwrap_or(0);
        hasher.write_i32(enabled);
        if enabled == 1 {
            if let Some(host) = proxies
                .find(host_key)
                .and_then(|host| host.downcast::<CFString>())
            {
                hasher.write(host.to_string().as_bytes());
            }
            if let Some(port) = proxies
                .find(port_key)
                .and_then(|port| port.downcast::<CFNumber>())
                .and_then(|port| port.to_i32())
            {
                hasher.write_i32(port);
            }
        }
    }
}

pub async fn client_builder(store: &Store) -> Result<reqwest::ClientBuilder> {
    Ok(http_builder(outbound_proxy(store).await?))
}

fn http_builder(proxy: Option<reqwest::Proxy>) -> reqwest::ClientBuilder {
    // Use the platform TLS stack for compatibility with provider gateways that
    // only offer legacy TLS 1.2 cipher suites unsupported by rustls.
    let mut builder = reqwest::Client::builder()
        .use_native_tls()
        .connect_timeout(OUTBOUND_CONNECT_TIMEOUT)
        .tcp_keepalive(OUTBOUND_TCP_KEEPALIVE)
        .pool_idle_timeout(OUTBOUND_POOL_IDLE_TIMEOUT);
    if let Some(proxy) = proxy {
        builder = builder.proxy(proxy);
    }
    builder
}

pub async fn client(store: &Store) -> Result<reqwest::Client> {
    Ok(client_builder(store).await?.build()?)
}

async fn outbound_proxy(store: &Store) -> Result<Option<reqwest::Proxy>> {
    let settings = store.proxy_settings_secret().await?;
    let (proxy, port) = configured_proxy(&settings)?;
    check_local_port(store, port).await?;
    Ok(proxy)
}

fn configured_proxy(
    settings: &ProxySettingsSecret,
) -> Result<(Option<reqwest::Proxy>, Option<u16>)> {
    if !settings.mode.is_custom() {
        return Ok((None, None));
    }
    Ok((
        Some(custom_proxy(settings)?),
        loopback_port(&settings.address)?,
    ))
}

fn custom_proxy(settings: &ProxySettingsSecret) -> Result<reqwest::Proxy> {
    let mut proxy = reqwest::Proxy::all(&settings.address)?
        .no_proxy(reqwest::NoProxy::from_string(LOCAL_NO_PROXY));
    if settings.auth_enabled {
        proxy = proxy.basic_auth(&settings.username, &settings.password);
    }
    Ok(proxy)
}

pub fn reject_self_proxy(address: &str, local_proxy_port: u16) -> Result<()> {
    reject_matching_port(loopback_port(address)?, local_proxy_port)
}

async fn check_local_port(store: &Store, upstream: Option<u16>) -> Result<()> {
    if upstream.is_some() {
        reject_matching_port(upstream, store.port_settings().await?.proxy_port)?;
    }
    Ok(())
}

fn reject_matching_port(upstream: Option<u16>, local_proxy_port: u16) -> Result<()> {
    if local_proxy_port != 0 && upstream == Some(local_proxy_port) {
        return Err(Error::Config(
            "proxy address cannot point to the Cursor BYOK local proxy".into(),
        ));
    }
    Ok(())
}

fn loopback_port(address: &str) -> Result<Option<u16>> {
    let url = url::Url::parse(address)
        .map_err(|error| Error::Config(format!("invalid proxy address: {error}")))?;
    // The URL parser treats SOCKS hosts as opaque, including numeric IPv4 hosts.
    let host = url::Host::parse(url.host_str().unwrap_or_default())
        .map_err(|_| Error::Config("invalid proxy host".into()))?;
    let local = match host {
        url::Host::Domain(host) => host.trim_end_matches('.').eq_ignore_ascii_case("localhost"),
        url::Host::Ipv4(address) => address.is_loopback(),
        url::Host::Ipv6(address) => {
            address.is_loopback()
                || address
                    .to_ipv4_mapped()
                    .is_some_and(|ipv4| ipv4.is_loopback())
        }
    };
    let port = match url.scheme() {
        "socks5" | "socks5h" => Some(url.port().unwrap_or(1080)),
        _ => url.port_or_known_default(),
    };
    Ok(port.filter(|_| local))
}

#[cfg(test)]
mod tests {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use super::*;
    use crate::store::ProxyMode;

    fn custom_settings(address: String) -> ProxySettingsSecret {
        ProxySettingsSecret {
            mode: ProxyMode::Custom,
            address,
            auth_enabled: false,
            username: String::new(),
            password: String::new(),
        }
    }

    #[test]
    fn custom_proxy_bypass_covers_rfc1918_and_link_local() {
        for host in [
            "localhost",
            "localhost.",
            "127.0.0.0/8",
            "::1",
            "::ffff:127.0.0.0/104",
            "10.0.0.0/8",
            "172.16.0.0/12",
            "192.168.0.0/16",
            "169.254.0.0/16",
            "fe80::/10",
        ] {
            assert!(
                LOCAL_NO_PROXY.split(',').any(|value| value == host),
                "{host} missing from LOCAL_NO_PROXY"
            );
        }
    }

    #[test]
    fn rejects_only_own_loopback_proxy_port() {
        for address in [
            "http://localhost:15721",
            "http://localhost.:15721",
            "http://127.0.0.2:15721",
            "http://[::1]:15721",
            "socks5://127.0.0.1:15721",
            "socks5h://127.1:15721",
            "socks5h://LOCALHOST.:15721",
            "https://[::ffff:127.0.0.1]:15721",
        ] {
            assert!(reject_self_proxy(address, 15721).is_err(), "{address}");
        }
        for (address, port) in [
            ("http://localhost", 80),
            ("https://localhost", 443),
            ("socks5://localhost", 1080),
            ("socks5h://127.0.0.1", 1080),
        ] {
            assert!(reject_self_proxy(address, port).is_err(), "{address}");
            assert!(reject_self_proxy(address, port + 1).is_ok(), "{address}");
        }
        assert!(reject_self_proxy("http://127.0.0.1:7890", 15721).is_ok());
        assert!(reject_self_proxy("http://192.168.1.2:15721", 15721).is_ok());
        assert!(reject_self_proxy("socks5h://example.invalid:15721", 15721).is_ok());
        assert!(reject_self_proxy("http://127.0.0.1:15721", 0).is_ok());
    }

    #[tokio::test]
    async fn proxy_fingerprint_tracks_persisted_settings() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::connect(&format!(
            "sqlite://{}",
            directory.path().join("network.db").display()
        ))
        .await
        .unwrap();
        let baseline = proxy_fingerprint(&custom_settings("http://127.0.0.1:7890".into()));

        store
            .set_proxy_settings(crate::store::ProxySettingsInput {
                mode: ProxyMode::Custom,
                address: "http://127.0.0.1:7890".into(),
                auth_enabled: false,
                username: String::new(),
                password: None,
            })
            .await
            .unwrap();
        let settings = store.proxy_settings_secret().await.unwrap();
        assert_eq!(baseline, proxy_fingerprint(&settings));
        let changed = proxy_fingerprint(&custom_settings("socks5h://127.0.0.1:7890".into()));
        assert_ne!(baseline, changed);
    }

    #[tokio::test]
    async fn custom_proxy_bypasses_loopback_destinations() {
        let proxy_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy_address = proxy_listener.local_addr().unwrap();
        let target_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target_address = target_listener.local_addr().unwrap();
        let hosts = ["127.0.0.1", "localhost", "localhost."];
        let target = tokio::spawn(async move {
            for _ in hosts {
                let (mut socket, _) = target_listener.accept().await.unwrap();
                let mut request = [0_u8; 1024];
                let _ = socket.read(&mut request).await.unwrap();
                socket
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                    )
                    .await
                    .unwrap();
            }
        });
        let settings = custom_settings(format!("http://{proxy_address}"));
        let client = reqwest::Client::builder()
            .proxy(custom_proxy(&settings).unwrap())
            .resolve("localhost", target_address)
            .resolve("localhost.", target_address)
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap();

        for host in hosts {
            let body = client
                .get(format!("http://{host}:{}", target_address.port()))
                .send()
                .await
                .unwrap()
                .text()
                .await
                .unwrap();
            assert_eq!(body, "ok");
        }
        target.await.unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(50), proxy_listener.accept())
                .await
                .is_err(),
            "loopback destination unexpectedly reached the configured proxy"
        );
    }
}
