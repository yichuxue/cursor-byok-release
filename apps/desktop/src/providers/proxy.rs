//! Dynamic OS and environment proxy detection for outbound provider HTTP clients.
//!
//! Reads proxy environment variables (`HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY`,
//! `NO_PROXY`) with OS system-proxy fallback (macOS `SystemConfiguration`,
//! Windows `WinINET` registry) and always bypasses loopback, RFC1918 private
//! networks, and link-local addresses.

use std::{
    collections::{BTreeMap, HashSet},
    net::{Ipv4Addr, Ipv6Addr},
};

use url::{Host, Url};

/// Standard local, RFC1918 private, and link-local bypass rules always merged
/// into `NO_PROXY` for proxied clients.
const LOCAL_NO_PROXY_ENTRIES: [&str; 12] = [
    "localhost",
    ".localhost",
    "127.0.0.1",
    "::1",
    "0.0.0.0",
    "::",
    "10.0.0.0/8",
    "172.16.0.0/12",
    "192.168.0.0/16",
    "169.254.0.0/16",
    "fe80::/10",
    "fc00::/7",
];

/// Snapshot of active outbound proxy settings used to detect mid-session changes
/// (such as toggling Clash or a system VPN).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct ProxySnapshot {
    pub(super) http: Option<String>,
    pub(super) https: Option<String>,
    pub(super) all: Option<String>,
    pub(super) no_proxy: Vec<String>,
}

impl ProxySnapshot {
    /// Detects current proxy settings from process environment variables with
    /// OS system proxy settings as fallback.
    pub(super) fn detect() -> Self {
        let env: BTreeMap<String, String> = std::env::vars().collect();
        let env_snapshot = Self::from_env_map(&env);
        let os_snapshot = detect_os_proxy();
        env_snapshot.merge_fallback(os_snapshot)
    }

    pub(super) fn from_env_map(env: &BTreeMap<String, String>) -> Self {
        let read_proxy = |upper: &str, lower: &str, default_scheme: &str| {
            env.get(upper)
                .or_else(|| env.get(lower))
                .and_then(|raw| normalize_proxy_url(raw, default_scheme))
        };
        let mut no_proxy = Vec::new();
        for key in ["NO_PROXY", "no_proxy"] {
            if let Some(raw) = env.get(key) {
                extend_no_proxy_entries(&mut no_proxy, raw.split([',', ';']));
            }
        }
        Self {
            http: read_proxy("HTTP_PROXY", "http_proxy", "http"),
            https: read_proxy("HTTPS_PROXY", "https_proxy", "http"),
            all: read_proxy("ALL_PROXY", "all_proxy", "socks5h"),
            no_proxy,
        }
    }

    pub(super) fn merge_fallback(mut self, fallback: Self) -> Self {
        if self.http.is_none() {
            self.http = fallback.http;
        }
        if self.https.is_none() {
            self.https = fallback.https;
        }
        if self.all.is_none() {
            self.all = fallback.all;
        }
        extend_no_proxy_entries(
            &mut self.no_proxy,
            fallback.no_proxy.iter().map(String::as_str),
        );
        self
    }

    /// Combines user/OS bypass rules with RFC1918 + loopback + link-local rules.
    pub(super) fn merged_no_proxy_string(&self) -> String {
        let mut entries = Vec::with_capacity(self.no_proxy.len() + LOCAL_NO_PROXY_ENTRIES.len());
        extend_no_proxy_entries(&mut entries, LOCAL_NO_PROXY_ENTRIES);
        extend_no_proxy_entries(&mut entries, self.no_proxy.iter().map(String::as_str));
        entries.join(",")
    }

