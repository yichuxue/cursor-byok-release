//! Manages SSH RemoteForward + SetEnv entries and per-client remote Linux CA/profile setup for Cursor Remote-SSH.
use std::{
    collections::{HashMap, HashSet},
    fs::{self, OpenOptions},
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
    process::Stdio,
    sync::{LazyLock, Mutex},
    time::Duration,
};

use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;

use crate::{Error, Result};

const MANAGED_SSH_COMMENT: &str = "# cursor-byok-remote-proxy";
const LEGACY_SSH_COMMENT: &str = "# Cursor BYOK 远程代理";
const MANAGED_HOST_BLOCK_COMMENT: &str = "# cursor-byok-managed-host";
const MANAGED_ENV_KEY: &str = "LC_CURSOR_BYOK";
const PROBE_ENV_ARG: &str = "SetEnv=LC_CURSOR_BYOK_PROBE=1";
const PROFILE_START_MARKER: &str = "# >>> cursor-byok remote proxy >>>";
const PROFILE_END_MARKER: &str = "# <<< cursor-byok remote proxy <<<";
const TUNNEL_PORT_BASE: u32 = 20_000;
const TUNNEL_PORT_SPAN: u32 = 12_000;
const SSH_CONFIGURE_TIMEOUT: Duration = Duration::from_secs(20);
const SSH_REMOVE_TIMEOUT: Duration = Duration::from_secs(10);

static SSH_CONFIG_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ClientIdentity {
    pub client_id: String,
    pub tunnel_port: u16,
}

impl ClientIdentity {
    pub(super) fn from_ca_pem(ca_pem: &str) -> Result<Self> {
        let normalized = validate_and_normalize_ca_pem(ca_pem)?;
        let digest = Sha256::digest(normalized.as_bytes());
        let client_id = hex::encode(&digest[..6]);
        let raw = u32::from_be_bytes([digest[6], digest[7], digest[8], digest[9]]);
        let tunnel_port = (TUNNEL_PORT_BASE + (raw % TUNNEL_PORT_SPAN)) as u16;
        Ok(Self {
            client_id,
            tunnel_port,
        })
    }
}

fn is_lower_hex(value: &str, expected_len: usize) -> bool {
    value.len() == expected_len
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn validate_and_normalize_ca_pem(ca_pem: &str) -> Result<String> {
    let trimmed = ca_pem.trim();
    if !trimmed.starts_with("-----BEGIN CERTIFICATE-----")
        || !trimmed.ends_with("-----END CERTIFICATE-----")
        || trimmed.contains("__CURSOR_BYOK_CA_EOF__")
        || trimmed.bytes().any(|b| !b.is_ascii() || b == 0)
    {
        return Err(Error::Config("remote ssh proxy unavailable".into()));
    }
    Ok(trimmed.replace("\r\n", "\n"))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RemoteSshStatus {
    Unconfigured,
    Configured,
    Outdated,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct RemoteSshHost {
    pub alias: String,
    pub hostname: Option<String>,
    pub forwarded_port: Option<u16>,
    pub status: RemoteSshStatus,
    pub cursor_used: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct RemoteSshRemoveResult {
    pub alias: String,
    pub remote_cleaned: bool,
}

fn ssh_config_path() -> Result<PathBuf> {
    let home = dirs::home_dir()
        .ok_or_else(|| Error::Config("cannot resolve user home directory".into()))?;
    Ok(home.join(".ssh").join("config"))
}

fn insert_cursor_host(hosts: &mut HashSet<String>, raw: &str) {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return;
    }
    hosts.insert(trimmed.to_owned());

    let no_scheme = trimmed
        .strip_prefix("ssh://")
        .or_else(|| trimmed.strip_prefix("SSH://"))
        .unwrap_or(trimmed);
    let authority = no_scheme.split('/').next().unwrap_or(no_scheme);
    let host_port = authority
        .rsplit_once('@')
        .map(|(_, host)| host)
        .unwrap_or(authority)
        .trim();
    if !host_port.is_empty() {
        hosts.insert(host_port.to_owned());
    }
    let stripped = if let Some(rest) = host_port.strip_prefix('[') {
        rest.split_once(']').map(|(inner, _)| inner).unwrap_or(rest)
    } else if let Some((host, port)) = host_port.rsplit_once(':') {
        if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) {
            host
        } else {
            host_port
        }
    } else {
        host_port
    };
    let stripped = stripped.trim();
    if !stripped.is_empty() {
        hosts.insert(stripped.to_owned());
    }
}

fn cursor_ssh_hosts_in(cursor_root: &Path) -> HashSet<String> {
    let mut hosts = HashSet::new();

    if let Ok(text) = fs::read_to_string(cursor_root.join("molten/ssh-hosts.json")) {
        let cleaned = text.trim_start_matches('\u{FEFF}');
        if let Ok(Value::Array(items)) = serde_json::from_str::<Value>(cleaned) {
            for item in items {
                if let Some(host) = item.get("host").and_then(Value::as_str) {
                    insert_cursor_host(&mut hosts, host);
                }
            }
        }
    }

    if let Ok(text) = fs::read_to_string(cursor_root.join("User/settings.json")) {
        if let Ok(Value::Object(map)) = json5::from_str::<Value>(&text) {
            if let Some(Value::Object(platforms)) = map.get("remote.SSH.remotePlatform") {
                for alias in platforms.keys() {
                    insert_cursor_host(&mut hosts, alias);
                }
            }
        }
    }

    hosts
}

fn cursor_ssh_hosts() -> HashSet<String> {
    let Some(home) = dirs::home_dir() else {
        return HashSet::new();
    };
    let Ok(root) = super::settings::cursor_user_root(&home) else {
        return HashSet::new();
    };
    cursor_ssh_hosts_in(&root)
}

fn status_rank(status: RemoteSshStatus) -> u8 {
    match status {
        RemoteSshStatus::Outdated => 0,
        RemoteSshStatus::Configured => 1,
        RemoteSshStatus::Unconfigured => 2,
    }
}

fn sort_hosts(hosts: &mut [RemoteSshHost]) {
    hosts.sort_by_key(|host| (status_rank(host.status), !host.cursor_used));
}

pub(super) fn list_hosts(
    expected_port: Option<u16>,
    expected_client: Option<&ClientIdentity>,
) -> Result<Vec<RemoteSshHost>> {
    let path = ssh_config_path()?;
    let cursor_hosts = cursor_ssh_hosts();
    let _guard = SSH_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    list_hosts_with_cursor_set(&path, expected_port, expected_client, &cursor_hosts)
}

fn list_hosts_with_cursor_set(
    path: &Path,
    expected_port: Option<u16>,
    expected_client: Option<&ClientIdentity>,
    cursor_hosts: &HashSet<String>,
) -> Result<Vec<RemoteSshHost>> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    let mut hosts = parse_hosts(&text, expected_port, expected_client, cursor_hosts);
    sort_hosts(&mut hosts);
    Ok(hosts)
}

pub(super) async fn configure_host(
    alias: &str,
    proxy_port: u16,
    ca_pem: &str,
    account_hash: Option<&str>,
) -> Result<RemoteSshHost> {
    let alias = validate_alias(alias)?.to_owned();
    if proxy_port == 0 {
        return Err(Error::Config("remote ssh proxy unavailable".into()));
    }
    let client = ClientIdentity::from_ca_pem(ca_pem)?;
    let path = ssh_config_path()?;

    // Validate host exists and collect any previous client IDs for this alias under the config lock.
    let prev_ids = {
        let path = path.clone();
        let alias = alias.clone();
        let client = client.clone();
        tokio::task::spawn_blocking(move || -> Result<Vec<String>> {
            let _guard = SSH_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let before = fs::read_to_string(&path).map_err(|error| {
                if error.kind() == ErrorKind::NotFound {
                    Error::Config("remote ssh host not found".into())
                } else {
                    Error::from(error)
                }
            })?;
            let empty_cursor_hosts = HashSet::new();
            if !parse_hosts(
                &before,
                Some(proxy_port),
                Some(&client),
                &empty_cursor_hosts,
            )
            .iter()
            .any(|host| host.alias == alias)
            {
                return Err(Error::Config("remote ssh host not found".into()));
            }
            Ok(collect_alias_client_ids(&before, &alias))
        })
        .await
        .map_err(|error| Error::Store(format!("SSH config read failed: {error}")))??
    };

    // Verify sshd accepts LC_* env vars and install per-client CA + universal profile router
    // BEFORE modifying ~/.ssh/config so unreachable/incompatible hosts leave local config intact.
    let script = build_remote_install_script(&client, ca_pem, account_hash, &prev_ids)?;
    run_remote_ssh_script(&alias, &script, true, SSH_CONFIGURE_TIMEOUT).await?;

    // Re-read and atomically update ~/.ssh/config under the config lock on a blocking thread.
    let alias_for_write = alias.clone();
    tokio::task::spawn_blocking(move || -> Result<RemoteSshHost> {
        let _guard = SSH_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let latest = fs::read_to_string(&path)?;
        let updated =
            upsert_remote_forward_in_text(&latest, &alias_for_write, proxy_port, &client)?;
        write_ssh_config_atomic(&path, &updated)?;
        let cursor_hosts = cursor_ssh_hosts();
        let hosts = parse_hosts(&updated, Some(proxy_port), Some(&client), &cursor_hosts);
        hosts
            .into_iter()
            .find(|host| host.alias == alias_for_write)
            .ok_or_else(|| Error::Config("remote ssh host not found".into()))
    })
    .await
    .map_err(|error| Error::Store(format!("SSH config write failed: {error}")))?
}

pub(super) async fn remove_host(
    alias: &str,
    expected_port: Option<u16>,
    client: Option<&ClientIdentity>,
    account_hash: Option<&str>,
) -> Result<RemoteSshRemoveResult> {
    let alias = validate_alias(alias)?.to_owned();
    let path = ssh_config_path()?;

    let prev_ids = {
        let path = path.clone();
        let alias = alias.clone();
        tokio::task::spawn_blocking(move || -> Result<Vec<String>> {
            let _guard = SSH_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let latest = match fs::read_to_string(&path) {
                Ok(text) => text,
                Err(error) if error.kind() == ErrorKind::NotFound => {
                    return Err(Error::Config("remote ssh host not found".into()));
                }
                Err(error) => return Err(error.into()),
            };
            let prev_ids = collect_alias_client_ids(&latest, &alias);
            let (updated, changed) = remove_remote_forward_in_text(&latest, &alias, expected_port)?;
            if changed {
                write_ssh_config_atomic(&path, &updated)?;
            }
            Ok(prev_ids)
        })
        .await
        .map_err(|error| Error::Store(format!("SSH config update failed: {error}")))??
    };

    let script = build_remote_remove_script(client, account_hash, &prev_ids);
    let remote_cleaned = match run_remote_ssh_script(&alias, &script, false, SSH_REMOVE_TIMEOUT)
        .await
    {
        Ok(()) => true,
        Err(error) => {
            tracing::warn!(alias = %alias, %error, "local SSH config cleaned, but remote cleanup did not complete");
            false
        }
    };
    Ok(RemoteSshRemoveResult {
        alias,
        remote_cleaned,
    })
}

fn validate_alias(alias: &str) -> Result<&str> {
    let trimmed = alias.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('-')
        || trimmed.len() > 255
        || trimmed.bytes().any(|b| {
            b.is_ascii_control()
                || b.is_ascii_whitespace()
                || matches!(b, b'*' | b'?' | b'!' | b'#' | b'"' | b'\'')
        })
    {
        return Err(Error::Config("remote ssh host not found".into()));
    }
    Ok(trimmed)
}

#[derive(Clone, Debug, Default)]
struct ManagedBlockConfig {
    /// Managed `(remote_bind_port, local_target_port)` directives in this block.
    forwards: Vec<(u16, u16)>,
    /// First `SetEnv` directive in this block: `(line_index, tokens)`.
    first_setenv: Option<(usize, Vec<String>)>,
    /// Whether any `SetEnv` directive in this block mentions `LC_CURSOR_BYOK=`.
    saw_byok_env: bool,
    /// All valid 12-hex client IDs seen in `LC_CURSOR_BYOK=<id>:*` directives in this block.
    env_client_ids: Vec<String>,
}

#[derive(Debug)]
struct BlockSpan {
    start_line: usize,
    end_line: usize,
    patterns: Vec<String>,
    hostname: Option<String>,
    indent: String,
    synthesized: bool,
    managed: ManagedBlockConfig,
}

fn split_lines_preserving_endings(text: &str) -> (Vec<&str>, &'static str) {
    let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let lines = text
        .split('\n')
        .map(|line| line.trim_end_matches('\r'))
        .collect();
    (lines, newline)
}

/// Tokenizes SSH config directive arguments respecting double quotes and stopping
/// at an unquoted `#` at the start of a token (inline comment).
fn tokenize_ssh_args(rest: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    let mut at_token_start = true;
    let mut saw_token = false;

    for ch in rest.chars() {
        if in_quotes {
            if ch == '"' {
                in_quotes = false;
            } else {
                current.push(ch);
            }
            continue;
        }
        if at_token_start && ch == '#' {
            break;
        }
        if ch.is_ascii_whitespace() {
            if saw_token {
                tokens.push(std::mem::take(&mut current));
                saw_token = false;
            }
            at_token_start = true;
        } else if ch == '"' {
            in_quotes = true;
            saw_token = true;
            at_token_start = false;
        } else {
            current.push(ch);
            saw_token = true;
            at_token_start = false;
        }
    }
    if saw_token {
        tokens.push(current);
    }
    tokens
}

fn format_ssh_token(token: &str) -> String {
    if token.is_empty() || token.chars().any(|c| c.is_ascii_whitespace() || c == '#') {
        format!("\"{token}\"")
    } else {
        token.to_owned()
    }
}

fn parse_directive(line: &str) -> Option<(&str, &str)> {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return None;
    }
    let split = trimmed
        .find(|ch: char| ch.is_ascii_whitespace() || ch == '=')
        .unwrap_or(trimmed.len());
    let key = &trimmed[..split];
    let rest =
        trimmed[split..].trim_start_matches(|ch: char| ch.is_ascii_whitespace() || ch == '=');
    if key.is_empty() {
        return None;
    }
    Some((key, rest.trim()))
}

