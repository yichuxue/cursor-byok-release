//! Resolves outbound proxy routes and dials CONNECT tunnels for the local MITM proxy.
use std::{
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    time::Duration,
};

use base64::{engine::general_purpose::STANDARD, Engine};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
};

use crate::{store::Store, Error, Result};

const OUTBOUND_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_CONNECT_RESPONSE_BYTES: usize = 16 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ProxyAuth {
    pub username: String,
    pub password: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum OutboundRoute {
    Direct,
    Http {
        host: String,
        port: u16,
        auth: Option<ProxyAuth>,
    },
    Socks5 {
        host: String,
        port: u16,
        remote_dns: bool,
        auth: Option<ProxyAuth>,
    },
}

pub(super) fn is_loopback_host(host: &str) -> bool {
    let host = strip_brackets(host).trim_end_matches('.');
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    match host.parse::<IpAddr>() {
        Ok(IpAddr::V4(ip)) => ip.is_loopback(),
        Ok(IpAddr::V6(ip)) => {
            ip.is_loopback() || ip.to_ipv4_mapped().is_some_and(|ipv4| ipv4.is_loopback())
        }
        Err(_) => false,
    }
}

pub(super) fn is_local_bypass_host(host: &str) -> bool {
    if is_loopback_host(host) {
        return true;
    }
    let host = strip_brackets(host).trim_end_matches('.');
    match host.parse::<IpAddr>() {
        Ok(IpAddr::V4(ip)) => ip.is_private() || ip.is_link_local(),
        Ok(IpAddr::V6(ip)) => {
            is_ipv6_link_local(ip)
                || ip
                    .to_ipv4_mapped()
                    .is_some_and(|ipv4| ipv4.is_private() || ipv4.is_link_local())
        }
        Err(_) => false,
    }
}

fn is_ipv6_link_local(ip: Ipv6Addr) -> bool {
    (ip.segments()[0] & 0xffc0) == 0xfe80
}

fn strip_brackets(host: &str) -> &str {
    host.strip_prefix('[')
        .and_then(|value| value.strip_suffix(']'))
        .unwrap_or(host)
}

fn format_host_port(host: &str, port: u16) -> String {
    let bare = strip_brackets(host);
    if bare.contains(':') {
        format!("[{bare}]:{port}")
    } else {
        format!("{bare}:{port}")
    }
}

fn points_to_self(host: &str, port: u16, self_proxy_port: u16) -> bool {
    self_proxy_port != 0 && port == self_proxy_port && is_loopback_host(host)
}

pub(super) async fn resolve_outbound_route(
    store: &Store,
    target_host: &str,
    target_port: u16,
    self_proxy_port: u16,
) -> Result<OutboundRoute> {
    if points_to_self(target_host, target_port, self_proxy_port) {
        return Err(Error::Config(
            "refusing to tunnel back into the Cursor BYOK local proxy".into(),
        ));
    }
    if is_local_bypass_host(target_host) {
        return Ok(OutboundRoute::Direct);
    }

    let settings = store.proxy_settings_secret().await?;
    if settings.mode.is_custom() {
        let auth = settings.auth_enabled.then(|| ProxyAuth {
            username: settings.username.clone(),
            password: settings.password.clone(),
        });
        let route = parse_proxy_url(&settings.address, auth)?;
        if route.points_to_self(self_proxy_port) {
            return Err(Error::Config(
                "proxy address cannot point to the Cursor BYOK local proxy".into(),
            ));
        }
        return Ok(route);
    }

    Ok(resolve_system_proxy(
        target_host,
        target_port,
        self_proxy_port,
    ))
}

impl OutboundRoute {
    fn points_to_self(&self, self_proxy_port: u16) -> bool {
        match self {
            Self::Direct => false,
            Self::Http { host, port, .. } | Self::Socks5 { host, port, .. } => {
                points_to_self(host, *port, self_proxy_port)
            }
        }
    }
}

fn parse_proxy_url(raw: &str, explicit_auth: Option<ProxyAuth>) -> Result<OutboundRoute> {
    let url = url::Url::parse(raw.trim())
        .map_err(|error| Error::Config(format!("invalid proxy address: {error}")))?;
    let host = url
        .host_str()
        .map(strip_brackets)
        .filter(|host| !host.is_empty())
        .ok_or_else(|| Error::Config("invalid proxy host".into()))?
        .to_owned();
    let url_auth = (!url.username().is_empty() || url.password().is_some()).then(|| ProxyAuth {
        username: url.username().to_owned(),
        password: url.password().unwrap_or_default().to_owned(),
    });
    let auth = explicit_auth.or(url_auth);
    match url.scheme() {
        "http" => {
            let port = url.port_or_known_default().unwrap_or(80);
            Ok(OutboundRoute::Http { host, port, auth })
        }
        "socks5" => {
            let port = url.port().unwrap_or(1080);
            Ok(OutboundRoute::Socks5 {
                host,
                port,
                remote_dns: false,
                auth,
            })
        }
        "socks5h" => {
            let port = url.port().unwrap_or(1080);
            Ok(OutboundRoute::Socks5 {
                host,
                port,
                remote_dns: true,
                auth,
            })
        }
        scheme => Err(Error::Config(format!(
            "unsupported outbound tunnel proxy scheme: {scheme}"
        ))),
    }
}

fn resolve_system_proxy(
    target_host: &str,
    target_port: u16,
    self_proxy_port: u16,
) -> OutboundRoute {
    let no_proxy = std::env::var("NO_PROXY")
        .or_else(|_| std::env::var("no_proxy"))
        .unwrap_or_default();
    if !no_proxy.is_empty() && matches_no_proxy(target_host, target_port, &no_proxy) {
        return OutboundRoute::Direct;
    }

    for var in ["HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy"] {
        if let Ok(value) = std::env::var(var) {
            let trimmed = value.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Ok(route) = parse_proxy_url(trimmed, None) {
                if !route.points_to_self(self_proxy_port) {
                    return route;
                }
                tracing::warn!(
                    var,
                    "ignoring environment proxy pointing to Cursor BYOK local proxy"
                );
                return OutboundRoute::Direct;
            }
        }
    }

    #[cfg(target_os = "macos")]
    {
        if let Some(route) = macos::system_proxy(target_host, self_proxy_port) {
            return route;
        }
    }

    OutboundRoute::Direct
}

pub(super) fn matches_no_proxy(target_host: &str, target_port: u16, no_proxy: &str) -> bool {
    let host = strip_brackets(target_host)
        .trim_end_matches('.')
        .to_ascii_lowercase();
    let target_ip = host.parse::<IpAddr>().ok();
    for raw in no_proxy.split(',') {
        let entry = raw.trim();
        if entry.is_empty() {
            continue;
        }
        if entry == "*" {
            return true;
        }
        if let Some((net_str, prefix_str)) = entry.split_once('/') {
            if let (Some(ip), Ok(prefix)) = (target_ip, prefix_str.parse::<u8>()) {
                if cidr_contains(net_str, prefix, ip) {
                    return true;
                }
            }
            continue;
        }
        let (pattern_host, pattern_port) = split_host_port_pattern(entry);
        if let Some(port) = pattern_port {
            if port != target_port {
                continue;
            }
        }
        let pattern = strip_brackets(pattern_host)
            .trim_start_matches("*.")
            .trim_start_matches('.')
            .trim_end_matches('.')
            .to_ascii_lowercase();
        if pattern.is_empty() {
            continue;
        }
        if host == pattern || host.ends_with(&format!(".{pattern}")) {
            return true;
        }
    }
    false
}

fn split_host_port_pattern(entry: &str) -> (&str, Option<u16>) {
    if let Some(rest) = entry.strip_prefix('[') {
        if let Some((host, tail)) = rest.split_once(']') {
            let port = tail.strip_prefix(':').and_then(|p| p.parse::<u16>().ok());
            return (host, port);
        }
        return (entry, None);
    }
    if let Some((host, port_str)) = entry.rsplit_once(':') {
        if !host.contains(':') {
            if let Ok(port) = port_str.parse::<u16>() {
                return (host, Some(port));
            }
        }
    }
    (entry, None)
}

fn cidr_contains(network: &str, prefix: u8, target: IpAddr) -> bool {
    // Also support shorthand macOS forms like "169.254/16".
    let parsed_net = network.parse::<IpAddr>().ok().or_else(|| {
        let parts: Vec<&str> = network.split('.').collect();
        if (1..=3).contains(&parts.len()) {
            let mut octets = [0u8; 4];
            for (idx, part) in parts.iter().enumerate() {
                octets[idx] = part.parse::<u8>().ok()?;
            }
            Some(IpAddr::V4(Ipv4Addr::from(octets)))
        } else {
            None
        }
    });
    match (parsed_net, target) {
        (Some(IpAddr::V4(net)), IpAddr::V4(ip)) if prefix <= 32 => {
            let mask = if prefix == 0 {
                0
            } else {
                u32::MAX << (32 - prefix)
            };
            (u32::from(net) & mask) == (u32::from(ip) & mask)
        }
        (Some(IpAddr::V6(net)), IpAddr::V6(ip)) if prefix <= 128 => {
            let mask = if prefix == 0 {
                0
            } else {
                u128::MAX << (128 - prefix)
            };
            (u128::from(net) & mask) == (u128::from(ip) & mask)
        }
        _ => false,
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use system_configuration::core_foundation::array::CFArray;
    use system_configuration::core_foundation::base::{CFType, TCFType};
    use system_configuration::core_foundation::dictionary::CFDictionary;
    use system_configuration::core_foundation::number::CFNumber;
    use system_configuration::core_foundation::string::{CFString, CFStringRef};
    use system_configuration::dynamic_store::SCDynamicStoreBuilder;
    use system_configuration::sys::schema_definitions::{
        kSCPropNetProxiesExceptionsList, kSCPropNetProxiesExcludeSimpleHostnames,
        kSCPropNetProxiesHTTPSEnable, kSCPropNetProxiesHTTPSPort, kSCPropNetProxiesHTTPSProxy,
        kSCPropNetProxiesSOCKSEnable, kSCPropNetProxiesSOCKSPort, kSCPropNetProxiesSOCKSProxy,
    };

    use super::{matches_no_proxy, points_to_self, OutboundRoute};

    pub(super) fn system_proxy(target_host: &str, self_proxy_port: u16) -> Option<OutboundRoute> {
        let store = SCDynamicStoreBuilder::new("cursor-byok-tunnel").build()?;
        let proxies = store.get_proxies()?;
        unsafe {
            let exclude_simple = proxies
                .find(kSCPropNetProxiesExcludeSimpleHostnames)
                .and_then(|v| v.downcast::<CFNumber>())
                .and_then(|n| n.to_i32())
                .unwrap_or(0);
            if exclude_simple == 1 && !target_host.contains('.') && !target_host.contains(':') {
                return None;
            }
            if let Some(exceptions) = proxies
                .find(kSCPropNetProxiesExceptionsList)
                .and_then(|v| v.downcast::<CFArray>())
            {
                let mut joined = Vec::new();
                for item in exceptions.iter() {
                    let cf = CFType::wrap_under_get_rule(*item);
                    if let Some(text) = cf.downcast::<CFString>() {
                        joined.push(text.to_string());
                    }
                }
                if !joined.is_empty() && matches_no_proxy(target_host, 0, &joined.join(",")) {
                    return None;
                }
            }

            if let Some((host, port)) = read_proxy_entry(
                &proxies,
                kSCPropNetProxiesHTTPSEnable,
                kSCPropNetProxiesHTTPSProxy,
                kSCPropNetProxiesHTTPSPort,
            ) {
                if !points_to_self(&host, port, self_proxy_port) {
                    return Some(OutboundRoute::Http {
                        host,
                        port,
                        auth: None,
                    });
                }
                return None;
            }

            if let Some((host, port)) = read_proxy_entry(
                &proxies,
                kSCPropNetProxiesSOCKSEnable,
                kSCPropNetProxiesSOCKSProxy,
                kSCPropNetProxiesSOCKSPort,
            ) {
                if !points_to_self(&host, port, self_proxy_port) {
                    return Some(OutboundRoute::Socks5 {
                        host,
                        port,
                        remote_dns: true,
                        auth: None,
                    });
                }
                return None;
            }
        }
        None
    }

    fn read_proxy_entry(
        proxies: &CFDictionary<CFString, CFType>,
        enable_key: CFStringRef,
        host_key: CFStringRef,
        port_key: CFStringRef,
    ) -> Option<(String, u16)> {
        let enabled = proxies
            .find(enable_key)
            .and_then(|flag| flag.downcast::<CFNumber>())
            .and_then(|flag| flag.to_i32())
            .unwrap_or(0);
        if enabled != 1 {
            return None;
        }
        let host = proxies
            .find(host_key)
            .and_then(|host| host.downcast::<CFString>())
            .map(|host| host.to_string())
            .filter(|host| !host.is_empty())?;
        let port = proxies
            .find(port_key)
            .and_then(|port| port.downcast::<CFNumber>())
            .and_then(|port| port.to_i32())
            .and_then(|port| u16::try_from(port).ok())
            .filter(|port| *port != 0)?;
        Some((host, port))
    }
}

pub(super) async fn connect_tunnel(
    route: OutboundRoute,
    target_host: &str,
    target_port: u16,
) -> Result<TcpStream> {
    tokio::time::timeout(
        OUTBOUND_CONNECT_TIMEOUT,
        connect_tunnel_inner(route, target_host, target_port),
    )
    .await
    .map_err(|_| Error::Config("outbound proxy tunnel connection timed out".into()))?
}

async fn connect_tunnel_inner(
    route: OutboundRoute,
    target_host: &str,
    target_port: u16,
) -> Result<TcpStream> {
    match route {
        OutboundRoute::Direct => {
            let stream = TcpStream::connect((strip_brackets(target_host), target_port)).await?;
            let _ = stream.set_nodelay(true);
            Ok(stream)
        }
        OutboundRoute::Http { host, port, auth } => {
            connect_via_http_proxy(&host, port, auth.as_ref(), target_host, target_port).await
        }
        OutboundRoute::Socks5 {
            host,
            port,
            remote_dns,
            auth,
        } => {
            connect_via_socks5_proxy(
                &host,
                port,
                remote_dns,
                auth.as_ref(),
                target_host,
                target_port,
            )
            .await
        }
    }
}

async fn connect_via_http_proxy(
    proxy_host: &str,
    proxy_port: u16,
    auth: Option<&ProxyAuth>,
    target_host: &str,
    target_port: u16,
) -> Result<TcpStream> {
    let mut stream = TcpStream::connect((proxy_host, proxy_port)).await?;
    let _ = stream.set_nodelay(true);
    let authority = format_host_port(target_host, target_port);
    let mut request = format!("CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n");
    if let Some(auth) = auth {
        let token = STANDARD.encode(format!("{}:{}", auth.username, auth.password));
        request.push_str(&format!("Proxy-Authorization: Basic {token}\r\n"));
    }
    request.push_str("\r\n");
    stream.write_all(request.as_bytes()).await?;
    stream.flush().await?;

    // Read headers strictly up to \r\n\r\n without consuming any post-CONNECT tunnel bytes.
    let mut header_buf = Vec::with_capacity(256);
    let mut byte = [0u8; 1];
    while !header_buf.ends_with(b"\r\n\r\n") {
        if header_buf.len() >= MAX_CONNECT_RESPONSE_BYTES {
            return Err(Error::Protocol(
                "upstream HTTP proxy CONNECT response headers too large".into(),
            ));
        }
        let read = stream.read(&mut byte).await?;
        if read == 0 {
            return Err(Error::Protocol(
                "upstream HTTP proxy closed connection during CONNECT".into(),
            ));
        }
        header_buf.push(byte[0]);
    }

    let status_line = std::str::from_utf8(&header_buf)
        .ok()
        .and_then(|text| text.lines().next())
        .unwrap_or_default();
    let status_code = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse::<u16>().ok());
    if !matches!(status_code, Some(200..=299)) {
        return Err(Error::Protocol(format!(
            "upstream HTTP proxy rejected CONNECT with status {status_code:?}"
        )));
    }
    Ok(stream)
}

async fn connect_via_socks5_proxy(
    proxy_host: &str,
    proxy_port: u16,
    remote_dns: bool,
    auth: Option<&ProxyAuth>,
    target_host: &str,
    target_port: u16,
) -> Result<TcpStream> {
    let mut stream = TcpStream::connect((proxy_host, proxy_port)).await?;
    let _ = stream.set_nodelay(true);

    // 1. Greeting
    let has_auth = auth.is_some();
    if has_auth {
        stream.write_all(&[0x05, 0x02, 0x00, 0x02]).await?;
    } else {
        stream.write_all(&[0x05, 0x01, 0x00]).await?;
    }
    stream.flush().await?;

    let mut method_reply = [0u8; 2];
    stream.read_exact(&mut method_reply).await?;
    if method_reply[0] != 0x05 {
        return Err(Error::Protocol("invalid SOCKS5 version".into()));
    }
    match method_reply[1] {
        0x00 => {}
        0x02 => {
            let auth = auth.ok_or_else(|| {
                Error::Protocol("SOCKS5 proxy requested authentication without credentials".into())
            })?;
            let user = auth.username.as_bytes();
            let pass = auth.password.as_bytes();
            if user.len() > 255 || pass.len() > 255 {
                return Err(Error::Config("SOCKS5 credentials exceed 255 bytes".into()));
            }
            let mut subneg = Vec::with_capacity(3 + user.len() + pass.len());
            subneg.push(0x01);
            subneg.push(user.len() as u8);
            subneg.extend_from_slice(user);
            subneg.push(pass.len() as u8);
            subneg.extend_from_slice(pass);
            stream.write_all(&subneg).await?;
            stream.flush().await?;

            let mut auth_reply = [0u8; 2];
            stream.read_exact(&mut auth_reply).await?;
            if auth_reply[1] != 0x00 {
                return Err(Error::Protocol("SOCKS5 proxy authentication failed".into()));
            }
        }
        other => {
            return Err(Error::Protocol(format!(
                "SOCKS5 proxy selected unsupported auth method {other:#x}"
            )));
        }
    }

    // 2. CONNECT request
    let bare_host = strip_brackets(target_host);
    let mut request = Vec::with_capacity(7 + bare_host.len());
    request.extend_from_slice(&[0x05, 0x01, 0x00]);
    if let Ok(ip) = bare_host.parse::<IpAddr>() {
        append_socks5_ip(&mut request, ip);
    } else if !remote_dns {
        match tokio::net::lookup_host((bare_host, target_port))
            .await
            .ok()
            .and_then(|mut iter| iter.next())
        {
            Some(SocketAddr::V4(addr)) => append_socks5_ip(&mut request, IpAddr::V4(*addr.ip())),
            Some(SocketAddr::V6(addr)) => append_socks5_ip(&mut request, IpAddr::V6(*addr.ip())),
            None => append_socks5_domain(&mut request, bare_host)?,
        }
    } else {
        append_socks5_domain(&mut request, bare_host)?;
    }
    request.extend_from_slice(&target_port.to_be_bytes());
    stream.write_all(&request).await?;
    stream.flush().await?;

    // 3. Reply
    let mut header = [0u8; 4];
    stream.read_exact(&mut header).await?;
    if header[0] != 0x05 || header[1] != 0x00 {
        return Err(Error::Protocol(format!(
            "SOCKS5 CONNECT failed with reply code {:#x}",
            header[1]
        )));
    }
    let addr_len = match header[3] {
        0x01 => 4,
        0x04 => 16,
        0x03 => {
            let mut len = [0u8; 1];
            stream.read_exact(&mut len).await?;
            usize::from(len[0])
        }
        atyp => {
            return Err(Error::Protocol(format!(
                "SOCKS5 reply returned unknown address type {atyp:#x}"
            )));
        }
    };
    let mut sink = vec![0u8; addr_len + 2];
    stream.read_exact(&mut sink).await?;
    Ok(stream)
}

fn append_socks5_ip(buf: &mut Vec<u8>, ip: IpAddr) {
    match ip {
        IpAddr::V4(v4) => {
            buf.push(0x01);
            buf.extend_from_slice(&v4.octets());
        }
        IpAddr::V6(v6) => {
            buf.push(0x04);
            buf.extend_from_slice(&v6.octets());
        }
    }
}

fn append_socks5_domain(buf: &mut Vec<u8>, domain: &str) -> Result<()> {
    let bytes = domain.as_bytes();
    if bytes.is_empty() || bytes.len() > 255 {
        return Err(Error::Protocol("invalid SOCKS5 target hostname".into()));
    }
    buf.push(0x03);
    buf.push(bytes.len() as u8);
    buf.extend_from_slice(bytes);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{ProxyMode, ProxySettingsInput};

    #[test]
    fn bypasses_loopback_and_private_hosts() {
        for host in [
            "localhost",
            "LOCALHOST.",
            "127.0.0.1",
            "127.0.0.2",
            "::1",
            "[::1]",
            "::ffff:127.0.0.1",
            "10.0.0.5",
            "172.16.1.2",
            "192.168.1.10",
            "169.254.1.2",
            "fe80::1",
        ] {
            assert!(is_local_bypass_host(host), "{host} should bypass proxy");
        }
        for host in ["api2.cursor.sh", "github.com", "8.8.8.8", "172.32.0.1"] {
            assert!(
                !is_local_bypass_host(host),
                "{host} should not bypass proxy"
            );
        }
    }

    #[test]
    fn no_proxy_matches_domains_ports_and_cidrs() {
        let list = "localhost, .corp.example, *.local, 10.0.0.0/8, 169.254/16, specific.test:8443";
        assert!(matches_no_proxy("localhost", 443, list));
        assert!(matches_no_proxy("api.corp.example", 443, list));
        assert!(matches_no_proxy("corp.example", 443, list));
        assert!(matches_no_proxy("printer.local", 443, list));
        assert!(matches_no_proxy("10.20.30.40", 443, list));
        assert!(matches_no_proxy("169.254.10.20", 443, list));
        assert!(matches_no_proxy("specific.test", 8443, list));
        assert!(!matches_no_proxy("specific.test", 443, list));
        assert!(!matches_no_proxy("evilcorp.example", 443, list));
        assert!(!matches_no_proxy("github.com", 443, list));
        assert!(matches_no_proxy("anything.example", 443, "*"));
    }

    #[tokio::test]
    async fn custom_proxy_route_bypasses_loopback_and_rejects_self_proxy() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::connect(&format!(
            "sqlite://{}",
            directory.path().join("outbound.db").display()
        ))
        .await
        .unwrap();
        store
            .set_proxy_settings(ProxySettingsInput {
                mode: ProxyMode::Custom,
                address: "http://127.0.0.1:7890".into(),
                auth_enabled: true,
                username: "alice".into(),
                password: Some("secret".into()),
            })
            .await
            .unwrap();

        assert_eq!(
            resolve_outbound_route(&store, "127.0.0.1", 9000, 15721)
                .await
                .unwrap(),
            OutboundRoute::Direct
        );
        assert_eq!(
            resolve_outbound_route(&store, "github.com", 443, 15721)
                .await
                .unwrap(),
            OutboundRoute::Http {
                host: "127.0.0.1".into(),
                port: 7890,
                auth: Some(ProxyAuth {
                    username: "alice".into(),
                    password: "secret".into(),
                }),
            }
        );
        assert!(resolve_outbound_route(&store, "github.com", 443, 7890)
            .await
            .is_err());
        assert!(resolve_outbound_route(&store, "127.0.0.1", 15721, 15721)
            .await
            .is_err());
    }
}