    /// Attaches detected proxies and RFC1918/loopback `no_proxy` rules to a
    /// `reqwest::ClientBuilder` that has already cleared reqwest's static proxy cache.
    pub(super) fn apply_to_builder(
        &self,
        mut builder: reqwest::ClientBuilder,
    ) -> reqwest::ClientBuilder {
        let no_proxy = reqwest::NoProxy::from_string(&self.merged_no_proxy_string());
        if let Some(url) = &self.http {
            match reqwest::Proxy::http(url) {
                Ok(proxy) => builder = builder.proxy(proxy.no_proxy(no_proxy.clone())),
                Err(error) => tracing::warn!(%error, proxy = %url, "ignoring invalid HTTP proxy"),
            }
        }
        if let Some(url) = &self.https {
            match reqwest::Proxy::https(url) {
                Ok(proxy) => builder = builder.proxy(proxy.no_proxy(no_proxy.clone())),
                Err(error) => tracing::warn!(%error, proxy = %url, "ignoring invalid HTTPS proxy"),
            }
        }
        if let Some(url) = &self.all {
            match reqwest::Proxy::all(url) {
                Ok(proxy) => builder = builder.proxy(proxy.no_proxy(no_proxy)),
                Err(error) => tracing::warn!(%error, proxy = %url, "ignoring invalid ALL proxy"),
            }
        }
        builder
    }
}

/// Whether `url` targets loopback, RFC1918 private networks, or link-local
/// addresses that must bypass outbound proxies directly.
pub(super) fn is_local_bypass_host(url: &Url) -> bool {
    match url.host() {
        Some(Host::Domain(domain)) => {
            let trimmed = domain.trim_end_matches('.');
            trimmed.eq_ignore_ascii_case("localhost")
                || trimmed.to_ascii_lowercase().ends_with(".localhost")
        }
        Some(Host::Ipv4(ip)) => is_local_ipv4(ip),
        Some(Host::Ipv6(ip)) => is_local_ipv6(ip),
        None => false,
    }
}

const fn is_local_ipv4(ip: Ipv4Addr) -> bool {
    ip.is_loopback() || ip.is_private() || ip.is_link_local() || ip.is_unspecified()
}

fn is_local_ipv6(ip: Ipv6Addr) -> bool {
    if ip.is_loopback() || ip.is_unspecified() {
        return true;
    }
    let first = ip.segments()[0];
    // Link-local fe80::/10 or unique local fc00::/7.
    if (first & 0xffc0) == 0xfe80 || (first & 0xfe00) == 0xfc00 {
        return true;
    }
    ip.to_ipv4_mapped().is_some_and(is_local_ipv4)
}

fn normalize_proxy_url(raw: &str, default_scheme: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let candidate = if trimmed.contains("://") {
        trimmed.to_owned()
    } else {
        format!("{default_scheme}://{trimmed}")
    };
    let parsed = Url::parse(&candidate).ok()?;
    match parsed.scheme().to_ascii_lowercase().as_str() {
        "http" | "https" | "socks5" | "socks5h" | "socks4" | "socks4a" => {}
        "socks" => {
            // Rewrite bare `socks://` to `socks5h://` so reqwest resolves DNS remotely.
            let rest = candidate.split_once("://")?.1;
            let rewritten = format!("socks5h://{rest}");
            let parsed = Url::parse(&rewritten).ok()?;
            return parsed
                .host_str()
                .filter(|host| !host.is_empty())
                .map(|_| rewritten);
        }
        _ => return None,
    }
    parsed
        .host_str()
        .filter(|host| !host.is_empty())
        .map(|_| candidate)
}

#[cfg(target_os = "macos")]
fn bracket_host(host: &str) -> String {
    let bare = host.trim().trim_start_matches('[').trim_end_matches(']');
    if bare.contains(':') {
        format!("[{bare}]")
    } else {
        bare.to_owned()
    }
}

fn extend_no_proxy_entries<'a>(target: &mut Vec<String>, items: impl IntoIterator<Item = &'a str>) {
    let mut seen: HashSet<String> = target
        .iter()
        .map(|entry| entry.to_ascii_lowercase())
        .collect();
    for raw in items {
        let entry = normalize_no_proxy_entry(raw.trim());
        if entry.is_empty() {
            continue;
        }
        if seen.insert(entry.to_ascii_lowercase()) {
            target.push(entry);
        }
    }
}

fn normalize_no_proxy_entry(entry: &str) -> String {
    if let Some(rest) = entry.strip_prefix("*.") {
        format!(".{rest}")
    } else if let Some(rest) = entry.strip_prefix('*')
        && !rest.is_empty()
        && !rest.starts_with('.')
    {
        format!(".{rest}")
    } else {
        entry.to_owned()
    }
}