fn is_concrete_alias(pattern: &str) -> bool {
    validate_alias(pattern).is_ok()
}

fn is_managed_comment(line: &str) -> bool {
    let trimmed = line.trim();
    trimmed == MANAGED_SSH_COMMENT || trimmed == LEGACY_SSH_COMMENT
}

fn is_synthesized_host_comment(line: &str) -> bool {
    line.trim() == MANAGED_HOST_BLOCK_COMMENT
}

/// Glob matcher matching OpenSSH `Host` patterns (`*` and `?`).
fn ssh_glob_matches(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star: Option<usize> = None;
    let mut match_ti = 0usize;

    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            pi += 1;
            match_ti = ti;
        } else if let Some(star_idx) = star {
            pi = star_idx + 1;
            match_ti += 1;
            ti = match_ti;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

fn ssh_host_block_matches(patterns: &[String], alias: &str) -> bool {
    let mut matched = false;
    for pat in patterns {
        if let Some(neg) = pat.strip_prefix('!') {
            if ssh_glob_matches(neg, alias) {
                return false;
            }
        } else if ssh_glob_matches(pat, alias) {
            matched = true;
        }
    }
    matched
}

fn is_exact_single_alias_block(block: &BlockSpan, alias: &str) -> bool {
    block.patterns.len() == 1 && block.patterns[0] == alias
}

/// Parses `RemoteForward <bind> <host:port>` tokens and returns `Some((remote_port, local_port))`
/// when forwarding remote loopback port to local `127.0.0.1:<local_port>`.
fn parse_loopback_remote_forward_pair(rest: &str) -> Option<(u16, u16)> {
    let tokens = tokenize_ssh_args(rest);
    if tokens.len() != 2 {
        return None;
    }
    let bind_port = parse_bind_port(&tokens[0])?;
    let (target_host, target_port) = split_host_port(&tokens[1])?;
    let host_ok = target_host.eq_ignore_ascii_case("127.0.0.1")
        || target_host.eq_ignore_ascii_case("localhost")
        || target_host == "[::1]";
    if host_ok && bind_port != 0 && target_port != 0 {
        Some((bind_port, target_port))
    } else {
        None
    }
}

fn parse_byok_env_token(token: &str) -> Option<(String, u16)> {
    let value = token.strip_prefix("LC_CURSOR_BYOK=")?;
    let (id, port_str) = value.split_once(':')?;
    if !is_lower_hex(id, 12) {
        return None;
    }
    let port = port_str.parse::<u16>().ok().filter(|&p| p != 0)?;
    Some((id.to_owned(), port))
}

fn find_byok_env_in_tokens(tokens: &[String]) -> Option<(String, u16)> {
    let mut result = None;
    for token in tokens {
        if let Some(parsed) = parse_byok_env_token(token) {
            result = Some(parsed);
        }
    }
    result
}

fn tokens_mention_byok_env(tokens: &[String]) -> bool {
    tokens.iter().any(|t| t.starts_with("LC_CURSOR_BYOK="))
}

fn non_byok_setenv_tokens(tokens: &[String]) -> Vec<String> {
    tokens
        .iter()
        .filter(|t| !t.starts_with("LC_CURSOR_BYOK="))
        .cloned()
        .collect()
}

fn parse_bind_port(bind: &str) -> Option<u16> {
    if let Ok(port) = bind.parse::<u16>() {
        return Some(port);
    }
    let (host, port) = split_host_port(bind)?;
    if host.is_empty()
        || host == "*"
        || host.eq_ignore_ascii_case("127.0.0.1")
        || host.eq_ignore_ascii_case("localhost")
        || host == "[::1]"
    {
        Some(port)
    } else {
        None
    }
}

fn split_host_port(spec: &str) -> Option<(&str, u16)> {
    let colon = spec.rfind(':')?;
    let host = &spec[..colon];
    let port = spec[colon + 1..].parse::<u16>().ok()?;
    Some((host, port))
}

fn parse_blocks(lines: &[&str], expected_port: Option<u16>) -> Vec<BlockSpan> {
    let mut blocks = Vec::new();
    let mut current: Option<BlockSpan> = None;
    let mut saw_managed_comment = false;
    let mut prev_was_synthesized_marker = false;

    for (idx, line) in lines.iter().enumerate() {
        if is_synthesized_host_comment(line) {
            prev_was_synthesized_marker = true;
            saw_managed_comment = false;
            continue;
        }
        if let Some((key, rest)) = parse_directive(line) {
            if key.eq_ignore_ascii_case("Host") {
                if let Some(mut block) = current.take() {
                    block.end_line = idx;
                    blocks.push(block);
                }
                let patterns = tokenize_ssh_args(rest);
                current = Some(BlockSpan {
                    start_line: idx,
                    end_line: lines.len(),
                    patterns,
                    hostname: None,
                    indent: "    ".into(),
                    synthesized: prev_was_synthesized_marker,
                    managed: ManagedBlockConfig::default(),
                });
                saw_managed_comment = false;
                prev_was_synthesized_marker = false;
                continue;
            }
            prev_was_synthesized_marker = false;
            if key.eq_ignore_ascii_case("Match") {
                if let Some(mut block) = current.take() {
                    block.end_line = idx;
                    blocks.push(block);
                }
                saw_managed_comment = false;
                continue;
            }
            if let Some(block) = current.as_mut() {
                let leading: String = line
                    .chars()
                    .take_while(|c| *c == ' ' || *c == '\t')
                    .collect();
                if !leading.is_empty() && block.indent == "    " {
                    block.indent = leading;
                }
                if key.eq_ignore_ascii_case("HostName") && block.hostname.is_none() {
                    if let Some(first) = tokenize_ssh_args(rest).into_iter().next() {
                        block.hostname = Some(first);
                    }
                } else if key.eq_ignore_ascii_case("RemoteForward") {
                    if let Some((remote_port, local_port)) =
                        parse_loopback_remote_forward_pair(rest)
                    {
                        let matches_legacy_same_port = remote_port == local_port
                            && expected_port
                                .is_some_and(|expected| expected != 0 && expected == local_port);
                        if saw_managed_comment || matches_legacy_same_port {
                            block.managed.forwards.push((remote_port, local_port));
                        }
                    }
                } else if key.eq_ignore_ascii_case("SetEnv") {
                    let tokens = tokenize_ssh_args(rest);
                    if tokens_mention_byok_env(&tokens) {
                        block.managed.saw_byok_env = true;
                        if let Some((id, _)) = find_byok_env_in_tokens(&tokens) {
                            if !block.managed.env_client_ids.contains(&id) {
                                block.managed.env_client_ids.push(id);
                            }
                        }
                    }
                    if block.managed.first_setenv.is_none() && !tokens.is_empty() {
                        block.managed.first_setenv = Some((idx, tokens));
                    }
                }
            }
            saw_managed_comment = false;
        } else if is_managed_comment(line) {
            saw_managed_comment = true;
            prev_was_synthesized_marker = false;
        } else {
            // Strict adjacency: blank lines or other comments break the managed comment association.
            saw_managed_comment = false;
            prev_was_synthesized_marker = false;
        }
    }
    if let Some(mut block) = current.take() {
        block.end_line = lines.len();
        blocks.push(block);
    }
    blocks
}

fn collect_alias_client_ids(text: &str, alias: &str) -> Vec<String> {
    let (lines, _) = split_lines_preserving_endings(text);
    let blocks = parse_blocks(&lines, None);
    let mut ids = Vec::new();
    for block in &blocks {
        if is_exact_single_alias_block(block, alias) {
            for id in &block.managed.env_client_ids {
                if !ids.contains(id) {
                    ids.push(id.clone());
                }
            }
        }
    }
    ids
}

fn evaluate_alias_status(
    blocks: &[BlockSpan],
    alias: &str,
    expected_local_port: Option<u16>,
    expected_client: Option<&ClientIdentity>,
) -> (Option<u16>, RemoteSshStatus) {
    let mut managed_forwards: Vec<(u16, u16)> = Vec::new();
    let mut first_effective_setenv: Option<&[String]> = None;
    let mut saw_any_byok_env = false;

    for block in blocks {
        if !ssh_host_block_matches(&block.patterns, alias) {
            continue;
        }
        managed_forwards.extend_from_slice(&block.managed.forwards);
        if block.managed.saw_byok_env {
            saw_any_byok_env = true;
        }
        if first_effective_setenv.is_none() {
            if let Some((_, ref tokens)) = block.managed.first_setenv {
                first_effective_setenv = Some(tokens.as_slice());
            }
        }
    }

    if managed_forwards.is_empty() && !saw_any_byok_env {
        return (None, RemoteSshStatus::Unconfigured);
    }
    if managed_forwards.is_empty() {
        return (None, RemoteSshStatus::Outdated);
    }

    // OpenSSH SetEnv is first-match-wins: only the first matching SetEnv takes effect at runtime.
    let effective_byok = first_effective_setenv.and_then(find_byok_env_in_tokens);
    let expected_local = expected_local_port.filter(|&p| p != 0);

    // If there are duplicate managed RemoteForwards for this alias, mark Outdated so one click cleans them.
    let single_forward = managed_forwards.len() == 1;
    let (remote_port, local_port) = managed_forwards[0];

    let Some((env_id, env_port)) = effective_byok else {
        return (Some(local_port), RemoteSshStatus::Outdated);
    };
    if !single_forward || env_port != remote_port {
        return (Some(local_port), RemoteSshStatus::Outdated);
    }
    if let Some(client) = expected_client {
        if env_id != client.client_id || remote_port != client.tunnel_port {
            return (Some(local_port), RemoteSshStatus::Outdated);
        }
    }
    match expected_local {
        Some(exp) if local_port == exp => (Some(local_port), RemoteSshStatus::Configured),
        Some(_) => (Some(local_port), RemoteSshStatus::Outdated),
        None => (Some(local_port), RemoteSshStatus::Configured),
    }
}

fn parse_hosts(
    text: &str,
    expected_port: Option<u16>,
    expected_client: Option<&ClientIdentity>,
    cursor_hosts: &HashSet<String>,
) -> Vec<RemoteSshHost> {
    let (lines, _) = split_lines_preserving_endings(text);
    let blocks = parse_blocks(&lines, expected_port);

    let mut seen = HashSet::new();
    let mut order = Vec::new();
    let mut hostnames: HashMap<String, Option<String>> = HashMap::new();

    for block in &blocks {
        for pattern in &block.patterns {
            if !is_concrete_alias(pattern) {
                continue;
            }
            if seen.insert(pattern.clone()) {
                order.push(pattern.clone());
            }
            let entry_host = hostnames.entry(pattern.clone()).or_insert(None);
            if entry_host.is_none() && block.hostname.is_some() {
                *entry_host = block.hostname.clone();
            }
        }
    }

    order
        .into_iter()
        .map(|alias| {
            let hostname = hostnames.remove(&alias).flatten();
            let (forwarded_port, status) =
                evaluate_alias_status(&blocks, &alias, expected_port, expected_client);
            let cursor_used = cursor_hosts.contains(&alias);
            RemoteSshHost {
                alias,
                hostname,
                forwarded_port,
                status,
                cursor_used,
            }
        })
        .collect()
}

/// Strips managed comment, managed `RemoteForward`, and `LC_CURSOR_BYOK=...` tokens from `SetEnv`
/// lines inside `lines[start..end]`, preserving any other user directives/tokens.
fn strip_managed_lines_in_range(
    lines: &[&str],
    start: usize,
    end: usize,
    indent: &str,
    match_port: Option<u16>,
) -> (Vec<String>, bool) {
    let mut kept = Vec::with_capacity(end - start);
    let mut removed = false;
    let mut idx = start;
    while idx < end {
        let line = lines[idx];
        if is_managed_comment(line) {
            if let Some(next_line) = lines.get(idx + 1).filter(|_| idx + 1 < end) {
                if let Some((key, rest)) = parse_directive(next_line) {
                    if key.eq_ignore_ascii_case("RemoteForward")
                        && parse_loopback_remote_forward_pair(rest).is_some()
                    {
                        removed = true;
                        idx += 2;
                        continue;
                    }
                    if key.eq_ignore_ascii_case("SetEnv")
                        && tokens_mention_byok_env(&tokenize_ssh_args(rest))
                    {
                        removed = true;
                        idx += 1;
                        continue;
                    }
                }
            }
        }
        if let Some((key, rest)) = parse_directive(line) {
            if key.eq_ignore_ascii_case("SetEnv") {
                let tokens = tokenize_ssh_args(rest);
                if tokens_mention_byok_env(&tokens) {
                    removed = true;
                    let remaining = non_byok_setenv_tokens(&tokens);
                    if !remaining.is_empty() {
                        let line_indent: String = line
                            .chars()
                            .take_while(|c| *c == ' ' || *c == '\t')
                            .collect();
                        let use_indent = if line_indent.is_empty() {
                            indent
                        } else {
                            &line_indent
                        };
                        let joined = remaining
                            .iter()
                            .map(|t| format_ssh_token(t))
                            .collect::<Vec<_>>()
                            .join(" ");
                        kept.push(format!("{use_indent}SetEnv {joined}"));
                    }
                    idx += 1;
                    continue;
                }
            } else if key.eq_ignore_ascii_case("RemoteForward") {
                if let Some((remote_port, local_port)) = parse_loopback_remote_forward_pair(rest) {
                    if remote_port == local_port
                        && match_port.is_some_and(|p| p != 0 && p == local_port)
                    {
                        removed = true;
                        idx += 1;
                        continue;
                    }
                }
            }
        }
        kept.push(line.to_owned());
        idx += 1;
    }
    (kept, removed)
}

fn format_setenv_line(indent: &str, extra_tokens: &[String], client: &ClientIdentity) -> String {
    let mut tokens: Vec<String> = extra_tokens
        .iter()
        .filter(|t| !t.starts_with("LC_CURSOR_BYOK="))
        .map(|t| format_ssh_token(t))
        .collect();
    tokens.push(format!(
        "{MANAGED_ENV_KEY}={}:{}",
        client.client_id, client.tunnel_port
    ));
    format!("{indent}SetEnv {}", tokens.join(" "))
}

fn upsert_remote_forward_in_text(
    text: &str,
    alias: &str,
    proxy_port: u16,
    client: &ClientIdentity,
) -> Result<String> {
    let alias = validate_alias(alias)?;
    if proxy_port == 0 || client.tunnel_port == 0 || !is_lower_hex(&client.client_id, 12) {
        return Err(Error::Config("remote ssh proxy unavailable".into()));
    }
    let (raw_lines, newline) = split_lines_preserving_endings(text);
    let had_trailing_newline = text.ends_with('\n');
    let mut lines: Vec<&str> = raw_lines;
    if had_trailing_newline && lines.last() == Some(&"") {
        lines.pop();
    }
    let blocks = parse_blocks(&lines, Some(proxy_port));

    if !blocks
        .iter()
        .any(|block| block.patterns.iter().any(|p| p == alias))
    {
        return Err(Error::Config("remote ssh host not found".into()));
    }

    let first_exact_idx = blocks
        .iter()
        .position(|block| is_exact_single_alias_block(block, alias));

    // Find the first non-exact matching block with a SetEnv (e.g. `Host *` or `Host alpha beta`).
    let first_non_exact_setenv_block = blocks.iter().enumerate().find(|(_, block)| {
        !is_exact_single_alias_block(block, alias)
            && ssh_host_block_matches(&block.patterns, alias)
            && block.managed.first_setenv.is_some()
    });
    let inherited_non_byok_tokens: Vec<String> = first_non_exact_setenv_block
        .and_then(|(_, block)| block.managed.first_setenv.as_ref())
        .map(|(_, tokens)| non_byok_setenv_tokens(tokens))
        .unwrap_or_default();

    // If an earlier non-exact block has SetEnv above our exact block (or no exact block exists),
    // we must insert a dedicated `Host <alias>` block BEFORE that earlier block so OpenSSH's
    // first-match-wins SetEnv sees LC_CURSOR_BYOK (while carrying any inherited SetEnv tokens).
    let blocked_by_earlier_setenv = match (first_exact_idx, first_non_exact_setenv_block) {
        (Some(exact_idx), Some((non_exact_idx, _))) => non_exact_idx < exact_idx,
        _ => false,
    };

    let tunnel_port = client.tunnel_port;
    let mut out: Vec<String> = Vec::with_capacity(lines.len() + 6);

    if let (Some(target_idx), false) = (first_exact_idx, blocked_by_earlier_setenv) {
        let mut cursor = 0usize;
        for (idx, block) in blocks.iter().enumerate() {
            if !is_exact_single_alias_block(block, alias) {
                continue;
            }
            for line in &lines[cursor..block.start_line] {
                out.push((*line).to_owned());
            }
            let (mut body, _) = strip_managed_lines_in_range(
                &lines,
                block.start_line,
                block.end_line,
                &block.indent,
                Some(proxy_port),
            );
            if idx == target_idx {
                let mut merged_existing_setenv = false;
                for line in body.iter_mut().skip(1) {
                    if let Some((key, rest)) = parse_directive(line) {
                        if key.eq_ignore_ascii_case("SetEnv") {
                            let existing_tokens = tokenize_ssh_args(rest);
                            let line_indent: String = line
                                .chars()
                                .take_while(|c| *c == ' ' || *c == '\t')
                                .collect();
                            let use_indent = if line_indent.is_empty() {
                                block.indent.as_str()
                            } else {
                                line_indent.as_str()
                            };
                            *line = format_setenv_line(use_indent, &existing_tokens, client);
                            merged_existing_setenv = true;
                            break;
                        }
                    }
                }
                let mut trailing_blanks = Vec::new();
                while body.len() > 1 && body.last().is_some_and(|l| l.trim().is_empty()) {
                    trailing_blanks.push(body.pop().unwrap());
                }
                body.push(format!("{}{MANAGED_SSH_COMMENT}", block.indent));
                body.push(format!(
                    "{}RemoteForward {tunnel_port} 127.0.0.1:{proxy_port}",
                    block.indent
                ));
                if !merged_existing_setenv {
                    body.push(format_setenv_line(
                        &block.indent,
                        &inherited_non_byok_tokens,
                        client,
                    ));
                }
                for blank in trailing_blanks.into_iter().rev() {
                    body.push(blank);
                }
            }
            out.extend(body);
            cursor = block.end_line;
        }
        for line in &lines[cursor..] {
            out.push((*line).to_owned());
        }
    } else {
        // Insert a dedicated managed block BEFORE the first earlier SetEnv block (or before the
        // multi-alias block), stripping any stale managed lines from existing exact blocks.
        let insert_before_line = if let Some((_, non_exact_block)) = first_non_exact_setenv_block {
            non_exact_block.start_line
        } else {
            blocks
                .iter()
                .find(|block| block.patterns.iter().any(|p| p == alias))
                .map(|b| b.start_line)
                .unwrap_or(0)
        };

        let mut cleaned_lines: Vec<String> = Vec::with_capacity(lines.len() + 6);
        let mut cursor = 0usize;
        let mut inserted = false;

        let push_synthesized = |dst: &mut Vec<String>| {
            if dst.last().is_some_and(|l| !l.trim().is_empty()) {
                dst.push(String::new());
            }
            dst.push(MANAGED_HOST_BLOCK_COMMENT.to_owned());
            dst.push(format!("Host {alias}"));
            dst.push(format!("    {MANAGED_SSH_COMMENT}"));
            dst.push(format!(
                "    RemoteForward {tunnel_port} 127.0.0.1:{proxy_port}"
            ));
            dst.push(format_setenv_line(
                "    ",
                &inherited_non_byok_tokens,
                client,
            ));
            dst.push(String::new());
        };

        for block in &blocks {
            if !inserted && block.start_line >= insert_before_line {
                for line in &lines[cursor..insert_before_line] {
                    cleaned_lines.push((*line).to_owned());
                }
                cursor = insert_before_line;
                push_synthesized(&mut cleaned_lines);
                inserted = true;
            }
            if is_exact_single_alias_block(block, alias) {
                for line in &lines[cursor..block.start_line] {
                    cleaned_lines.push((*line).to_owned());
                }
                let (body, _) = strip_managed_lines_in_range(
                    &lines,
                    block.start_line,
                    block.end_line,
                    &block.indent,
                    Some(proxy_port),
                );
                cleaned_lines.extend(body);
                cursor = block.end_line;
            }
        }
        for line in &lines[cursor..] {
            cleaned_lines.push((*line).to_owned());
        }
        if !inserted {
            push_synthesized(&mut cleaned_lines);
        }
        out = cleaned_lines;
    }

    let mut rendered = out.join(newline);
    rendered.push_str(newline);
    Ok(rendered)
}

fn remove_remote_forward_in_text(
    text: &str,
    alias: &str,
    expected_port: Option<u16>,
) -> Result<(String, bool)> {
    let alias = validate_alias(alias)?;
    let (raw_lines, newline) = split_lines_preserving_endings(text);
    let had_trailing_newline = text.ends_with('\n');
    let mut lines: Vec<&str> = raw_lines;
    if had_trailing_newline && lines.last() == Some(&"") {
        lines.pop();
    }
    let blocks = parse_blocks(&lines, expected_port);
    if !blocks
        .iter()
        .any(|block| block.patterns.iter().any(|p| p == alias))
    {
        return Err(Error::Config("remote ssh host not found".into()));
    }

    let total_blocks_with_alias = blocks
        .iter()
        .filter(|block| block.patterns.iter().any(|p| p == alias))
        .count();

    let mut out: Vec<String> = Vec::with_capacity(lines.len());
    let mut changed = false;
    let mut cursor = 0;

    for block in &blocks {
        if is_exact_single_alias_block(block, alias) {
            let marker_line = if block.synthesized
                && block.start_line > cursor
                && is_synthesized_host_comment(lines[block.start_line - 1])
            {
                Some(block.start_line - 1)
            } else {
                None
            };
            let copy_end = marker_line.unwrap_or(block.start_line);
            for line in &lines[cursor..copy_end] {
                out.push((*line).to_owned());
            }
            if block.synthesized {
                // Synthesized block exists solely for Cursor BYOK (its SetEnv may carry inherited tokens).
                changed = true;
                // Trim duplicate blank line left behind after removing the synthesized block.
                if out.last().is_some_and(|l| l.trim().is_empty())
                    && lines
                        .get(block.end_line)
                        .is_none_or(|next| next.trim().is_empty())
                {
                    out.pop();
                }
                cursor = block.end_line;
                continue;
            }
            let (body, removed) = strip_managed_lines_in_range(
                &lines,
                block.start_line,
                block.end_line,
                &block.indent,
                expected_port,
            );
            if removed {
                changed = true;
                let has_other_content = body.iter().skip(1).any(|line| !line.trim().is_empty());
                // Only drop an emptied exact Host block if another Host block still declares this alias.
                if has_other_content || total_blocks_with_alias <= 1 {
                    out.extend(body);
                } else if out.last().is_some_and(|l| l.trim().is_empty()) {
                    out.pop();
                }
            } else {
                out.extend(body);
            }
            cursor = block.end_line;
        }
    }
    for line in &lines[cursor..] {
        out.push((*line).to_owned());
    }
    if !changed {
        return Ok((text.to_owned(), false));
    }
    while out.first().is_some_and(|l| l.trim().is_empty())
        && !lines.first().is_some_and(|l| l.trim().is_empty())
    {
        out.remove(0);
    }
    let mut rendered = out.join(newline);
    if !rendered.is_empty() {
        rendered.push_str(newline);
    }
    Ok((rendered, true))
}

fn write_ssh_config_atomic(path: &Path, content: &str) -> Result<()> {
    let target = match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => fs::canonicalize(path)?,
        _ => path.to_path_buf(),
    };
    let parent = target
        .parent()
        .ok_or_else(|| Error::Config("invalid ssh config path".into()))?;
    fs::create_dir_all(parent)?;

    #[cfg(unix)]
    let existing_mode = {
        use std::os::unix::fs::PermissionsExt;
        fs::metadata(&target)
            .ok()
            .map(|meta| meta.permissions().mode() & 0o755)
    };

    let file_name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("config");
    let temp = parent.join(format!(
        ".{file_name}.cursor-byok.{}.tmp",
        uuid::Uuid::new_v4().simple()
    ));

    let write_result = (|| -> Result<()> {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(existing_mode.unwrap_or(0o600));
        }
        let mut file = options.open(&temp)?;
        file.write_all(content.as_bytes())?;
        file.sync_all()?;
        drop(file);
        #[cfg(unix)]
        if let Some(mode) = existing_mode {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&temp, fs::Permissions::from_mode(mode))?;
        }
        fs::rename(&temp, &target)?;
        Ok(())
    })();

    if let Err(error) = write_result {
        let _ = fs::remove_file(&temp);
        return Err(error);
    }
    Ok(())
}