fn detect_os_proxy() -> ProxySnapshot {
    #[cfg(target_os = "macos")]
    {
        detect_macos_proxy()
    }
    #[cfg(target_os = "windows")]
    {
        detect_windows_proxy()
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        ProxySnapshot::default()
    }
}

#[cfg(target_os = "macos")]
fn detect_macos_proxy() -> ProxySnapshot {
    use system_configuration::{
        core_foundation::{
            array::CFArray,
            base::{CFType, TCFType as _},
            dictionary::CFDictionary,
            number::CFNumber,
            string::CFString,
        },
        dynamic_store::SCDynamicStoreBuilder,
    };

    fn cf_enabled(dict: &CFDictionary<CFString, CFType>, key: &str) -> bool {
        let cf_key = CFString::new(key);
        dict.find(&cf_key)
            .and_then(|value| value.downcast::<CFNumber>())
            .and_then(|number| number.to_i64())
            .is_some_and(|flag| flag != 0)
    }

    fn cf_string(dict: &CFDictionary<CFString, CFType>, key: &str) -> Option<String> {
        let cf_key = CFString::new(key);
        dict.find(&cf_key)
            .and_then(|value| value.downcast::<CFString>())
            .map(|value| value.to_string().trim().to_owned())
            .filter(|value| !value.is_empty())
    }

    fn cf_port(dict: &CFDictionary<CFString, CFType>, key: &str) -> Option<u16> {
        let cf_key = CFString::new(key);
        dict.find(&cf_key)
            .and_then(|value| value.downcast::<CFNumber>())
            .and_then(|number| number.to_i64())
            .and_then(|port| u16::try_from(port).ok())
            .filter(|port| *port > 0)
    }

    let Some(store) = SCDynamicStoreBuilder::new("cursor-byok-provider-proxy").build() else {
        return ProxySnapshot::default();
    };
    let Some(dict) = store.get_proxies() else {
        return ProxySnapshot::default();
    };

    let endpoint = |enable_key: &str, host_key: &str, port_key: &str, scheme: &str| {
        if !cf_enabled(&dict, enable_key) {
            return None;
        }
        let host = cf_string(&dict, host_key)?;
        let port = cf_port(&dict, port_key)?;
        normalize_proxy_url(
            &format!("{scheme}://{}:{port}", bracket_host(&host)),
            scheme,
        )
    };

    let mut no_proxy = Vec::new();
    let exceptions_key = CFString::new("ExceptionsList");
    if let Some(items) = dict
        .find(&exceptions_key)
        .and_then(|value| value.downcast::<CFArray>())
    {
        for raw_ptr in items.iter() {
            if raw_ptr.is_null() {
                continue;
            }
            // SAFETY: `raw_ptr` is a non-null CoreFoundation object pointer owned by
            // `items` (`CFArray` from `SCDynamicStoreCopyProxies`); `wrap_under_get_rule`
            // retains it for the duration of the temporary `CFType`.
            let item = unsafe { CFType::wrap_under_get_rule(*raw_ptr) };
            if let Some(entry) = item.downcast::<CFString>() {
                let text = entry.to_string();
                extend_no_proxy_entries(&mut no_proxy, [text.as_str()]);
            }
        }
    }

    ProxySnapshot {
        http: endpoint("HTTPEnable", "HTTPProxy", "HTTPPort", "http"),
        https: endpoint("HTTPSEnable", "HTTPSProxy", "HTTPSPort", "http"),
        all: endpoint("SOCKSEnable", "SOCKSProxy", "SOCKSPort", "socks5h"),
        no_proxy,
    }
}