const REMOTE_LOCK_AND_HELPERS_SH: &str = r#"copy_mode() {
  _m="$(stat -c '%a' "$1" 2>/dev/null || stat -f '%Lp' "$1" 2>/dev/null || true)"
  [ -n "$_m" ] && chmod "$_m" "$2" 2>/dev/null || true
}

resolve_target() {
  if [ -L "$1" ] && command -v readlink >/dev/null 2>&1; then
    readlink -f "$1" 2>/dev/null || printf '%s' "$1"
  else
    printf '%s' "$1"
  fi
}

_cb_lock="$HOME/.cursor-byok/.lock"
_cb_tmps=""
cleanup_cb() {
  for _t in $_cb_tmps; do
    rm -f "$_t" 2>/dev/null || true
  done
  rmdir "$_cb_lock" 2>/dev/null || true
}
trap cleanup_cb EXIT HUP INT TERM

acquire_lock() {
  mkdir -p "$HOME/.cursor-byok"
  chmod 700 "$HOME/.cursor-byok"
  _tries=0
  while ! mkdir "$_cb_lock" 2>/dev/null; do
    _tries=$((_tries + 1))
    if [ "$_tries" -ge 50 ]; then
      # Recover from stale lock left by a hard-killed process (>60s old).
      if [ -n "$(find "$HOME/.cursor-byok" -maxdepth 1 -name .lock -mmin +1 2>/dev/null)" ]; then
        rmdir "$_cb_lock" 2>/dev/null || true
        continue
      fi
      echo "CURSOR_BYOK_LOCK_TIMEOUT" >&2
      exit 1
    fi
    sleep 0.2
  done
}"#;