#[cfg(any(test, target_os = "windows"))]
fn parse_windows_proxy_values(server: Option<&str>, override_list: Option<&str>) -> ProxySnapshot {
    let mut snapshot = ProxySnapshot::default();
    if let Some(raw_server) = server.map(str::trim).filter(|value| !value.is_empty()) {
        if raw_server.contains('=') {
            for part in raw_server.split(';') {
                let Some((proto, addr)) = part.trim().split_once('=') else {
                    continue;
                };
                match proto.trim().to_ascii_lowercase().as_str() {
                    "http" => snapshot.http = normalize_proxy_url(addr, "http"),
                    "https" => snapshot.https = normalize_proxy_url(addr, "http"),
                    "socks" => snapshot.all = normalize_proxy_url(addr, "socks5h"),
                    _ => {}
                }
            }
        } else if let Some(proxy) = normalize_proxy_url(raw_server, "http") {
            snapshot.http = Some(proxy.clone());
            snapshot.https = Some(proxy);
        }
    }
    if let Some(overrides) = override_list {
        let mut entries = Vec::new();
        for item in overrides.split([';', ',']) {
            let trimmed = item.trim();
            if trimmed.eq_ignore_ascii_case("<local>") {
                entries.extend(["localhost", "127.0.0.1", "::1"]);
            } else if !trimmed.is_empty() {
                entries.push(trimmed);
            }
        }
        extend_no_proxy_entries(&mut snapshot.no_proxy, entries);
    }
    snapshot
}

#[cfg(target_os = "windows")]
mod windows_proxy {
    use std::ptr;

    use windows_sys::Win32::{
        Foundation::ERROR_SUCCESS,
        System::Registry::{
            HKEY, HKEY_CURRENT_USER, KEY_READ, REG_DWORD, REG_EXPAND_SZ, REG_SZ, REG_VALUE_TYPE,
            RegCloseKey, RegOpenKeyExW, RegQueryValueExW,
        },
    };

    use super::{ProxySnapshot, parse_windows_proxy_values};

    const SUBKEY: *const u16 =
        windows_sys::w!("Software\\Microsoft\\Windows\\CurrentVersion\\Internet Settings");

    struct RegHandle(HKEY);
    impl Drop for RegHandle {
        fn drop(&mut self) {
            // SAFETY: `self.0` was opened by `RegOpenKeyExW` and is closed once here.
            unsafe {
                RegCloseKey(self.0);
            }
        }
    }

    fn wide_name(name: &str) -> Vec<u16> {
        name.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn query_u32(key: HKEY, name: &str) -> Option<u32> {
        let wide = wide_name(name);
        let mut kind: REG_VALUE_TYPE = 0;
        let mut value: u32 = 0;
        let mut len: u32 = u32::try_from(std::mem::size_of::<u32>()).ok()?;
        // SAFETY: `key` is a live registry handle, `wide` is NUL-terminated UTF-16, and
        // `value` has `len` writable bytes.
        let status = unsafe {
            RegQueryValueExW(
                key,
                wide.as_ptr(),
                ptr::null_mut(),
                &raw mut kind,
                (&raw mut value).cast::<u8>(),
                &raw mut len,
            )
        };
        (status == ERROR_SUCCESS && kind == REG_DWORD).then_some(value)
    }

    fn query_string(key: HKEY, name: &str) -> Option<String> {
        let wide = wide_name(name);
        let mut kind: REG_VALUE_TYPE = 0;
        let mut byte_len: u32 = 0;
        // SAFETY: querying with a null data buffer retrieves the required byte length.
        let status = unsafe {
            RegQueryValueExW(
                key,
                wide.as_ptr(),
                ptr::null_mut(),
                &raw mut kind,
                ptr::null_mut(),
                &raw mut byte_len,
            )
        };
        if status != ERROR_SUCCESS || !matches!(kind, REG_SZ | REG_EXPAND_SZ) || byte_len == 0 {
            return None;
        }
        let words = usize::try_from(byte_len).ok()?.div_ceil(2);
        let mut buffer = vec![0_u16; words];
        // SAFETY: `buffer` holds at least `byte_len` writable bytes for `RegQueryValueExW`.
        let status = unsafe {
            RegQueryValueExW(
                key,
                wide.as_ptr(),
                ptr::null_mut(),
                &raw mut kind,
                buffer.as_mut_ptr().cast::<u8>(),
                &raw mut byte_len,
            )
        };
        if status != ERROR_SUCCESS {
            return None;
        }
        let valid_words = (usize::try_from(byte_len).ok()? / 2).min(buffer.len());
        let slice = &buffer[..valid_words];
        let trimmed = slice.strip_suffix(&[0]).unwrap_or(slice);
        Some(String::from_utf16_lossy(trimmed))
    }

    pub(super) fn detect() -> ProxySnapshot {
        let mut raw_key: HKEY = ptr::null_mut();
        // SAFETY: `SUBKEY` is a static NUL-terminated UTF-16 string and `raw_key` receives the handle.
        let status =
            unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, SUBKEY, 0, KEY_READ, &raw mut raw_key) };
        if status != ERROR_SUCCESS || raw_key.is_null() {
            return ProxySnapshot::default();
        }
        let handle = RegHandle(raw_key);
        if query_u32(handle.0, "ProxyEnable").unwrap_or(0) == 0 {
            return ProxySnapshot::default();
        }
        let server = query_string(handle.0, "ProxyServer");
        let override_list = query_string(handle.0, "ProxyOverride");
        parse_windows_proxy_values(server.as_deref(), override_list.as_deref())
    }
}