const STOP_OWN_DAEMON_SH: &str = r#"stop_own_daemon() {
  _uid="$(id -u)"
  _cids="$1"
  _acct="$2"
  _home="${HOME%/}"
  _home_real="$(cd "$_home" 2>/dev/null && pwd -P || printf '%s' "$_home")"
  _top_grok=""
  _top_grok_real=""
  if [ -n "$_acct" ] && [ -f "$_home/.grok/agent-host-daemon/account" ] && [ "$(head -n 1 "$_home/.grok/agent-host-daemon/account" 2>/dev/null)" = "$_acct" ]; then
    _top_grok="$_home/.grok/agent-host-daemon"
    _top_grok_real="$_home_real/.grok/agent-host-daemon"
  fi
  _top_molten=""
  _top_molten_real=""
  if [ -n "$_acct" ] && [ -f "$_home/.molten-glass/account" ] && [ "$(head -n 1 "$_home/.molten-glass/account" 2>/dev/null)" = "$_acct" ]; then
    _top_molten="$_home/.molten-glass"
    _top_molten_real="$_home_real/.molten-glass"
  fi
  for _p in /proc/[0-9]*; do
    [ -r "$_p/cmdline" ] || continue
    _pid="${_p#/proc/}"
    [ "$_pid" != "$$" ] || continue
    [ "$(ls -ldn "$_p" 2>/dev/null | awk '{print $3}')" = "$_uid" ] || continue
    _argv="$(tr '\0' '\n' 2>/dev/null < "$_p/cmdline" || true)"
    case "$_argv" in
      *"/bin/daemon.cjs"*) ;;
      *) continue ;;
    esac
    _match=0
    if [ -n "$_cids" ] && [ -r "$_p/environ" ]; then
      _env_lines="$(tr '\0' '\n' 2>/dev/null < "$_p/environ" || true)"
      for _cid in $_cids; do
        if printf '%s\n' "$_env_lines" | grep -Fq "LC_CURSOR_BYOK=$_cid:"; then
          _match=1
          break
        fi
      done
    fi
    if [ "$_match" = 0 ] && [ -n "$_acct" ]; then
      _agents_dir="$(printf '%s\n' "$_argv" | awk '
        $0 == "--agents-dir" { next_val = 1; next }
        next_val { print; exit }
        index($0, "--agents-dir=") == 1 { print substr($0, 14); exit }
      ')"
      case "$_agents_dir" in
        */accounts/"$_acct") _match=1 ;;
      esac
      if [ "$_match" = 0 ] && [ -n "$_top_grok" ]; then
        case "$_agents_dir" in
          "$_top_grok"|"$_top_grok_real") _match=1 ;;
        esac
      fi
      if [ "$_match" = 0 ] && [ -n "$_top_molten" ]; then
        case "$_agents_dir" in
          "$_top_molten"|"$_top_molten_real") _match=1 ;;
        esac
      fi
    fi
    if [ "$_match" = 1 ]; then
      kill "$_pid" 2>/dev/null || true
    fi
  done
}"#;

fn sanitize_account_hash(account_hash: Option<&str>) -> &str {
    match account_hash {
        Some(hash) if is_lower_hex(hash, 16) => hash,
        _ => "",
    }
}

fn sanitize_client_ids(primary: Option<&str>, extras: &[String]) -> Vec<String> {
    let mut ids = Vec::new();
    if let Some(id) = primary.filter(|id| is_lower_hex(id, 12)) {
        ids.push(id.to_owned());
    }
    for id in extras {
        if is_lower_hex(id, 12) && !ids.contains(id) {
            ids.push(id.clone());
        }
    }
    ids
}

fn build_remote_install_script(
    client: &ClientIdentity,
    ca_pem: &str,
    account_hash: Option<&str>,
    prev_ids: &[String],
) -> Result<String> {
    let trimmed = validate_and_normalize_ca_pem(ca_pem)?;
    if !is_lower_hex(&client.client_id, 12) || client.tunnel_port == 0 {
        return Err(Error::Config("remote ssh proxy unavailable".into()));
    }
    let client_id = &client.client_id;
    let acct = sanitize_account_hash(account_hash);
    let superseded: Vec<String> = prev_ids
        .iter()
        .filter(|id| is_lower_hex(id, 12) && id.as_str() != client_id)
        .cloned()
        .collect();
    let superseded_list = superseded.join(" ");
    let all_ids = sanitize_client_ids(Some(client_id), &superseded).join(" ");

    Ok(format!(
        r#"set -eu
if [ "$(uname -s 2>/dev/null || true)" != "Linux" ]; then
  echo "CURSOR_BYOK_UNSUPPORTED_OS" >&2
  exit 43
fi
if [ "${{LC_CURSOR_BYOK_PROBE:-}}" != "1" ]; then
  echo "CURSOR_BYOK_ENV_REJECTED" >&2
  exit 42
fi

{REMOTE_LOCK_AND_HELPERS_SH}
acquire_lock

mkdir -p "$HOME/.cursor-byok/clients"
chmod 700 "$HOME/.cursor-byok/clients"
ca_tmp="$HOME/.cursor-byok/.ca.{client_id}.tmp.$$"
_cb_tmps="$_cb_tmps $ca_tmp"
cat <<'__CURSOR_BYOK_CA_EOF__' > "$ca_tmp"
{trimmed}
__CURSOR_BYOK_CA_EOF__
chmod 644 "$ca_tmp"
mv -f "$ca_tmp" "$HOME/.cursor-byok/clients/{client_id}.crt"

for _old_id in {superseded_list}; do
  rm -f "$HOME/.cursor-byok/clients/$_old_id.crt"
done

upsert_profile_block() {{
  _target="$(resolve_target "$1")"
  [ -f "$_target" ] || touch "$_target"
  _tmp="$_target.cursor-byok.tmp.$$"
  _cb_tmps="$_cb_tmps $_tmp"
  if grep -Fqx "{PROFILE_START_MARKER}" "$_target" 2>/dev/null && grep -Fqx "{PROFILE_END_MARKER}" "$_target" 2>/dev/null; then
    awk '
      BEGIN {{ skip = 0 }}
      $0 == "{PROFILE_START_MARKER}" {{ skip = 1; next }}
      $0 == "{PROFILE_END_MARKER}" {{ skip = 0; next }}
      !skip {{ print }}
    ' "$_target" > "$_tmp"
  else
    cat "$_target" > "$_tmp"
  fi
  if [ -s "$_tmp" ] && [ -n "$(tail -c 1 "$_tmp" 2>/dev/null)" ]; then
    printf '\n' >> "$_tmp"
  fi
  cat <<'__CURSOR_BYOK_PROFILE_EOF__' >> "$_tmp"
{PROFILE_START_MARKER}
case "$-" in
  *i*) ;;
  *)
    case ",${{AGENT_HOST_DAEMON_LAUNCHER_ADDED_ENV:-}}," in
      *,LC_CURSOR_BYOK,*) ;;
      *)
        if [ -n "${{LC_CURSOR_BYOK:-}}" ]; then
          _cb_id="${{LC_CURSOR_BYOK%%:*}}"
          _cb_port="${{LC_CURSOR_BYOK#*:}}"
          case "$_cb_id" in
            ""|*[!0-9a-f]*) _cb_id="" ;;
          esac
          case "$_cb_port" in
            ""|*[!0-9]*) _cb_port="" ;;
          esac
          _cb_listening=0
          if [ -n "$_cb_id" ] && [ -n "$_cb_port" ] && [ -f "$HOME/.cursor-byok/clients/$_cb_id.crt" ]; then
            if ss -H -ltn "( sport = :$_cb_port )" 2>/dev/null | grep -q . || netstat -ltn 2>/dev/null | grep -qE "[:.]$_cb_port[[:space:]]"; then
              _cb_listening=1
            elif [ -n "${{BASH_VERSION:-}}" ] && (exec 3<>/dev/tcp/127.0.0.1/$_cb_port) 2>/dev/null; then
              _cb_listening=1
            elif [ -r /proc/net/tcp ]; then
              _cb_hex="$(printf '%04X' "$_cb_port" 2>/dev/null || true)"
              if [ -n "$_cb_hex" ] && awk -v p=":$_cb_hex" 'NR>1 && $4=="0A" && substr($2, length($2)-4)==p {{ found=1; exit }} END {{ exit !found }}' /proc/net/tcp /proc/net/tcp6 2>/dev/null; then
                _cb_listening=1
              fi
              unset _cb_hex
            fi
          fi
          if [ "$_cb_listening" = 1 ]; then
            export HTTPS_PROXY="http://127.0.0.1:$_cb_port"
            export HTTP_PROXY="http://127.0.0.1:$_cb_port"
            export NODE_EXTRA_CA_CERTS="$HOME/.cursor-byok/clients/$_cb_id.crt"
            export AGENT_HOST_DAEMON_LAUNCHER_ADDED_ENV="${{AGENT_HOST_DAEMON_LAUNCHER_ADDED_ENV:+$AGENT_HOST_DAEMON_LAUNCHER_ADDED_ENV,}}HTTPS_PROXY,HTTP_PROXY,NODE_EXTRA_CA_CERTS,LC_CURSOR_BYOK"
          fi
          unset _cb_id _cb_port _cb_listening
        fi
        ;;
    esac
    ;;