#[cfg(target_os = "windows")]
fn detect_windows_proxy() -> ProxySnapshot {
    windows_proxy::detect()
}

#[cfg(test)]
mod tests {
    use super::{
        ProxySnapshot, is_local_bypass_host, normalize_no_proxy_entry, normalize_proxy_url,
        parse_windows_proxy_values,
    };
    use std::collections::BTreeMap;
    use url::Url;

    #[test]
    fn bypasses_loopback_rfc1918_and_link_local_hosts() {
        for local in [
            "http://localhost:8080",
            "http://api.localhost:3000",
            "http://127.0.0.1:3425",
            "http://[::1]:3425",
            "http://10.0.0.5:8000",
            "http://172.16.1.2:8000",
            "http://172.31.255.1:8000",
            "http://192.168.1.50:11434",
            "http://169.254.1.2:80",
            "http://[fe80::1]:8080",
            "http://[fd12:3456::1]:8080",
        ] {
            let url = Url::parse(local).expect("valid local url");
            assert!(
                is_local_bypass_host(&url),
                "expected local/RFC1918 bypass for {local}"
            );
        }

        for remote in [
            "https://api.openai.com/v1",
            "https://api.anthropic.com",
            "https://1.1.1.1/v1",
            "https://172.32.0.1/v1",
            "https://192.169.0.1/v1",
        ] {
            let url = Url::parse(remote).expect("valid remote url");
            assert!(
                !is_local_bypass_host(&url),
                "expected proxied routing for {remote}"
            );
        }
    }

    #[test]
    fn keeps_local_bypass_boundaries_separate_from_adjacent_hosts() {
        for local in [
            "http://LOCALHOST.",
            "http://service.localhost.",
            "http://0.0.0.0",
            "http://10.0.0.0",
            "http://10.255.255.255",
            "http://172.16.0.0",
            "http://172.31.255.255",
            "http://192.168.0.0",
            "http://192.168.255.255",
            "http://169.254.0.0",
            "http://169.254.255.255",
            "http://[::]",
            "http://[::ffff:127.0.0.1]",
            "http://[::ffff:10.255.255.255]",
            "http://[fe80::]",
            "http://[febf:ffff:ffff:ffff:ffff:ffff:ffff:ffff]",
            "http://[fc00::]",
            "http://[fdff:ffff:ffff:ffff:ffff:ffff:ffff:ffff]",
        ] {
            let url = Url::parse(local).expect("valid local boundary url");
            assert!(
                is_local_bypass_host(&url),
                "expected local boundary to bypass for {local}"
            );
        }

        for remote in [
            "http://localhost.example",
            "http://9.255.255.255",
            "http://11.0.0.0",
            "http://172.15.255.255",
            "http://172.32.0.0",
            "http://192.167.255.255",
            "http://192.169.0.0",
            "http://169.253.255.255",
            "http://169.255.0.0",
            "http://[::ffff:8.8.8.8]",
            "http://[fe7f:ffff:ffff:ffff:ffff:ffff:ffff:ffff]",
            "http://[fec0::]",
            "http://[fbff:ffff:ffff:ffff:ffff:ffff:ffff:ffff]",
            "http://[fe00::]",
        ] {
            let url = Url::parse(remote).expect("valid remote boundary url");
            assert!(
                !is_local_bypass_host(&url),
                "expected adjacent host to use proxy for {remote}"
            );
        }
    }