esac
{PROFILE_END_MARKER}
__CURSOR_BYOK_PROFILE_EOF__
  copy_mode "$_target" "$_tmp"
  mv -f "$_tmp" "$_target"
}}

upsert_profile_block "$HOME/.profile"
[ -f "$HOME/.bash_profile" ] && upsert_profile_block "$HOME/.bash_profile"
[ ! -f "$HOME/.bash_profile" ] && [ -f "$HOME/.bash_login" ] && upsert_profile_block "$HOME/.bash_login"
if [ -f "$HOME/.zprofile" ] || case "${{SHELL:-}}" in */zsh) true ;; *) false ;; esac; then
  upsert_profile_block "$HOME/.zprofile"
fi

{STOP_OWN_DAEMON_SH}
stop_own_daemon "{all_ids}" "{acct}"
"#
    ))
}

fn build_remote_remove_script(
    client: Option<&ClientIdentity>,
    account_hash: Option<&str>,
    prev_ids: &[String],
) -> String {
    let primary = client.map(|c| c.client_id.as_str());
    let all_ids = sanitize_client_ids(primary, prev_ids);
    let ids_list = all_ids.join(" ");
    let acct = sanitize_account_hash(account_hash);
    format!(
        r#"set -eu
{REMOTE_LOCK_AND_HELPERS_SH}
acquire_lock

strip_block() {{
  [ -e "$1" ] || return 0
  _target="$(resolve_target "$1")"
  [ -f "$_target" ] || return 0
  if ! grep -Fqx "{PROFILE_START_MARKER}" "$_target" 2>/dev/null || ! grep -Fqx "{PROFILE_END_MARKER}" "$_target" 2>/dev/null; then
    return 0
  fi
  _tmp="$_target.cursor-byok.tmp.$$"
  _cb_tmps="$_cb_tmps $_tmp"
  awk '
    BEGIN {{ skip = 0 }}
    $0 == "{PROFILE_START_MARKER}" {{ skip = 1; next }}
    $0 == "{PROFILE_END_MARKER}" {{ skip = 0; next }}
    !skip {{ print }}
  ' "$_target" > "$_tmp"
  copy_mode "$_target" "$_tmp"
  mv -f "$_tmp" "$_target"
}}

for _id in {ids_list}; do
  rm -f "$HOME/.cursor-byok/clients/$_id.crt"
done
rmdir "$HOME/.cursor-byok/clients" 2>/dev/null || true

if [ ! -d "$HOME/.cursor-byok/clients" ]; then
  strip_block "$HOME/.bash_profile"
  strip_block "$HOME/.bash_login"
  strip_block "$HOME/.profile"
  strip_block "$HOME/.zprofile"
  rm -f "$HOME/.cursor-byok/ca.crt"
fi

{STOP_OWN_DAEMON_SH}
stop_own_daemon "{ids_list}" "{acct}"

rmdir "$_cb_lock" 2>/dev/null || true
if [ ! -d "$HOME/.cursor-byok/clients" ]; then
  rmdir "$HOME/.cursor-byok" 2>/dev/null || true
fi
"#
    )
}

async fn run_remote_ssh_script(
    alias: &str,
    script: &str,
    probe_env: bool,
    timeout: Duration,
) -> Result<()> {
    let mut command = tokio::process::Command::new("ssh");
    command.env("LC_ALL", "C").args([
        "-T",
        "-o",
        "BatchMode=yes",
        "-o",
        "ConnectTimeout=10",
        "-o",
        "ClearAllForwardings=yes",
        "-o",
        "ControlMaster=no",
        "-o",
        "ControlPath=none",
    ]);
    if probe_env {
        command.args(["-o", PROBE_ENV_ARG]);
    }
    command
        .args(["--", alias, "sh", "-s"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(target_os = "windows")]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }

    let mut child = command.spawn().map_err(|error| {
        if error.kind() == ErrorKind::NotFound {
            Error::Config("remote ssh not installed".into())
        } else {
            Error::Config(format!("remote ssh failed: {error}"))
        }
    })?;

    let stdin = child.stdin.take();
    let payload = script.as_bytes().to_vec();
    let (write_result, wait_result) = tokio::time::timeout(timeout, async {
        let write_fut = async move {
            if let Some(mut stdin) = stdin {
                let res = stdin.write_all(&payload).await;
                let _ = stdin.shutdown().await;
                res
            } else {
                Ok(())
            }
        };
        tokio::join!(write_fut, child.wait_with_output())
    })
    .await
    .map_err(|_| Error::Config("remote ssh timeout".into()))?;

    let output = wait_result.map_err(|error| {
        tracing::warn!(alias, %error, "remote SSH command wait failed");
        Error::Config("remote ssh failed".into())
    })?;

    if output.status.success() {
        if let Err(error) = write_result {
            if error.kind() != ErrorKind::BrokenPipe {
                tracing::warn!(alias, %error, "failed to write remote SSH setup script");
                return Err(Error::Config("remote ssh failed".into()));
            }
        }
        return Ok(());
    }

    let stderr = String::from_utf8_lossy(&output.stderr);
    let lower = stderr.to_ascii_lowercase();
    tracing::warn!(
        alias,
        code = ?output.status.code(),
        stderr = %stderr.trim(),
        "remote SSH setup command failed"
    );
    if output.status.code() == Some(42) || stderr.contains("CURSOR_BYOK_ENV_REJECTED") {
        return Err(Error::Config("remote ssh env rejected".into()));
    }
    if lower.contains("permission denied")
        || lower.contains("host key verification failed")
        || lower.contains("passphrase")
        || lower.contains("too many authentication failures")
    {
        return Err(Error::Config("remote ssh auth failed".into()));
    }
    if lower.contains("operation timed out") || lower.contains("connection timed out") {
        return Err(Error::Config("remote ssh timeout".into()));
    }
    Err(Error::Config("remote ssh failed".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_CA_PEM: &str = "-----BEGIN CERTIFICATE-----\nMIIB\n-----END CERTIFICATE-----\n";
    const OTHER_CA_PEM: &str = "-----BEGIN CERTIFICATE-----\nMIIC\n-----END CERTIFICATE-----\n";

    const SAMPLE_SSH_CONFIG: &str = r#"Host *
    ServerAliveInterval 60

Host new_server
    HostName 192.168.1.104
    User root
    Port 1061
    # Existing proxy
    RemoteForward 7890 127.0.0.1:7897

Host xingzhou
    HostName 120.26.169.212
    # Cursor BYOK 远程代理
    RemoteForward 50000 127.0.0.1:50000

Host alpha beta
    HostName 10.0.0.2
"#;

    #[test]
    fn client_identity_is_deterministic_and_stays_in_non_ephemeral_range() {
        let a1 = ClientIdentity::from_ca_pem(SAMPLE_CA_PEM).unwrap();
        let a2 = ClientIdentity::from_ca_pem(
            "-----BEGIN CERTIFICATE-----\r\nMIIB\r\n-----END CERTIFICATE-----\r\n",
        )
        .unwrap();
        let b = ClientIdentity::from_ca_pem(OTHER_CA_PEM).unwrap();
        assert_eq!(a1, a2);
        assert!(is_lower_hex(&a1.client_id, 12));
        assert!((20_000..32_000).contains(&a1.tunnel_port));
        assert!((20_000..32_000).contains(&b.tunnel_port));
        assert_ne!(a1.client_id, b.client_id);
    }

    #[test]
    fn inline_comments_and_quotes_never_create_fake_hosts() {
        let cfg = r#"Host prod # main gpu server
    HostName "10.0.0.9" # internal ip
    User root

Host "my box" dev-1
    HostName 10.0.0.10
"#;
        let empty = HashSet::new();
        let client = ClientIdentity::from_ca_pem(SAMPLE_CA_PEM).unwrap();
        let hosts = parse_hosts(cfg, Some(62354), Some(&client), &empty);
        let aliases: Vec<&str> = hosts.iter().map(|h| h.alias.as_str()).collect();
        assert_eq!(aliases, vec!["prod", "dev-1"]);
        assert_eq!(hosts[0].hostname.as_deref(), Some("10.0.0.9"));

        let updated = upsert_remote_forward_in_text(cfg, "prod", 62354, &client).unwrap();
        assert_eq!(updated.matches("Host prod").count(), 1);
        let parsed = parse_hosts(&updated, Some(62354), Some(&client), &empty);
        assert_eq!(parsed[0].status, RemoteSshStatus::Configured);
    }

    #[test]
    fn setenv_first_match_wins_merges_with_existing_and_host_star_setenv() {
        let empty = HashSet::new();
        let client = ClientIdentity::from_ca_pem(SAMPLE_CA_PEM).unwrap();

        // Case A: Host * at top has SetEnv TERM=xterm-256color (Ghostty/Kitty pattern).
        let top_star = r#"Host *
    SetEnv TERM=xterm-256color

Host gpu
    HostName 10.0.0.5
"#;
        let updated = upsert_remote_forward_in_text(top_star, "gpu", 62354, &client).unwrap();
        // Dedicated managed block must precede Host * and carry TERM=xterm-256color.
        let gpu_pos = updated.find("Host gpu").unwrap();
        let star_pos = updated.find("Host *").unwrap();
        assert!(gpu_pos < star_pos);
        assert!(updated.contains(&format!(
            "SetEnv TERM=xterm-256color LC_CURSOR_BYOK={}:{}",
            client.client_id, client.tunnel_port
        )));
        let parsed = parse_hosts(&updated, Some(62354), Some(&client), &empty);
        assert_eq!(parsed[0].status, RemoteSshStatus::Configured);

        // Removing drops synthesized block cleanly without touching Host * or original Host gpu.
        let (removed, changed) =
            remove_remote_forward_in_text(&updated, "gpu", Some(62354)).unwrap();
        assert!(changed);
        assert!(!removed.contains("LC_CURSOR_BYOK"));
        assert!(!removed.contains(MANAGED_HOST_BLOCK_COMMENT));
        assert!(removed.contains("SetEnv TERM=xterm-256color"));
        assert!(removed.contains("HostName 10.0.0.5"));

        // Case B: Existing SetEnv inside Host gpu is merged in-place and cleanly unmerged on remove.
        let inline_setenv = r#"Host gpu
    HostName 10.0.0.5
    SetEnv TERM=xterm-256color FOO=bar
"#;
        let merged = upsert_remote_forward_in_text(inline_setenv, "gpu", 62354, &client).unwrap();
        assert_eq!(merged.matches("SetEnv ").count(), 1);
        assert!(merged.contains(&format!(
            "SetEnv TERM=xterm-256color FOO=bar LC_CURSOR_BYOK={}:{}",
            client.client_id, client.tunnel_port
        )));
        assert_eq!(
            parse_hosts(&merged, Some(62354), Some(&client), &empty)[0].status,
            RemoteSshStatus::Configured
        );

        let (unmerged, changed) =
            remove_remote_forward_in_text(&merged, "gpu", Some(62354)).unwrap();
        assert!(changed);
        assert!(unmerged.contains("SetEnv TERM=xterm-256color FOO=bar"));
        assert!(!unmerged.contains("LC_CURSOR_BYOK"));

        // Case C: Host * at bottom has SetEnv TERM=xterm-256color -> carried into Host gpu SetEnv so it isn't shadowed.
        let bottom_star = r#"Host gpu
    HostName 10.0.0.5

Host *
    SetEnv TERM=xterm-256color
"#;
        let carried = upsert_remote_forward_in_text(bottom_star, "gpu", 62354, &client).unwrap();
        assert!(carried.contains(&format!(
            "SetEnv TERM=xterm-256color LC_CURSOR_BYOK={}:{}",
            client.client_id, client.tunnel_port
        )));
        assert_eq!(
            parse_hosts(&carried, Some(62354), Some(&client), &empty)[0].status,
            RemoteSshStatus::Configured
        );
    }

    #[test]
    fn parses_hosts_and_detects_legacy_without_setenv_as_outdated() {
        let empty = HashSet::new();
        let client = ClientIdentity::from_ca_pem(SAMPLE_CA_PEM).unwrap();
        let hosts = parse_hosts(SAMPLE_SSH_CONFIG, Some(62354), Some(&client), &empty);
        assert_eq!(hosts.len(), 4);
        assert_eq!(hosts[0].alias, "new_server");
        assert_eq!(hosts[0].hostname.as_deref(), Some("192.168.1.104"));
        assert_eq!(hosts[0].forwarded_port, None);
        assert_eq!(hosts[0].status, RemoteSshStatus::Unconfigured);
        assert!(!hosts[0].cursor_used);

        assert_eq!(hosts[1].alias, "xingzhou");
        assert_eq!(hosts[1].forwarded_port, Some(50000));
        assert_eq!(hosts[1].status, RemoteSshStatus::Outdated);
        let hosts_same_legacy_port =
            parse_hosts(SAMPLE_SSH_CONFIG, Some(50000), Some(&client), &empty);
        assert_eq!(hosts_same_legacy_port[1].status, RemoteSshStatus::Outdated);
    }

    #[test]
    fn upsert_and_remove_preserve_existing_forwards_bare_host_and_detect_client_change() {
        let empty = HashSet::new();
        let client_a = ClientIdentity::from_ca_pem(SAMPLE_CA_PEM).unwrap();
        let client_b = ClientIdentity::from_ca_pem(OTHER_CA_PEM).unwrap();

        let updated =
            upsert_remote_forward_in_text(SAMPLE_SSH_CONFIG, "new_server", 62354, &client_a)
                .unwrap();
        assert!(updated.contains("RemoteForward 7890 127.0.0.1:7897"));
        assert!(updated.contains(&format!(
            "# cursor-byok-remote-proxy\n    RemoteForward {} 127.0.0.1:62354\n    SetEnv LC_CURSOR_BYOK={}:{}",
            client_a.tunnel_port, client_a.client_id, client_a.tunnel_port
        )));

        let hosts = parse_hosts(&updated, Some(62354), Some(&client_a), &empty);
        assert_eq!(hosts[0].status, RemoteSshStatus::Configured);
        assert_eq!(hosts[0].forwarded_port, Some(62354));

        // If CA regenerated (different client identity), host is marked Outdated.
        let hosts_other_ca = parse_hosts(&updated, Some(62354), Some(&client_b), &empty);
        assert_eq!(hosts_other_ca[0].status, RemoteSshStatus::Outdated);

        // Re-running with a new local proxy port replaces in-place without duplicating.
        let rotated =
            upsert_remote_forward_in_text(&updated, "new_server", 63000, &client_a).unwrap();
        assert!(!rotated.contains("127.0.0.1:62354"));
        assert!(rotated.contains(&format!(
            "RemoteForward {} 127.0.0.1:63000",
            client_a.tunnel_port
        )));
        assert_eq!(rotated.matches("LC_CURSOR_BYOK=").count(), 1);
        assert!(rotated.contains("RemoteForward 7890 127.0.0.1:7897"));

        // Removing deletes comment + RemoteForward + SetEnv and keeps 7890 intact.
        let (removed, changed) =
            remove_remote_forward_in_text(&rotated, "new_server", Some(63000)).unwrap();
        assert!(changed);
        assert!(!removed.contains("63000"));
        assert!(!removed.contains("LC_CURSOR_BYOK"));
        assert!(!removed.contains("cursor-byok-remote-proxy"));
        assert!(removed.contains("RemoteForward 7890 127.0.0.1:7897"));

        // Removing a pre-existing bare `Host mybox` keeps the `Host mybox` line intact.
        let bare = "Host mybox\n";
        let bare_configured =
            upsert_remote_forward_in_text(bare, "mybox", 62354, &client_a).unwrap();
        let (bare_removed, changed) =
            remove_remote_forward_in_text(&bare_configured, "mybox", Some(62354)).unwrap();
        assert!(changed);
        assert_eq!(bare_removed, "Host mybox\n");

        // Removing an unknown host fails with host not found.
        assert!(remove_remote_forward_in_text(bare, "nonexistent", Some(62354)).is_err());
    }

    #[test]
    fn multi_alias_host_prepends_and_cleans_dedicated_block() {
        let empty = HashSet::new();
        let client = ClientIdentity::from_ca_pem(SAMPLE_CA_PEM).unwrap();
        let updated =
            upsert_remote_forward_in_text(SAMPLE_SSH_CONFIG, "alpha", 62354, &client).unwrap();
        let hosts = parse_hosts(&updated, Some(62354), Some(&client), &empty);
        let alpha = hosts.iter().find(|h| h.alias == "alpha").unwrap();
        let beta = hosts.iter().find(|h| h.alias == "beta").unwrap();
        assert_eq!(alpha.status, RemoteSshStatus::Configured);
        assert_eq!(beta.status, RemoteSshStatus::Unconfigured);

        let (removed, changed) =
            remove_remote_forward_in_text(&updated, "alpha", Some(62354)).unwrap();
        assert!(changed);
        assert!(!removed.contains(MANAGED_HOST_BLOCK_COMMENT));
        assert!(!removed.contains("LC_CURSOR_BYOK"));
        let hosts_after = parse_hosts(&removed, Some(62354), Some(&client), &empty);
        assert_eq!(
            hosts_after
                .iter()
                .find(|h| h.alias == "alpha")
                .unwrap()
                .status,
            RemoteSshStatus::Unconfigured
        );
    }

    #[test]
    fn rejects_unsafe_host_aliases() {
        for bad in [
            "",
            "-oProxyCommand=id",
            "*",
            "foo*",
            "a b",
            "foo\nbar",
            "a'b",
        ] {
            assert!(validate_alias(bad).is_err(), "{bad:?} must be rejected");
        }
    }

    #[test]
    fn remote_scripts_use_lock_portable_mode_prev_id_cleanup_and_proc_fallback() {
        let client = ClientIdentity::from_ca_pem(SAMPLE_CA_PEM).unwrap();
        let old = ClientIdentity::from_ca_pem(OTHER_CA_PEM).unwrap();
        let prev_ids = vec![old.client_id.clone()];
        let script = build_remote_install_script(
            &client,
            SAMPLE_CA_PEM,
            Some("d75487ccd82a5b04"),
            &prev_ids,
        )
        .unwrap();
        assert!(script.contains("CURSOR_BYOK_UNSUPPORTED_OS"));
        assert!(script.contains("CURSOR_BYOK_ENV_REJECTED"));
        assert!(script.contains("acquire_lock"));
        assert!(script.contains("trap cleanup_cb"));
        assert!(script.contains(&format!(".ca.{}.tmp.$$", client.client_id)));
        assert!(script.contains(&format!("clients/{}.crt", client.client_id)));
        assert!(script.contains(&old.client_id));
        assert!(script.contains("/proc/net/tcp"));
        assert!(script.contains("*,LC_CURSOR_BYOK,*)"));
        assert!(!script.contains("chmod --reference"));
        assert!(!script.contains("pkill"));
        assert!(script.contains(&format!(
            r#"stop_own_daemon "{} {}" "d75487ccd82a5b04""#,
            client.client_id, old.client_id
        )));

        // Untrusted account_hash values are sanitized to empty rather than interpolated.
        let sanitized =
            build_remote_install_script(&client, SAMPLE_CA_PEM, Some("bad; rm -rf /"), &[])
                .unwrap();
        assert!(sanitized.contains(&format!(r#"stop_own_daemon "{}" """#, client.client_id)));

        // Remove script cleans both current and previous client IDs and preserves teammates' profiles.
        let remove_script =
            build_remote_remove_script(Some(&client), Some("d75487ccd82a5b04"), &prev_ids);
        assert!(remove_script.contains("acquire_lock"));
        assert!(remove_script.contains(&old.client_id));
        assert!(!remove_script.contains("chmod --reference"));
        assert!(!remove_script.contains("pkill"));
        assert!(remove_script.contains(r#"if [ ! -d "$HOME/.cursor-byok/clients" ]; then"#));
        assert!(build_remote_install_script(&client, "not-a-cert", None, &[]).is_err());
    }

    #[test]
    fn detects_cursor_used_hosts_with_bom_ssh_url_ports_and_prioritizes_them() {
        let dir = tempfile::tempdir().unwrap();
        let molten_dir = dir.path().join("molten");
        let user_dir = dir.path().join("User");
        fs::create_dir_all(&molten_dir).unwrap();
        fs::create_dir_all(&user_dir).unwrap();

        fs::write(
            molten_dir.join("ssh-hosts.json"),
            "\u{FEFF}[{\"host\": \"ssh://root@beta:2222\", \"folders\": [\"/opt\"]}, {\"host\": \"root@alpha:22\"}]",
        )
        .unwrap();
        fs::write(
            user_dir.join("settings.json"),
            r#"{
              // JSONC comment
              "remote.SSH.remotePlatform": {
                "new_server": "linux",
              }
            }"#,
        )
        .unwrap();

        let cursor_hosts = cursor_ssh_hosts_in(dir.path());
        assert!(cursor_hosts.contains("beta"));
        assert!(cursor_hosts.contains("alpha"));
        assert!(cursor_hosts.contains("new_server"));
        assert!(!cursor_hosts.contains("gitee"));

        let client = ClientIdentity::from_ca_pem(SAMPLE_CA_PEM).unwrap();
        let ssh_config = dir.path().join("ssh_config");
        fs::write(
            &ssh_config,
            format!(
                r#"Host gitee
    HostName gitee.com

Host new_server
    HostName 192.168.1.104

Host xingzhou
    HostName 120.26.169.212
    # cursor-byok-remote-proxy
    RemoteForward 50000 127.0.0.1:50000

Host alpha
    HostName 10.0.0.2
    # cursor-byok-remote-proxy
    RemoteForward {tp} 127.0.0.1:62354
    SetEnv LC_CURSOR_BYOK={cid}:{tp}
"#,
                tp = client.tunnel_port,
                cid = client.client_id
            ),
        )
        .unwrap();

        let listed =
            list_hosts_with_cursor_set(&ssh_config, Some(62354), Some(&client), &cursor_hosts)
                .unwrap();
        let aliases: Vec<&str> = listed.iter().map(|h| h.alias.as_str()).collect();
        // outdated (xingzhou) -> configured (alpha) -> cursor_used unconfigured (new_server) -> other unconfigured (gitee)
        assert_eq!(aliases, vec!["xingzhou", "alpha", "new_server", "gitee"]);
        assert!(!listed[0].cursor_used);
        assert!(listed[1].cursor_used);
        assert!(listed[2].cursor_used);
        assert!(!listed[3].cursor_used);
    }
}