    #[test]
    fn normalizes_proxy_urls_at_port_and_ipv6_boundaries() {
        assert_eq!(
            normalize_proxy_url(" 127.0.0.1:1 ", "http"),
            Some("http://127.0.0.1:1".to_owned())
        );
        assert_eq!(
            normalize_proxy_url("https://proxy.example:65535", "http"),
            Some("https://proxy.example:65535".to_owned())
        );
        assert_eq!(
            normalize_proxy_url("[::1]:7890", "http"),
            Some("http://[::1]:7890".to_owned())
        );
        assert_eq!(
            normalize_proxy_url("http://proxy.example:65536", "http"),
            None
        );
        assert_eq!(normalize_proxy_url("http://:8080", "http"), None);
    }

    #[test]
    fn normalizes_no_proxy_wildcards_and_deduplicates_entries() {
        assert_eq!(normalize_no_proxy_entry("*.example.com"), ".example.com");
        assert_eq!(normalize_no_proxy_entry("*example.com"), ".example.com");
        assert_eq!(normalize_no_proxy_entry("example.com"), "example.com");
        assert_eq!(normalize_no_proxy_entry("*"), "*");

        let env = BTreeMap::from([
            (
                "NO_PROXY".to_owned(),
                " *.Example.com, internal.test:8080 ; ; LOCALHOST ".to_owned(),
            ),
            (
                "no_proxy".to_owned(),
                "*.example.COM,INTERNAL.TEST:8080".to_owned(),
            ),
        ]);
        let snapshot = ProxySnapshot::from_env_map(&env);
        assert_eq!(
            snapshot.no_proxy,
            vec![
                ".Example.com".to_owned(),
                "internal.test:8080".to_owned(),
                "LOCALHOST".to_owned(),
            ]
        );

        let empty = ProxySnapshot::from_env_map(&BTreeMap::from([(
            "NO_PROXY".to_owned(),
            " , ; ".to_owned(),
        )]));
        assert_eq!(empty.no_proxy.len(), 0);

        let merged = snapshot.merged_no_proxy_string();
        assert_eq!(
            merged
                .split(',')
                .filter(|entry| entry.eq_ignore_ascii_case("localhost"))
                .count(),
            1
        );
        assert!(merged.contains(".Example.com"));
        assert!(merged.contains("internal.test:8080"));
    }

    #[test]
    fn parses_env_and_windows_proxy_formats_and_merges_rfc1918_no_proxy() {
        let env = BTreeMap::from([
            ("HTTPS_PROXY".to_owned(), "127.0.0.1:7890".to_owned()),
            ("all_proxy".to_owned(), "socks://127.0.0.1:7891".to_owned()),
            (
                "NO_PROXY".to_owned(),
                "*.corp.local, internal.test".to_owned(),
            ),
        ]);
        let snapshot = ProxySnapshot::from_env_map(&env);
        assert_eq!(snapshot.https.as_deref(), Some("http://127.0.0.1:7890"));
        assert_eq!(snapshot.all.as_deref(), Some("socks5h://127.0.0.1:7891"));
        let merged = snapshot.merged_no_proxy_string();
        assert!(merged.contains("10.0.0.0/8"), "missing 10/8 in {merged}");
        assert!(
            merged.contains("172.16.0.0/12"),
            "missing 172.16/12 in {merged}"
        );
        assert!(
            merged.contains("192.168.0.0/16"),
            "missing 192.168/16 in {merged}"
        );
        assert!(
            merged.contains(".corp.local"),
            "missing normalized wildcard entry in {merged}"
        );

        let win = parse_windows_proxy_values(
            Some("http=127.0.0.1:7890;https=127.0.0.1:7890;socks=127.0.0.1:7891"),
            Some("*.lan;<local>"),
        );
        assert_eq!(win.http.as_deref(), Some("http://127.0.0.1:7890"));
        assert_eq!(win.https.as_deref(), Some("http://127.0.0.1:7890"));
        assert_eq!(win.all.as_deref(), Some("socks5h://127.0.0.1:7891"));
        assert!(
            win.no_proxy.iter().any(|entry| entry == ".lan"),
            "expected .lan in {:?}",
            win.no_proxy
        );
        assert!(
            normalize_proxy_url("ftp://127.0.0.1:21", "http").is_none(),
            "unsupported scheme must be ignored"
        );
    }
}
