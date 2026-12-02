use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use rand::Rng as _;
use rand::distr::Alphanumeric;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

use crate::error::{AppError, AppResult, sanitize_error_message};
use crate::models::{ProxyConfig, ProxyMode};

const TELEGRAM_PAC_PROBE_URL: &str = "https://149.154.167.50:443";
const PAC_RESOLUTION_TIMEOUT: Duration = Duration::from_millis(500);
const RELAY_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_CONNECT_RESPONSE_BYTES: usize = 16 * 1024;
const RELAY_CREDENTIAL_LEN: usize = 24;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RawSystemProxySettings {
    pub proxy_enable: bool,
    pub proxy_server: Option<String>,
    pub proxy_override: Option<String>,
    pub auto_config_url: Option<String>,
    pub auto_detect: bool,
}

pub trait SystemProxyReader: Send + Sync {
    fn read_wininet_registry(&self) -> AppResult<Option<RawSystemProxySettings>>;
    fn read_winhttp_ie_config(&self) -> AppResult<Option<RawSystemProxySettings>>;
    fn read_env_proxy(&self) -> Option<String>;

    /// Bounded, non-blocking PAC lookup for a target Telegram endpoint.
    /// Returns raw PAC directive string like `"PROXY 127.0.0.1:7890; DIRECT"` or `None`.
    fn resolve_pac_directive(
        &self,
        auto_config_url: Option<&str>,
        auto_detect: bool,
        target_url: &str,
    ) -> AppResult<Option<String>>;
}

#[derive(Clone, PartialEq, Eq)]
pub enum ProxyEndpoint {
    Socks5 {
        host: String,
        port: u16,
        username: Option<String>,
        password: Option<Zeroizing<String>>,
    },
    HttpConnect {
        host: String,
        port: u16,
        username: Option<String>,
        password: Option<Zeroizing<String>>,
    },
}

impl ProxyEndpoint {
    pub fn host(&self) -> &str {
        match self {
            Self::Socks5 { host, .. } | Self::HttpConnect { host, .. } => host,
        }
    }

    pub fn port(&self) -> u16 {
        match self {
            Self::Socks5 { port, .. } | Self::HttpConnect { port, .. } => *port,
        }
    }

    pub fn host_port(&self) -> String {
        format_host_port(self.host(), self.port())
    }

    /// Credential-free display label safe for logs, UI diagnostics, and errors.
    pub fn redacted_label(&self) -> String {
        match self {
            Self::Socks5 { host, port, .. } => {
                format!("socks5://{}", format_host_port(host, *port))
            }
            Self::HttpConnect { host, port, .. } => {
                format!("http://{}", format_host_port(host, *port))
            }
        }
    }

    fn to_socks5_url(&self) -> AppResult<String> {
        let Self::Socks5 {
            host,
            port,
            username,
            password,
        } = self
        else {
            return Err(AppError::ProxyConfig(
                "internal error: expected SOCKS5 proxy endpoint".to_string(),
            ));
        };
        let authority = format_host_port(host, *port);
        match (username, password) {
            (Some(user), Some(pass)) if !user.is_empty() => Ok(format!(
                "socks5://{}:{}@{authority}",
                encode_userinfo_component(user),
                encode_userinfo_component(pass)
            )),
            (Some(user), None) if !user.is_empty() => Ok(format!(
                "socks5://{}@{authority}",
                encode_userinfo_component(user)
            )),
            (_, Some(_)) => Err(AppError::ProxyConfig(
                "SOCKS5 proxy password requires a non-empty username".to_string(),
            )),
            _ => Ok(format!("socks5://{authority}")),
        }
    }
}

impl fmt::Debug for ProxyEndpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Socks5 {
                host,
                port,
                username,
                password,
            } => f
                .debug_struct("Socks5")
                .field("host", host)
                .field("port", port)
                .field("has_auth", &(username.is_some() || password.is_some()))
                .finish(),
            Self::HttpConnect {
                host,
                port,
                username,
                password,
            } => f
                .debug_struct("HttpConnect")
                .field("host", host)
                .field("port", port)
                .field("has_auth", &(username.is_some() || password.is_some()))
                .finish(),
        }
    }
}

/// RAII guard owning the in-process authenticated localhost SOCKS5-to-HTTP-CONNECT relay.
///
/// Dropping this guard cancels all active tunnel streams and aborts the accept loop.
pub struct LoopbackTunnelGuard {
    local_addr: SocketAddr,
    cancel: CancellationToken,
    accept_abort: tokio::task::AbortHandle,
    last_error: Arc<Mutex<Option<String>>>,
}

impl LoopbackTunnelGuard {
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub fn last_error(&self) -> Option<String> {
        self.last_error
            .lock()
            .ok()
            .and_then(|guard| guard.clone())
    }
}

impl fmt::Debug for LoopbackTunnelGuard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LoopbackTunnelGuard")
            .field("local_addr", &self.local_addr)
            .field("cancelled", &self.cancel.is_cancelled())
            .finish()
    }
}

impl Drop for LoopbackTunnelGuard {
    fn drop(&mut self) {
        self.cancel.cancel();
        self.accept_abort.abort();
    }
}

pub struct ResolvedProxy {
    /// Passed to `grammers_mtsender::ConnectionParams::proxy_url`. Never log this field.
    pub proxy_url: Option<String>,
    pub relay_guard: Option<LoopbackTunnelGuard>,
    /// Credential-free diagnostic label.
    pub effective_label: String,
}

impl fmt::Debug for ResolvedProxy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResolvedProxy")
            .field("has_proxy_url", &self.proxy_url.is_some())
            .field("has_relay_guard", &self.relay_guard.is_some())
            .field("effective_label", &self.effective_label)
            .finish()
    }
}

#[derive(Debug, Default)]
pub struct WindowsSystemProxyReader;

impl SystemProxyReader for WindowsSystemProxyReader {
    fn read_wininet_registry(&self) -> AppResult<Option<RawSystemProxySettings>> {
        read_wininet_registry_impl()
    }

    fn read_winhttp_ie_config(&self) -> AppResult<Option<RawSystemProxySettings>> {
        read_winhttp_ie_config_impl()
    }

    fn read_env_proxy(&self) -> Option<String> {
        read_env_proxy_impl()
    }

    fn resolve_pac_directive(
        &self,
        auto_config_url: Option<&str>,
        auto_detect: bool,
        target_url: &str,
    ) -> AppResult<Option<String>> {
        if let Some(url) = auto_config_url
            && let Some(path) = parse_file_url_to_path(url)
            && let Ok(script) = std::fs::read_to_string(&path)
            && let Some(directive) = extract_simple_pac_directives(&script)
        {
            return Ok(Some(directive));
        }
        resolve_winhttp_pac_impl(auto_config_url, auto_detect, target_url)
    }
}

pub async fn resolve_proxy(
    config: &ProxyConfig,
    cancel: &CancellationToken,
) -> AppResult<ResolvedProxy> {
    let reader: Arc<dyn SystemProxyReader> = Arc::new(WindowsSystemProxyReader);
    resolve_proxy_with_reader(config, reader, cancel).await
}

pub async fn resolve_proxy_with_reader(
    config: &ProxyConfig,
    reader: Arc<dyn SystemProxyReader>,
    cancel: &CancellationToken,
) -> AppResult<ResolvedProxy> {
    if cancel.is_cancelled() {
        return Err(AppError::Cancelled);
    }

    match config.mode {
        ProxyMode::Direct => Ok(ResolvedProxy {
            proxy_url: None,
            relay_guard: None,
            effective_label: "direct".to_string(),
        }),
        ProxyMode::Custom => {
            let raw_url = config
                .custom_url
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    AppError::ProxyConfig("custom proxy URL cannot be empty".to_string())
                })?;
            let endpoint = parse_proxy_url(raw_url)?;
            activate_endpoint(endpoint, cancel).await
        }
        ProxyMode::System => {
            let endpoint = resolve_system_endpoint(reader, cancel).await?;
            match endpoint {
                Some(ep) => activate_endpoint(ep, cancel).await,
                None => Ok(ResolvedProxy {
                    proxy_url: None,
                    relay_guard: None,
                    effective_label: "direct".to_string(),
                }),
            }
        }
    }
}

async fn resolve_system_endpoint(
    reader: Arc<dyn SystemProxyReader>,
    cancel: &CancellationToken,
) -> AppResult<Option<ProxyEndpoint>> {
    let wininet = reader.read_wininet_registry()?;
    let winhttp = match &wininet {
        None => reader.read_winhttp_ie_config()?,
        Some(inet) if !inet.proxy_enable && inet.auto_config_url.is_none() => {
            reader.read_winhttp_ie_config()?
        }
        _ => None,
    };

    let merged = merge_system_settings(wininet, winhttp);

    if let Some(settings) = merged {
        if settings.proxy_enable
            && let Some(server) = settings
                .proxy_server
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            if should_bypass_proxy(settings.proxy_override.as_deref()) {
                return Ok(None);
            }
            return parse_windows_proxy_server(server).map(Some);
        }

        if settings.auto_config_url.is_some() || settings.auto_detect {
            let auto_url = settings.auto_config_url.clone();
            let auto_detect = settings.auto_detect;
            let reader_clone = Arc::clone(&reader);

            let mut pac_task = tokio::task::spawn_blocking(move || {
                reader_clone.resolve_pac_directive(
                    auto_url.as_deref(),
                    auto_detect,
                    TELEGRAM_PAC_PROBE_URL,
                )
            });

            let pac_res = tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(AppError::Cancelled),
                res = tokio::time::timeout(PAC_RESOLUTION_TIMEOUT, &mut pac_task) => res,
            };

            if let Ok(Ok(Ok(Some(directive)))) = pac_res
                && let Some(ep) = parse_pac_directive(&directive)?
            {
                return Ok(Some(ep));
            }
        }
    }

    if let Some(env_raw) = reader.read_env_proxy() {
        let trimmed = env_raw.trim();
        if !trimmed.is_empty() {
            return parse_proxy_url(trimmed).map(Some);
        }
    }

    Ok(None)
}

fn merge_system_settings(
    wininet: Option<RawSystemProxySettings>,
    winhttp: Option<RawSystemProxySettings>,
) -> Option<RawSystemProxySettings> {
    match (wininet, winhttp) {
        (None, None) => None,
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (Some(mut a), Some(b)) => {
            if !a.proxy_enable && b.proxy_enable {
                a.proxy_enable = true;
                if a.proxy_server.is_none() {
                    a.proxy_server = b.proxy_server;
                }
                if a.proxy_override.is_none() {
                    a.proxy_override = b.proxy_override;
                }
            }
            if a.auto_config_url.is_none() {
                a.auto_config_url = b.auto_config_url;
            }
            a.auto_detect = a.auto_detect || b.auto_detect;
            Some(a)
        }
    }
}

async fn activate_endpoint(
    endpoint: ProxyEndpoint,
    cancel: &CancellationToken,
) -> AppResult<ResolvedProxy> {
    if cancel.is_cancelled() {
        return Err(AppError::Cancelled);
    }

    let effective_label = endpoint.redacted_label();
    match endpoint {
        ProxyEndpoint::Socks5 { .. } => {
            let proxy_url = endpoint.to_socks5_url()?;
            Ok(ResolvedProxy {
                proxy_url: Some(proxy_url),
                relay_guard: None,
                effective_label,
            })
        }
        ProxyEndpoint::HttpConnect {
            host,
            port,
            username,
            password,
        } => {
            let (relay_url, guard) =
                start_loopback_http_connect_relay(host, port, username, password, cancel).await?;
            Ok(ResolvedProxy {
                proxy_url: Some(relay_url),
                relay_guard: Some(guard),
                effective_label,
            })
        }
    }
}

/// Evaluates Windows `ProxyOverride` rules for Telegram public DC endpoints.
///
/// Local/intranet patterns (`<local>`, `localhost`, `127.*`, `10.*`, `192.168.*`, `172.16-31.*`)
/// are ignored because Telegram MTProto DCs live on public IPs.
pub fn should_bypass_proxy(proxy_override: Option<&str>) -> bool {
    let Some(raw) = proxy_override else {
        return false;
    };

    for entry in raw.split([';', ',', ' ', '\t']).map(str::trim) {
        if entry.is_empty() {
            continue;
        }
        let lower = entry.to_ascii_lowercase();
        if lower == "*" {
            return true;
        }
        if lower == "<local>"
            || lower == "localhost"
            || lower.starts_with("127.")
            || lower.starts_with("10.")
            || lower.starts_with("192.168.")
            || is_rfc1918_172_pattern(&lower)
            || lower.starts_with("[::1]")
            || lower == "::1"
        {
            continue;
        }
        if wildcard_match(&lower, "149.154.167.50") || wildcard_match(&lower, "91.108.56.100") {
            return true;
        }
    }
    false
}

fn is_rfc1918_172_pattern(pattern: &str) -> bool {
    if let Some(rest) = pattern.strip_prefix("172.")
        && let Some((second, _)) = rest.split_once('.')
        && let Ok(octet) = second.parse::<u8>()
    {
        return (16..=31).contains(&octet);
    }
    false
}

fn wildcard_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star_pi, mut star_ti) = (None, 0usize);

    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_pi = Some(pi);
            star_ti = ti;
            pi += 1;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

/// Parses Windows `ProxyServer` strings (`host:port`, `[::1]:port`, `http=...;https=...;socks=...`, or URL).
pub fn parse_windows_proxy_server(raw: &str) -> AppResult<ProxyEndpoint> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(AppError::ProxyConfig(
            "system ProxyServer value is empty".to_string(),
        ));
    }

    let is_protocol_map = match (trimmed.find("://"), trimmed.find('=')) {
        (Some(scheme_idx), Some(eq_idx)) => eq_idx < scheme_idx,
        (None, Some(_)) => true,
        _ => false,
    };

    if !is_protocol_map {
        return parse_proxy_url(trimmed);
    }

    let mut socks5_candidate: Option<&str> = None;
    let mut socks_candidate: Option<&str> = None;
    let mut https_candidate: Option<&str> = None;
    let mut http_candidate: Option<&str> = None;

    for part in trimmed.split(';') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let Some((key_raw, val_raw)) = part.split_once('=') else {
            continue;
        };
        let key = key_raw.trim().to_ascii_lowercase();
        let val = val_raw.trim();
        if val.is_empty() {
            continue;
        }
        match key.as_str() {
            "socks5" if socks5_candidate.is_none() => socks5_candidate = Some(val),
            "socks" if socks_candidate.is_none() => socks_candidate = Some(val),
            "https" if https_candidate.is_none() => https_candidate = Some(val),
            "http" if http_candidate.is_none() => http_candidate = Some(val),
            _ => {}
        }
    }

    let chosen = socks5_candidate
        .map(|v| ("socks5", v))
        .or_else(|| socks_candidate.map(|v| ("socks", v)))
        .or_else(|| https_candidate.map(|v| ("https", v)))
        .or_else(|| http_candidate.map(|v| ("http", v)));

    let Some((proto, val)) = chosen else {
        return Err(AppError::ProxyConfig(
            "system ProxyServer did not contain a supported proxy entry".to_string(),
        ));
    };

    if val.contains("://") {
        parse_proxy_url(val)
    } else {
        let (host, port) = parse_host_port(val)?;
        match proto {
            "socks5" | "socks" => Ok(ProxyEndpoint::Socks5 {
                host,
                port,
                username: None,
                password: None,
            }),
            _ => Ok(ProxyEndpoint::HttpConnect {
                host,
                port,
                username: None,
                password: None,
            }),
        }
    }
}

/// Parses a `Custom` or environment proxy URL.
///
/// Both `http://` and `https://` (as well as bare `host:port`) map to `ProxyEndpoint::HttpConnect`,
/// routed via the in-process authenticated SOCKS5-to-HTTP-CONNECT relay.
/// `socks5://` and `socks://` map to `ProxyEndpoint::Socks5`.
pub fn parse_proxy_url(raw: &str) -> AppResult<ProxyEndpoint> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(AppError::ProxyConfig("proxy URL cannot be empty".to_string()));
    }
    if trimmed.contains(['\r', '\n', '\0']) {
        return Err(AppError::ProxyConfig(
            "proxy URL contains invalid control characters".to_string(),
        ));
    }

    let Some((scheme_raw, rest)) = trimmed.split_once("://") else {
        if trimmed.contains('/') || trimmed.contains('?') || trimmed.contains('#') {
            return Err(AppError::ProxyConfig(
                "invalid proxy address: unexpected path or query component".to_string(),
            ));
        }
        let (host, port) = parse_host_port(trimmed)?;
        return Ok(ProxyEndpoint::HttpConnect {
            host,
            port,
            username: None,
            password: None,
        });
    };

    let scheme = scheme_raw.trim().to_ascii_lowercase();
    enum SchemeKind {
        Socks5,
        HttpConnect,
    }
    let kind = match scheme.as_str() {
        "socks5" | "socks" => SchemeKind::Socks5,
        "http" | "https" => SchemeKind::HttpConnect,
        "socks4" | "socks4a" => {
            return Err(AppError::ProxyConfig(
                "SOCKS4/SOCKS4a proxies are not supported; use socks5:// or http://".to_string(),
            ));
        }
        _ => {
            let is_safe_scheme_token = !scheme.is_empty()
                && scheme.len() <= 16
                && scheme
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'));
            if is_safe_scheme_token {
                return Err(AppError::ProxyConfig(format!(
                    "unsupported proxy scheme '{scheme}'; use socks5://, http://, or https://"
                )));
            }
            return Err(AppError::ProxyConfig(
                "unsupported proxy scheme; use socks5://, http://, or https://".to_string(),
            ));
        }
    };

    if rest.contains(['?', '#']) {
        return Err(AppError::ProxyConfig(
            "proxy URL must not contain query or fragment components".to_string(),
        ));
    }

    let authority_raw = match rest.find('/') {
        Some(slash_idx) => {
            let path = &rest[slash_idx..];
            if path != "/" {
                return Err(AppError::ProxyConfig(
                    "proxy URL must not contain a non-empty path".to_string(),
                ));
            }
            &rest[..slash_idx]
        }
        None => rest,
    };

    if authority_raw.is_empty() {
        return Err(AppError::ProxyConfig(
            "proxy URL has an empty host".to_string(),
        ));
    }

    let (username, password, host_port_raw) = match authority_raw.rsplit_once('@') {
        Some((userinfo, hp)) => {
            let (raw_user, raw_pass) = match userinfo.split_once(':') {
                Some((u, p)) => (u, Some(p)),
                None => (userinfo, None),
            };
            let decoded_user = percent_decode_strict(raw_user)?;
            let decoded_pass = match raw_pass {
                Some(p) => Some(Zeroizing::new(percent_decode_strict(p)?)),
                None => None,
            };
            if decoded_user.contains(['\r', '\n', '\0'])
                || decoded_pass
                    .as_ref()
                    .is_some_and(|p| p.contains(['\r', '\n', '\0']))
            {
                return Err(AppError::ProxyConfig(
                    "proxy credentials contain invalid control characters".to_string(),
                ));
            }
            if matches!(kind, SchemeKind::Socks5) && decoded_user.is_empty() && decoded_pass.is_some()
            {
                return Err(AppError::ProxyConfig(
                    "SOCKS5 proxy password requires a non-empty username".to_string(),
                ));
            }
            let user_opt = if decoded_pass.is_some() || !decoded_user.is_empty() {
                Some(decoded_user)
            } else {
                None
            };
            (user_opt, decoded_pass, hp)
        }
        None => (None, None, authority_raw),
    };

    let (host, port) = parse_host_port(host_port_raw)?;
    Ok(match kind {
        SchemeKind::Socks5 => ProxyEndpoint::Socks5 {
            host,
            port,
            username,
            password,
        },
        SchemeKind::HttpConnect => ProxyEndpoint::HttpConnect {
            host,
            port,
            username,
            password,
        },
    })
}

fn parse_host_port(raw: &str) -> AppResult<(String, u16)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(AppError::ProxyConfig(
            "proxy host and port cannot be empty".to_string(),
        ));
    }

    if let Some(after_open) = trimmed.strip_prefix('[') {
        let Some((ipv6_raw, rest)) = after_open.split_once(']') else {
            return Err(AppError::ProxyConfig(
                "malformed IPv6 proxy address: missing closing ']'".to_string(),
            ));
        };
        let port_str = rest.strip_prefix(':').ok_or_else(|| {
            AppError::ProxyConfig("proxy address must specify a :port".to_string())
        })?;
        let ipv6_addr: Ipv6Addr = ipv6_raw.parse().map_err(|_| {
            AppError::ProxyConfig("invalid IPv6 address in proxy configuration".to_string())
        })?;
        let port = parse_nonzero_port(port_str)?;
        return Ok((ipv6_addr.to_string(), port));
    }

    let Some((host_raw, port_str)) = trimmed.rsplit_once(':') else {
        return Err(AppError::ProxyConfig(
            "proxy address must include :port".to_string(),
        ));
    };

    let host = host_raw.trim();
    if host.is_empty()
        || host.contains(':')
        || host.contains('=')
        || host.contains(char::is_whitespace)
        || host.contains(['/', '\\', '@', '\r', '\n', '\0'])
    {
        return Err(AppError::ProxyConfig(
            "invalid hostname in proxy configuration".to_string(),
        ));
    }

    let port = parse_nonzero_port(port_str)?;
    Ok((host.to_string(), port))
}

fn parse_nonzero_port(raw: &str) -> AppResult<u16> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return Err(AppError::ProxyConfig(
            "proxy port must be a valid integer between 1 and 65535".to_string(),
        ));
    }
    let port: u16 = trimmed.parse().map_err(|_| {
        AppError::ProxyConfig(
            "proxy port must be a valid integer between 1 and 65535".to_string(),
        )
    })?;
    if port == 0 {
        return Err(AppError::ProxyConfig(
            "proxy port cannot be 0".to_string(),
        ));
    }
    Ok(port)
}

fn percent_decode_strict(input: &str) -> AppResult<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return Err(AppError::ProxyConfig(
                    "malformed percent-encoding in proxy credentials".to_string(),
                ));
            }
            let hi = hex_nibble(bytes[i + 1]).ok_or_else(|| {
                AppError::ProxyConfig(
                    "malformed percent-encoding in proxy credentials".to_string(),
                )
            })?;
            let lo = hex_nibble(bytes[i + 2]).ok_or_else(|| {
                AppError::ProxyConfig(
                    "malformed percent-encoding in proxy credentials".to_string(),
                )
            })?;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_err(|_| {
        AppError::ProxyConfig("proxy credentials must be valid UTF-8".to_string())
    })
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn encode_userinfo_component(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for byte in raw.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(*byte as char);
        } else {
            use std::fmt::Write as _;
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

fn format_host_port(host: &str, port: u16) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

/// Parses WinHTTP / PAC `FindProxyForURL` directive chains (e.g. `"SOCKS5 127.0.0.1:7891; PROXY 127.0.0.1:7890; DIRECT"`).
pub fn parse_pac_directive(directive: &str) -> AppResult<Option<ProxyEndpoint>> {
    for clause in directive.split(';') {
        let clause = clause.trim();
        if clause.is_empty() {
            continue;
        }
        let mut parts = clause.split_whitespace();
        let Some(kind) = parts.next() else {
            continue;
        };
        let kind_upper = kind.to_ascii_uppercase();
        if kind_upper == "DIRECT" {
            return Ok(None);
        }
        let Some(addr) = parts.next() else {
            if clause.contains('=')
                && let Ok(ep) = parse_windows_proxy_server(clause)
            {
                return Ok(Some(ep));
            }
            continue;
        };
        match kind_upper.as_str() {
            "SOCKS5" | "SOCKS" => {
                if addr.contains('=') {
                    if let Ok(ep) = parse_windows_proxy_server(addr) {
                        return Ok(Some(ep));
                    }
                } else if let Ok((host, port)) = parse_host_port(addr) {
                    return Ok(Some(ProxyEndpoint::Socks5 {
                        host,
                        port,
                        username: None,
                        password: None,
                    }));
                }
            }
            "PROXY" | "HTTP" | "HTTPS" => {
                if addr.contains('=') {
                    if let Ok(ep) = parse_windows_proxy_server(addr) {
                        return Ok(Some(ep));
                    }
                } else if let Ok((host, port)) = parse_host_port(addr) {
                    return Ok(Some(ProxyEndpoint::HttpConnect {
                        host,
                        port,
                        username: None,
                        password: None,
                    }));
                }
            }
            _ => {}
        }
    }
    Ok(None)
}

/// Pure-Rust extractor for simple `file://` PAC scripts returning quoted `PROXY`/`SOCKS5`/`SOCKS`/`DIRECT` strings.
pub fn extract_simple_pac_directives(script_body: &str) -> Option<String> {
    let cleaned = strip_js_comments(script_body);
    let mut quoted_literals = Vec::new();
    let bytes = cleaned.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let quote = bytes[i];
        if quote == b'"' || quote == b'\'' {
            let start = i + 1;
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    i += 2;
                    continue;
                }
                if bytes[i] == quote {
                    let literal = cleaned[start..i].trim();
                    if !literal.is_empty() {
                        quoted_literals.push(literal.to_string());
                    }
                    break;
                }
                i += 1;
            }
        }
        i += 1;
    }

    for literal in quoted_literals {
        let upper = literal.to_ascii_uppercase();
        if upper.contains("PROXY ") || upper.contains("SOCKS5 ") || upper.contains("SOCKS ") {
            return Some(literal);
        }
    }
    None
}

fn strip_js_comments(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let chars: Vec<char> = input.chars().collect();
    let mut i = 0;
    let mut in_quote: Option<char> = None;

    while i < chars.len() {
        let c = chars[i];
        if let Some(q) = in_quote {
            out.push(c);
            if c == '\\' && i + 1 < chars.len() {
                i += 1;
                out.push(chars[i]);
            } else if c == q {
                in_quote = None;
            }
            i += 1;
            continue;
        }

        if c == '"' || c == '\'' {
            in_quote = Some(c);
            out.push(c);
            i += 1;
            continue;
        }

        if c == '/' && i + 1 < chars.len() && chars[i + 1] == '/' {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }

        if c == '/' && i + 1 < chars.len() && chars[i + 1] == '*' {
            i += 2;
            while i + 1 < chars.len() && !(chars[i] == '*' && chars[i + 1] == '/') {
                i += 1;
            }
            i = (i + 2).min(chars.len());
            continue;
        }

        out.push(c);
        i += 1;
    }
    out
}

fn parse_file_url_to_path(raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim();
    let rest = trimmed
        .strip_prefix("file://")
        .or_else(|| trimmed.strip_prefix("FILE://"))?;
    let path_part = if let Some(after_local) = rest.strip_prefix("localhost/") {
        after_local
    } else if let Some(after_slash) = rest.strip_prefix('/') {
        after_slash
    } else {
        rest
    };
    let decoded = percent_decode_strict(path_part).ok()?;
    #[cfg(windows)]
    let normalized = decoded.replace('/', "\\");
    #[cfg(not(windows))]
    let normalized = format!("/{decoded}");
    Some(PathBuf::from(normalized))
}

async fn start_loopback_http_connect_relay(
    upstream_host: String,
    upstream_port: u16,
    upstream_user: Option<String>,
    upstream_pass: Option<Zeroizing<String>>,
    cancel: &CancellationToken,
) -> AppResult<(String, LoopbackTunnelGuard)> {
    let listener = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0)))
        .await
        .map_err(|e| {
            AppError::ProxyConfig(format!("failed to bind local SOCKS5 relay socket: {e}"))
        })?;
    let local_addr = listener.local_addr().map_err(|e| {
        AppError::ProxyConfig(format!(
            "failed to inspect local SOCKS5 relay address: {e}"
        ))
    })?;

    let relay_user = generate_alphanumeric_secret(RELAY_CREDENTIAL_LEN);
    let relay_pass = Zeroizing::new(generate_alphanumeric_secret(RELAY_CREDENTIAL_LEN));
    let relay_url = format!("socks5://{relay_user}:{}@{local_addr}", relay_pass.as_str());

    let relay_cancel = cancel.child_token();
    let loop_cancel = relay_cancel.clone();
    let last_error = Arc::new(Mutex::new(None));
    let loop_error = Arc::clone(&last_error);

    let accept_handle = tokio::spawn(async move {
        let mut connections = JoinSet::new();
        loop {
            while connections.try_join_next().is_some() {}
            tokio::select! {
                biased;
                _ = loop_cancel.cancelled() => {
                    connections.abort_all();
                    break;
                }
                Some(_) = connections.join_next(), if !connections.is_empty() => {}
                accept_res = listener.accept() => {
                    match accept_res {
                        Ok((stream, _peer_addr)) => {
                            let conn_cancel = loop_cancel.clone();
                            let u_host = upstream_host.clone();
                            let u_user = upstream_user.clone();
                            let u_pass = upstream_pass.clone();
                            let r_user = relay_user.clone();
                            let r_pass = relay_pass.clone();
                            let err_slot = Arc::clone(&loop_error);
                            connections.spawn(async move {
                                if let Err(err) = handle_socks5_client(
                                    stream,
                                    &r_user,
                                    &r_pass,
                                    &u_host,
                                    upstream_port,
                                    u_user.as_deref(),
                                    u_pass.as_deref().map(String::as_str),
                                    conn_cancel,
                                    err_slot,
                                ).await {
                                    tracing::debug!(error = %sanitize_error_message(&err.to_string()), "loopback proxy tunnel closed");
                                }
                            });
                        }
                        Err(_) => break,
                    }
                }
            }
        }
    });

    Ok((
        relay_url,
        LoopbackTunnelGuard {
            local_addr,
            cancel: relay_cancel,
            accept_abort: accept_handle.abort_handle(),
            last_error,
        },
    ))
}

fn generate_alphanumeric_secret(len: usize) -> String {
    let mut rng = rand::rng();
    (0..len)
        .map(|_| rng.sample(Alphanumeric) as char)
        .collect()
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    let max_len = a.len().max(b.len());
    let mut diff = a.len() ^ b.len();
    for i in 0..max_len {
        let ab = *a.get(i).unwrap_or(&0);
        let bb = *b.get(i).unwrap_or(&0);
        diff |= usize::from(ab ^ bb);
    }
    diff == 0
}

#[allow(clippy::too_many_arguments)]
async fn handle_socks5_client(
    mut client: TcpStream,
    relay_user: &str,
    relay_pass: &str,
    upstream_host: &str,
    upstream_port: u16,
    upstream_user: Option<&str>,
    upstream_pass: Option<&str>,
    cancel: CancellationToken,
    last_error: Arc<Mutex<Option<String>>>,
) -> AppResult<()> {
    let mut upstream = tokio::select! {
        biased;
        _ = cancel.cancelled() => return Err(AppError::Cancelled),
        res = tokio::time::timeout(
            RELAY_HANDSHAKE_TIMEOUT,
            perform_socks5_connect_handshake(
                &mut client,
                relay_user,
                relay_pass,
                upstream_host,
                upstream_port,
                upstream_user,
                upstream_pass,
                &cancel,
                &last_error,
            ),
        ) => match res {
            Ok(inner) => inner?,
            Err(_) => {
                record_relay_error(&last_error, "HTTP CONNECT proxy handshake timed out".to_string());
                let _ = send_socks5_reply(&mut client, 0x06).await;
                return Err(AppError::ProxyConfig("HTTP CONNECT proxy handshake timed out".to_string()));
            }
        }
    };

    tokio::select! {
        biased;
        _ = cancel.cancelled() => {}
        _ = tokio::io::copy_bidirectional(&mut client, &mut upstream) => {}
    }

    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn perform_socks5_connect_handshake(
    client: &mut TcpStream,
    relay_user: &str,
    relay_pass: &str,
    upstream_host: &str,
    upstream_port: u16,
    upstream_user: Option<&str>,
    upstream_pass: Option<&str>,
    cancel: &CancellationToken,
    last_error: &Arc<Mutex<Option<String>>>,
) -> AppResult<TcpStream> {
    // 1. SOCKS5 Greeting
    let mut greeting = [0u8; 2];
    client.read_exact(&mut greeting).await?;
    if greeting[0] != 0x05 || greeting[1] == 0 {
        return Err(AppError::ProxyConfig(
            "invalid SOCKS5 greeting from local client".to_string(),
        ));
    }
    let mut methods = vec![0u8; usize::from(greeting[1])];
    client.read_exact(&mut methods).await?;
    if !methods.contains(&0x02) {
        let _ = client.write_all(&[0x05, 0xFF]).await;
        let _ = client.flush().await;
        return Err(AppError::ProxyConfig(
            "local SOCKS5 client did not offer username/password authentication".to_string(),
        ));
    }
    client.write_all(&[0x05, 0x02]).await?;
    client.flush().await?;

    // 2. RFC 1929 Username/Password Authentication
    let mut auth_hdr = [0u8; 2];
    client.read_exact(&mut auth_hdr).await?;
    if auth_hdr[0] != 0x01 || auth_hdr[1] == 0 {
        let _ = client.write_all(&[0x01, 0x01]).await;
        let _ = client.flush().await;
        return Err(AppError::ProxyConfig(
            "invalid RFC 1929 authentication header".to_string(),
        ));
    }
    let mut user_buf = vec![0u8; usize::from(auth_hdr[1])];
    client.read_exact(&mut user_buf).await?;

    let mut plen_buf = [0u8; 1];
    client.read_exact(&mut plen_buf).await?;
    if plen_buf[0] == 0 {
        let _ = client.write_all(&[0x01, 0x01]).await;
        let _ = client.flush().await;
        return Err(AppError::ProxyConfig(
            "empty password in RFC 1929 authentication".to_string(),
        ));
    }
    let mut pass_buf = Zeroizing::new(vec![0u8; usize::from(plen_buf[0])]);
    client.read_exact(&mut pass_buf).await?;

    let user_ok = constant_time_eq(&user_buf, relay_user.as_bytes());
    let pass_ok = constant_time_eq(&pass_buf, relay_pass.as_bytes());
    if !(user_ok && pass_ok) {
        let _ = client.write_all(&[0x01, 0x01]).await;
        let _ = client.flush().await;
        return Err(AppError::ProxyConfig(
            "loopback SOCKS5 relay authentication rejected".to_string(),
        ));
    }
    client.write_all(&[0x01, 0x00]).await?;
    client.flush().await?;

    // 3. SOCKS5 CONNECT Request
    let mut req_hdr = [0u8; 4];
    client.read_exact(&mut req_hdr).await?;
    if req_hdr[0] != 0x05 || req_hdr[2] != 0x00 {
        let _ = send_socks5_reply(client, 0x01).await;
        return Err(AppError::ProxyConfig(
            "invalid SOCKS5 request header".to_string(),
        ));
    }
    if req_hdr[1] != 0x01 {
        let _ = send_socks5_reply(client, 0x07).await;
        return Err(AppError::ProxyConfig(
            "unsupported SOCKS5 command (only CONNECT is supported)".to_string(),
        ));
    }

    let target_authority = match req_hdr[3] {
        0x01 => {
            let mut addr_port = [0u8; 6];
            client.read_exact(&mut addr_port).await?;
            let ip = Ipv4Addr::new(addr_port[0], addr_port[1], addr_port[2], addr_port[3]);
            let port = u16::from_be_bytes([addr_port[4], addr_port[5]]);
            if port == 0 {
                let _ = send_socks5_reply(client, 0x01).await;
                return Err(AppError::ProxyConfig(
                    "target port in SOCKS5 CONNECT cannot be 0".to_string(),
                ));
            }
            format!("{ip}:{port}")
        }
        0x03 => {
            let mut len_buf = [0u8; 1];
            client.read_exact(&mut len_buf).await?;
            if len_buf[0] == 0 {
                let _ = send_socks5_reply(client, 0x08).await;
                return Err(AppError::ProxyConfig(
                    "empty target domain in SOCKS5 CONNECT".to_string(),
                ));
            }
            let mut domain_buf = vec![0u8; usize::from(len_buf[0])];
            client.read_exact(&mut domain_buf).await?;
            let mut port_buf = [0u8; 2];
            client.read_exact(&mut port_buf).await?;
            let port = u16::from_be_bytes(port_buf);
            let Ok(domain) = String::from_utf8(domain_buf) else {
                let _ = send_socks5_reply(client, 0x08).await;
                return Err(AppError::ProxyConfig(
                    "non-UTF8 target domain in SOCKS5 CONNECT".to_string(),
                ));
            };
            if domain.is_empty()
                || domain.contains(['\r', '\n', '\0', '/'])
                || domain.contains(char::is_whitespace)
                || domain.chars().any(char::is_control)
            {
                let _ = send_socks5_reply(client, 0x08).await;
                return Err(AppError::ProxyConfig(
                    "invalid target domain in SOCKS5 CONNECT".to_string(),
                ));
            }
            if port == 0 {
                let _ = send_socks5_reply(client, 0x01).await;
                return Err(AppError::ProxyConfig(
                    "target port in SOCKS5 CONNECT cannot be 0".to_string(),
                ));
            }
            format_host_port(&domain, port)
        }
        0x04 => {
            let mut addr_port = [0u8; 18];
            client.read_exact(&mut addr_port).await?;
            let mut octets = [0u8; 16];
            octets.copy_from_slice(&addr_port[..16]);
            let ip = Ipv6Addr::from(octets);
            let port = u16::from_be_bytes([addr_port[16], addr_port[17]]);
            if port == 0 {
                let _ = send_socks5_reply(client, 0x01).await;
                return Err(AppError::ProxyConfig(
                    "target port in SOCKS5 CONNECT cannot be 0".to_string(),
                ));
            }
            format!("[{ip}]:{port}")
        }
        _ => {
            let _ = send_socks5_reply(client, 0x08).await;
            return Err(AppError::ProxyConfig(
                "unsupported SOCKS5 address type".to_string(),
            ));
        }
    };

    // 4. Connect to Upstream HTTP CONNECT Proxy
    let upstream_connect_target = format_host_port(upstream_host, upstream_port);
    let connect_res = tokio::select! {
        biased;
        _ = cancel.cancelled() => return Err(AppError::Cancelled),
        res = TcpStream::connect((upstream_host, upstream_port)) => res,
    };
    let mut upstream = match connect_res {
        Ok(s) => s,
        Err(err) => {
            let msg = format!("failed to connect to HTTP proxy {upstream_connect_target}: {err}");
            record_relay_error(last_error, msg.clone());
            let _ = send_socks5_reply(client, 0x05).await;
            return Err(AppError::ProxyConfig(msg));
        }
    };

    let mut connect_req = Zeroizing::new(format!(
        "CONNECT {target_authority} HTTP/1.1\r\nHost: {target_authority}\r\nProxy-Connection: Keep-Alive\r\n"
    ));
    if upstream_user.is_some() || upstream_pass.is_some() {
        let user = upstream_user.unwrap_or("");
        let pass = upstream_pass.unwrap_or("");
        let raw_pair = Zeroizing::new(format!("{user}:{pass}"));
        let encoded = Zeroizing::new(BASE64_STANDARD.encode(raw_pair.as_bytes()));
        connect_req.push_str("Proxy-Authorization: Basic ");
        connect_req.push_str(&encoded);
        connect_req.push_str("\r\n");
    }
    connect_req.push_str("\r\n");

    upstream.write_all(connect_req.as_bytes()).await?;
    upstream.flush().await?;

    // 5. Read HTTP/1.x CONNECT Response & Preserve Trailing Pipelined Bytes
    let mut resp_buf = Vec::with_capacity(512);
    let mut chunk = [0u8; 1024];
    let header_end = loop {
        if !is_http1x_prefix_or_partial(&resp_buf) {
            let msg = format!(
                "upstream proxy {upstream_connect_target} returned non-HTTP/1.x bytes (TLS-to-proxy is unsupported; use plaintext http:// CONNECT or socks5://)"
            );
            record_relay_error(last_error, msg.clone());
            let _ = send_socks5_reply(client, 0x01).await;
            return Err(AppError::ProxyConfig(msg));
        }

        if let Some(idx) = find_double_crlf(&resp_buf) {
            break idx + 4;
        }

        if resp_buf.len() >= MAX_CONNECT_RESPONSE_BYTES {
            let msg = format!(
                "upstream proxy {upstream_connect_target} response exceeded {MAX_CONNECT_RESPONSE_BYTES} bytes"
            );
            record_relay_error(last_error, msg.clone());
            let _ = send_socks5_reply(client, 0x01).await;
            return Err(AppError::ProxyConfig(msg));
        }

        let n = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(AppError::Cancelled),
            res = upstream.read(&mut chunk) => match res {
                Ok(n) => n,
                Err(err) => {
                    let msg = format!(
                        "upstream proxy {upstream_connect_target} failed during CONNECT handshake: {err}"
                    );
                    record_relay_error(last_error, msg.clone());
                    let _ = send_socks5_reply(client, 0x01).await;
                    return Err(AppError::ProxyConfig(msg));
                }
            },
        };
        if n == 0 {
            let msg = if !resp_buf.is_empty() && !is_http1x_prefix_or_partial(&resp_buf) {
                format!(
                    "upstream proxy {upstream_connect_target} returned non-HTTP/1.x response before closing (TLS-to-proxy is unsupported; use plaintext http:// CONNECT or socks5://)"
                )
            } else {
                format!(
                    "upstream proxy {upstream_connect_target} closed connection during CONNECT handshake"
                )
            };
            record_relay_error(last_error, msg.clone());
            let _ = send_socks5_reply(client, 0x01).await;
            return Err(AppError::ProxyConfig(msg));
        }
        resp_buf.extend_from_slice(&chunk[..n]);
    };

    let header_bytes = &resp_buf[..header_end];
    let trailing = &resp_buf[header_end..];
    if let Err(err) = validate_http_connect_response(header_bytes, &upstream_connect_target) {
        record_relay_error(last_error, err.to_string());
        let _ = send_socks5_reply(client, 0x02).await;
        return Err(err);
    }

    send_socks5_reply(client, 0x00).await?;
    if !trailing.is_empty() {
        client.write_all(trailing).await?;
        client.flush().await?;
    }
    clear_relay_error(last_error);

    Ok(upstream)
}

fn record_relay_error(slot: &Arc<Mutex<Option<String>>>, msg: String) {
    if let Ok(mut guard) = slot.lock() {
        *guard = Some(sanitize_error_message(&msg));
    }
}

fn clear_relay_error(slot: &Arc<Mutex<Option<String>>>) {
    if let Ok(mut guard) = slot.lock() {
        *guard = None;
    }
}

fn is_http1x_prefix_or_partial(bytes: &[u8]) -> bool {
    if bytes.len() < 7 {
        b"HTTP/1.".starts_with(bytes)
    } else {
        bytes.starts_with(b"HTTP/1.")
    }
}

fn find_double_crlf(bytes: &[u8]) -> Option<usize> {
    bytes.windows(4).position(|w| w == b"\r\n\r\n")
}

/// Validates an HTTP CONNECT response header block (`HTTP/1.0 200` or `HTTP/1.1 200`).
pub fn validate_http_connect_response(
    header_bytes: &[u8],
    upstream_label: &str,
) -> AppResult<()> {
    let header_str = std::str::from_utf8(header_bytes).map_err(|_| {
        AppError::ProxyConfig(format!(
            "upstream proxy {upstream_label} returned non-UTF8 non-HTTP response (TLS-to-proxy is unsupported; use plaintext http:// CONNECT or socks5://)"
        ))
    })?;
    let status_line = header_str.split("\r\n").next().unwrap_or("");
    let mut parts = status_line.split_whitespace();
    let version = parts.next().unwrap_or("");
    let code = parts.next().unwrap_or("");

    if !matches!(version, "HTTP/1.0" | "HTTP/1.1") {
        return Err(AppError::ProxyConfig(format!(
            "upstream proxy {upstream_label} returned non-HTTP/1.x status line (TLS-to-proxy is unsupported; use plaintext http:// CONNECT or socks5://)"
        )));
    }
    if code != "200" {
        return Err(AppError::ProxyConfig(format!(
            "upstream proxy {upstream_label} rejected CONNECT with HTTP status {code}"
        )));
    }
    Ok(())
}

async fn send_socks5_reply(stream: &mut TcpStream, rep: u8) -> std::io::Result<()> {
    stream
        .write_all(&[0x05, rep, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
        .await?;
    stream.flush().await
}

fn read_env_proxy_impl() -> Option<String> {
    const KEYS: &[&str] = &[
        "ALL_PROXY",
        "all_proxy",
        "HTTPS_PROXY",
        "https_proxy",
        "HTTP_PROXY",
        "http_proxy",
    ];
    for key in KEYS {
        if let Ok(val) = std::env::var(key) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

fn expand_env_placeholders(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after_first = &rest[start + 1..];
        if let Some(end) = after_first.find('%') {
            let var_name = &after_first[..end];
            if !var_name.is_empty()
                && let Ok(val) = std::env::var(var_name)
            {
                out.push_str(&val);
            } else {
                out.push('%');
                out.push_str(var_name);
                out.push('%');
            }
            rest = &after_first[end + 1..];
        } else {
            out.push('%');
            out.push_str(after_first);
            return out;
        }
    }
    out.push_str(rest);
    out
}

#[cfg(windows)]
fn read_wininet_registry_impl() -> AppResult<Option<RawSystemProxySettings>> {
    use windows::Win32::Foundation::ERROR_FILE_NOT_FOUND;
    use windows::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_READ, REG_DWORD, REG_EXPAND_SZ, REG_SZ, REG_VALUE_TYPE,
        RegCloseKey, RegOpenKeyExW, RegQueryValueExW,
    };
    use windows::core::PCWSTR;

    struct RegKeyGuard(HKEY);
    impl Drop for RegKeyGuard {
        fn drop(&mut self) {
            let _ = unsafe { RegCloseKey(self.0) };
        }
    }

    fn to_wide_null(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn query_dword(hkey: HKEY, name: &str) -> Option<u32> {
        let wide_name = to_wide_null(name);
        let mut reg_type = REG_VALUE_TYPE(0);
        let mut buf = [0u8; 4];
        let mut len = 4u32;
        let status = unsafe {
            RegQueryValueExW(
                hkey,
                PCWSTR(wide_name.as_ptr()),
                None,
                Some(&mut reg_type),
                Some(buf.as_mut_ptr()),
                Some(&mut len),
            )
        };
        if status.is_ok() && reg_type == REG_DWORD && len == 4 {
            Some(u32::from_le_bytes(buf))
        } else {
            None
        }
    }

    fn query_string(hkey: HKEY, name: &str) -> Option<String> {
        let wide_name = to_wide_null(name);
        let mut reg_type = REG_VALUE_TYPE(0);
        let mut byte_len = 0u32;
        let probe = unsafe {
            RegQueryValueExW(
                hkey,
                PCWSTR(wide_name.as_ptr()),
                None,
                Some(&mut reg_type),
                None,
                Some(&mut byte_len),
            )
        };
        if probe.is_err() || byte_len == 0 {
            return None;
        }
        if reg_type != REG_SZ && reg_type != REG_EXPAND_SZ {
            return None;
        }

        let mut buf = vec![0u8; byte_len as usize];
        let read_res = unsafe {
            RegQueryValueExW(
                hkey,
                PCWSTR(wide_name.as_ptr()),
                None,
                Some(&mut reg_type),
                Some(buf.as_mut_ptr()),
                Some(&mut byte_len),
            )
        };
        if read_res.is_err() {
            return None;
        }

        let u16_slice: Vec<u16> = buf[..byte_len as usize]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        let raw = String::from_utf16_lossy(&u16_slice)
            .trim_end_matches('\0')
            .trim()
            .to_string();
        if raw.is_empty() {
            return None;
        }
        if reg_type == REG_EXPAND_SZ {
            Some(expand_env_placeholders(&raw))
        } else {
            Some(raw)
        }
    }

    let subkey = to_wide_null(r"Software\Microsoft\Windows\CurrentVersion\Internet Settings");
    let mut hkey = HKEY::default();
    let status = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            Some(0),
            KEY_READ,
            &mut hkey,
        )
    };
    if status.is_err() {
        if status == ERROR_FILE_NOT_FOUND {
            return Ok(None);
        }
        return Err(AppError::ProxyConfig(format!(
            "failed to open Windows Internet Settings registry key: {status:?}"
        )));
    }
    let guard = RegKeyGuard(hkey);

    let proxy_enable = query_dword(guard.0, "ProxyEnable").unwrap_or(0) != 0;
    let proxy_server = query_string(guard.0, "ProxyServer");
    let proxy_override = query_string(guard.0, "ProxyOverride");
    let auto_config_url = query_string(guard.0, "AutoConfigURL");

    Ok(Some(RawSystemProxySettings {
        proxy_enable,
        proxy_server,
        proxy_override,
        auto_config_url,
        auto_detect: false,
    }))
}

#[cfg(not(windows))]
fn read_wininet_registry_impl() -> AppResult<Option<RawSystemProxySettings>> {
    Ok(None)
}

#[cfg(windows)]
fn read_winhttp_ie_config_impl() -> AppResult<Option<RawSystemProxySettings>> {
    use windows::Win32::Foundation::{GlobalFree, HGLOBAL};
    use windows::Win32::Networking::WinHttp::{
        WINHTTP_CURRENT_USER_IE_PROXY_CONFIG, WinHttpGetIEProxyConfigForCurrentUser,
    };
    use windows::core::PWSTR;

    struct IeConfigGuard(WINHTTP_CURRENT_USER_IE_PROXY_CONFIG);
    impl Drop for IeConfigGuard {
        fn drop(&mut self) {
            if !self.0.lpszAutoConfigUrl.is_null() {
                let _ = unsafe { GlobalFree(Some(HGLOBAL(self.0.lpszAutoConfigUrl.0 as _))) };
            }
            if !self.0.lpszProxy.is_null() {
                let _ = unsafe { GlobalFree(Some(HGLOBAL(self.0.lpszProxy.0 as _))) };
            }
            if !self.0.lpszProxyBypass.is_null() {
                let _ = unsafe { GlobalFree(Some(HGLOBAL(self.0.lpszProxyBypass.0 as _))) };
            }
        }
    }

    fn pwstr_to_opt(p: PWSTR) -> Option<String> {
        if p.is_null() {
            return None;
        }
        let s = unsafe { p.to_string().ok() }?;
        let trimmed = s.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_string())
    }

    let mut cfg = WINHTTP_CURRENT_USER_IE_PROXY_CONFIG::default();
    if unsafe { WinHttpGetIEProxyConfigForCurrentUser(&mut cfg) }.is_err() {
        return Ok(None);
    }
    let guard = IeConfigGuard(cfg);

    let auto_detect = guard.0.fAutoDetect.as_bool();
    let auto_config_url = pwstr_to_opt(guard.0.lpszAutoConfigUrl);
    let proxy_server = pwstr_to_opt(guard.0.lpszProxy);
    let proxy_override = pwstr_to_opt(guard.0.lpszProxyBypass);

    let proxy_enable = proxy_server.is_some();
    if !auto_detect && auto_config_url.is_none() && proxy_server.is_none() {
        return Ok(None);
    }

    Ok(Some(RawSystemProxySettings {
        proxy_enable,
        proxy_server,
        proxy_override,
        auto_config_url,
        auto_detect,
    }))
}

#[cfg(not(windows))]
fn read_winhttp_ie_config_impl() -> AppResult<Option<RawSystemProxySettings>> {
    Ok(None)
}

#[cfg(windows)]
fn resolve_winhttp_pac_impl(
    auto_config_url: Option<&str>,
    auto_detect: bool,
    target_url: &str,
) -> AppResult<Option<String>> {
    use windows::Win32::Foundation::{GlobalFree, HGLOBAL};
    use windows::Win32::Networking::WinHttp::{
        WINHTTP_ACCESS_TYPE_NO_PROXY, WINHTTP_AUTO_DETECT_TYPE_DHCP,
        WINHTTP_AUTO_DETECT_TYPE_DNS_A, WINHTTP_AUTOPROXY_AUTO_DETECT,
        WINHTTP_AUTOPROXY_CONFIG_URL, WINHTTP_AUTOPROXY_OPTIONS, WINHTTP_PROXY_INFO,
        WinHttpCloseHandle, WinHttpGetProxyForUrl, WinHttpOpen, WinHttpSetTimeouts,
    };
    use windows::core::PCWSTR;

    struct SessionGuard(*mut std::ffi::c_void);
    impl Drop for SessionGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                let _ = unsafe { WinHttpCloseHandle(self.0) };
            }
        }
    }

    struct ProxyInfoGuard(WINHTTP_PROXY_INFO);
    impl Drop for ProxyInfoGuard {
        fn drop(&mut self) {
            if !self.0.lpszProxy.is_null() {
                let _ = unsafe { GlobalFree(Some(HGLOBAL(self.0.lpszProxy.0 as _))) };
            }
            if !self.0.lpszProxyBypass.is_null() {
                let _ = unsafe { GlobalFree(Some(HGLOBAL(self.0.lpszProxyBypass.0 as _))) };
            }
        }
    }

    let ua: Vec<u16> = "tg-archive/1.0\0".encode_utf16().collect();
    let session = unsafe {
        WinHttpOpen(
            PCWSTR(ua.as_ptr()),
            WINHTTP_ACCESS_TYPE_NO_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        )
    };
    if session.is_null() {
        return Ok(None);
    }
    let session_guard = SessionGuard(session);
    let _ = unsafe { WinHttpSetTimeouts(session_guard.0, 400, 400, 400, 400) };

    let auto_url_wide: Vec<u16>;
    let mut opts = WINHTTP_AUTOPROXY_OPTIONS::default();
    if let Some(url) = auto_config_url.map(str::trim).filter(|s| !s.is_empty()) {
        auto_url_wide = url.encode_utf16().chain(std::iter::once(0)).collect();
        opts.dwFlags = WINHTTP_AUTOPROXY_CONFIG_URL;
        opts.lpszAutoConfigUrl = PCWSTR(auto_url_wide.as_ptr());
        opts.fAutoLogonIfChallenged = true.into();
    } else if auto_detect {
        opts.dwFlags = WINHTTP_AUTOPROXY_AUTO_DETECT;
        opts.dwAutoDetectFlags =
            WINHTTP_AUTO_DETECT_TYPE_DHCP | WINHTTP_AUTO_DETECT_TYPE_DNS_A;
        opts.fAutoLogonIfChallenged = true.into();
    } else {
        return Ok(None);
    }

    let target_wide: Vec<u16> = target_url
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let mut proxy_info = WINHTTP_PROXY_INFO::default();
    let ok = unsafe {
        WinHttpGetProxyForUrl(
            session_guard.0,
            PCWSTR(target_wide.as_ptr()),
            &mut opts,
            &mut proxy_info,
        )
    };
    if ok.is_err() {
        return Ok(None);
    }
    let info_guard = ProxyInfoGuard(proxy_info);
    if info_guard.0.lpszProxy.is_null() {
        return Ok(None);
    }
    let raw = unsafe { info_guard.0.lpszProxy.to_string() }.ok();
    Ok(raw
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(|s| {
            // WinHttpGetProxyForUrl returns `PROXY host:port`, `SOCKS host:port`, `DIRECT`,
            // or bare `host:port` / `http=host:port;socks=host:port`.
            let upper = s.to_ascii_uppercase();
            if upper.starts_with("PROXY ")
                || upper.starts_with("SOCKS ")
                || upper.starts_with("SOCKS5 ")
                || upper.starts_with("HTTP ")
                || upper.starts_with("HTTPS ")
                || upper.starts_with("DIRECT")
                || s.contains('=')
            {
                s
            } else {
                format!("PROXY {s}")
            }
        }))
}

#[cfg(not(windows))]
fn resolve_winhttp_pac_impl(
    _auto_config_url: Option<&str>,
    _auto_detect: bool,
    _target_url: &str,
) -> AppResult<Option<String>> {
    Ok(None)
}

#[allow(dead_code)]
fn _assert_ip_addr_parse_helper(_ip: IpAddr) {}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncBufReadExt as _, BufReader};
    use tokio_socks::Error as SocksError;
    use tokio_socks::tcp::Socks5Stream;

    #[derive(Default)]
    struct MockSystemProxyReader {
        wininet: Option<RawSystemProxySettings>,
        winhttp: Option<RawSystemProxySettings>,
        env_proxy: Option<String>,
        pac_directive: Option<String>,
        pac_delay: Duration,
    }

    impl SystemProxyReader for MockSystemProxyReader {
        fn read_wininet_registry(&self) -> AppResult<Option<RawSystemProxySettings>> {
            Ok(self.wininet.clone())
        }

        fn read_winhttp_ie_config(&self) -> AppResult<Option<RawSystemProxySettings>> {
            Ok(self.winhttp.clone())
        }

        fn read_env_proxy(&self) -> Option<String> {
            self.env_proxy.clone()
        }

        fn resolve_pac_directive(
            &self,
            auto_config_url: Option<&str>,
            _auto_detect: bool,
            _target_url: &str,
        ) -> AppResult<Option<String>> {
            if !self.pac_delay.is_zero() {
                std::thread::sleep(self.pac_delay);
            }
            if let Some(url) = auto_config_url
                && let Some(path) = parse_file_url_to_path(url)
                && let Ok(script) = std::fs::read_to_string(&path)
                && let Some(dir) = extract_simple_pac_directives(&script)
            {
                return Ok(Some(dir));
            }
            Ok(self.pac_directive.clone())
        }
    }

    #[test]
    fn parses_windows_proxy_server_formats() {
        assert_eq!(
            parse_windows_proxy_server("127.0.0.1:7890").unwrap(),
            ProxyEndpoint::HttpConnect {
                host: "127.0.0.1".into(),
                port: 7890,
                username: None,
                password: None,
            }
        );

        assert_eq!(
            parse_windows_proxy_server("[::1]:7890").unwrap(),
            ProxyEndpoint::HttpConnect {
                host: "::1".into(),
                port: 7890,
                username: None,
                password: None,
            }
        );

        assert_eq!(
            parse_windows_proxy_server("http=127.0.0.1:7890;https=127.0.0.1:7891;socks=127.0.0.1:7892")
                .unwrap(),
            ProxyEndpoint::Socks5 {
                host: "127.0.0.1".into(),
                port: 7892,
                username: None,
                password: None,
            }
        );

        assert_eq!(
            parse_windows_proxy_server("https=127.0.0.1:8443;http=127.0.0.1:8080").unwrap(),
            ProxyEndpoint::HttpConnect {
                host: "127.0.0.1".into(),
                port: 8443,
                username: None,
                password: None,
            }
        );
    }

    #[test]
    fn parses_custom_and_env_schemes_and_rejects_malformed_urls() {
        assert_eq!(
            parse_proxy_url("socks5://user:pass@127.0.0.1:1080/").unwrap(),
            ProxyEndpoint::Socks5 {
                host: "127.0.0.1".into(),
                port: 1080,
                username: Some("user".into()),
                password: Some(Zeroizing::new("pass".into())),
            }
        );
        assert_eq!(
            parse_proxy_url("socks://[::1]:1080").unwrap(),
            ProxyEndpoint::Socks5 {
                host: "::1".into(),
                port: 1080,
                username: None,
                password: None,
            }
        );
        // Both http:// and https:// map to HttpConnect (served via loopback relay without TLS crates)
        assert_eq!(
            parse_proxy_url("http://alice:pw@127.0.0.1:7890").unwrap(),
            ProxyEndpoint::HttpConnect {
                host: "127.0.0.1".into(),
                port: 7890,
                username: Some("alice".into()),
                password: Some(Zeroizing::new("pw".into())),
            }
        );
        assert_eq!(
            parse_proxy_url("https://bob:secret@proxy.example.com:8443").unwrap(),
            ProxyEndpoint::HttpConnect {
                host: "proxy.example.com".into(),
                port: 8443,
                username: Some("bob".into()),
                password: Some(Zeroizing::new("secret".into())),
            }
        );

        let err_socks4 = parse_proxy_url("socks4://127.0.0.1:1080").unwrap_err();
        assert!(matches!(err_socks4, AppError::ProxyConfig(_)));

        let invalid_cases = [
            "",
            "http://:8080",
            "socks5://alice:secret@:1080",
            "http://127.0.0.1:0",
            "http://127.0.0.1",
            "http://127.0.0.1:8080/nonempty",
            "http://127.0.0.1:8080?q=1",
            "http://alice:pw%0d%0a@127.0.0.1:8080",
            "http://alice:pw\r\n@127.0.0.1:8080",
        ];
        for bad in invalid_cases {
            let err = parse_proxy_url(bad).unwrap_err();
            assert!(matches!(err, AppError::ProxyConfig(_)), "expected ProxyConfig for {bad:?}");
            assert!(!err.to_string().contains("secret"), "error leaked credential: {err}");
            assert!(!err.to_string().contains("alice"), "error leaked username: {err}");
        }
    }

    #[test]
    fn evaluates_proxy_override_and_pac_directives() {
        assert!(!should_bypass_proxy(Some("<local>;localhost;127.*;10.*;192.168.*;172.16.*")));
        assert!(should_bypass_proxy(Some("<local>;*")));
        assert!(should_bypass_proxy(Some("149.154.*")));

        assert_eq!(
            parse_pac_directive("DIRECT; PROXY 127.0.0.1:7890").unwrap(),
            None
        );
        assert_eq!(
            parse_pac_directive("PROXY 127.0.0.1:7890; DIRECT").unwrap(),
            Some(ProxyEndpoint::HttpConnect {
                host: "127.0.0.1".into(),
                port: 7890,
                username: None,
                password: None,
            })
        );
        assert_eq!(
            parse_pac_directive("SOCKS5 [::1]:10808; DIRECT").unwrap(),
            Some(ProxyEndpoint::Socks5 {
                host: "::1".into(),
                port: 10808,
                username: None,
                password: None,
            })
        );

        let pac_script = r#"
            // Sample PAC file
            /* PROXY 10.0.0.1:9999 */
            function FindProxyForURL(url, host) {
                if (isPlainHostName(host)) return "DIRECT";
                return "PROXY 127.0.0.1:7890; DIRECT";
            }
        "#;
        assert_eq!(
            extract_simple_pac_directives(pac_script).as_deref(),
            Some("PROXY 127.0.0.1:7890; DIRECT")
        );

        assert!(validate_http_connect_response(b"HTTP/1.1 200 Connection Established\r\n\r\n", "127.0.0.1:7890").is_ok());
        let err_407 = validate_http_connect_response(
            b"HTTP/1.1 407 Proxy Authentication Required\r\n\r\n",
            "127.0.0.1:7890",
        )
        .unwrap_err();
        assert!(matches!(err_407, AppError::ProxyConfig(m) if m.contains("407")));
    }

    #[tokio::test]
    async fn resolves_direct_system_override_pac_and_env_without_credential_leaks() {
        let cancel = CancellationToken::new();

        // Direct ignores system and env proxies
        let reader_with_all: Arc<dyn SystemProxyReader> = Arc::new(MockSystemProxyReader {
            wininet: Some(RawSystemProxySettings {
                proxy_enable: true,
                proxy_server: Some("127.0.0.1:7890".into()),
                ..Default::default()
            }),
            env_proxy: Some("socks5://alice:secret@127.0.0.1:1080".into()),
            ..Default::default()
        });
        let direct = resolve_proxy_with_reader(
            &ProxyConfig {
                mode: ProxyMode::Direct,
                custom_url: None,
            },
            Arc::clone(&reader_with_all),
            &cancel,
        )
        .await
        .expect("resolve direct");
        assert_eq!(direct.proxy_url, None);
        assert!(direct.relay_guard.is_none());
        assert_eq!(direct.effective_label, "direct");

        // ProxyEnable=0 falls back to Direct when no PAC and no env
        let disabled_reader: Arc<dyn SystemProxyReader> = Arc::new(MockSystemProxyReader {
            wininet: Some(RawSystemProxySettings {
                proxy_enable: false,
                proxy_server: Some("127.0.0.1:7890".into()),
                ..Default::default()
            }),
            ..Default::default()
        });
        let disabled = resolve_proxy_with_reader(
            &ProxyConfig::default(),
            disabled_reader,
            &cancel,
        )
        .await
        .expect("resolve ProxyEnable=0");
        assert_eq!(disabled.proxy_url, None);
        assert_eq!(disabled.effective_label, "direct");

        // ProxyOverride=<local> still proxies public Telegram DCs, while * bypasses
        let override_local: Arc<dyn SystemProxyReader> = Arc::new(MockSystemProxyReader {
            wininet: Some(RawSystemProxySettings {
                proxy_enable: true,
                proxy_server: Some("socks=127.0.0.1:10808".into()),
                proxy_override: Some("<local>;127.*;10.*".into()),
                ..Default::default()
            }),
            ..Default::default()
        });
        let local_res = resolve_proxy_with_reader(
            &ProxyConfig::default(),
            override_local,
            &cancel,
        )
        .await
        .expect("resolve <local>");
        assert_eq!(local_res.proxy_url.as_deref(), Some("socks5://127.0.0.1:10808"));
        assert_eq!(local_res.effective_label, "socks5://127.0.0.1:10808");

        let override_star: Arc<dyn SystemProxyReader> = Arc::new(MockSystemProxyReader {
            wininet: Some(RawSystemProxySettings {
                proxy_enable: true,
                proxy_server: Some("127.0.0.1:7890".into()),
                proxy_override: Some("*".into()),
                ..Default::default()
            }),
            ..Default::default()
        });
        let star_res = resolve_proxy_with_reader(
            &ProxyConfig::default(),
            override_star,
            &cancel,
        )
        .await
        .expect("resolve *");
        assert_eq!(star_res.proxy_url, None);
        assert_eq!(star_res.effective_label, "direct");

        // Env fallback redacts credentials in effective_label
        let env_reader: Arc<dyn SystemProxyReader> = Arc::new(MockSystemProxyReader {
            env_proxy: Some("socks5://alice:supersecret@127.0.0.1:1080".into()),
            ..Default::default()
        });
        let env_res = resolve_proxy_with_reader(
            &ProxyConfig::default(),
            env_reader,
            &cancel,
        )
        .await
        .expect("resolve env");
        assert_eq!(
            env_res.proxy_url.as_deref(),
            Some("socks5://alice:supersecret@127.0.0.1:1080")
        );
        assert_eq!(env_res.effective_label, "socks5://127.0.0.1:1080");
        assert!(!format!("{env_res:?}").contains("supersecret"));

        // file:// PAC script resolution
        let tmp = tempfile::TempDir::new().expect("temp dir");
        let pac_path = tmp.path().join("rules.pac");
        std::fs::write(
            &pac_path,
            r#"function FindProxyForURL(url, host) { return "SOCKS5 127.0.0.1:10809; DIRECT"; }"#,
        )
        .unwrap();
        let file_url = format!(
            "file:///{}",
            pac_path.to_string_lossy().replace('\\', "/")
        );
        let pac_reader: Arc<dyn SystemProxyReader> = Arc::new(MockSystemProxyReader {
            wininet: Some(RawSystemProxySettings {
                proxy_enable: false,
                auto_config_url: Some(file_url),
                ..Default::default()
            }),
            ..Default::default()
        });
        let pac_res = resolve_proxy_with_reader(
            &ProxyConfig::default(),
            pac_reader,
            &cancel,
        )
        .await
        .expect("resolve file PAC");
        assert_eq!(pac_res.proxy_url.as_deref(), Some("socks5://127.0.0.1:10809"));
    }

    #[tokio::test]
    async fn e2e_loopback_socks5_to_http_connect_relay_handles_auth_targets_trailing_and_drop() {
        let mock_proxy = TcpListener::bind("127.0.0.1:0").await.expect("bind mock proxy");
        let mock_addr = mock_proxy.local_addr().unwrap();

        let captured_requests = Arc::new(Mutex::new(Vec::<(String, Option<String>)>::new()));
        let captured_clone = Arc::clone(&captured_requests);

        let server_task = tokio::spawn(async move {
            loop {
                let Ok((mut conn, _)) = mock_proxy.accept().await else {
                    break;
                };
                let captured_inner = Arc::clone(&captured_clone);
                tokio::spawn(async move {
                    let mut reader = BufReader::new(&mut conn);
                    let mut request_line = String::new();
                    if reader.read_line(&mut request_line).await.unwrap_or(0) == 0 {
                        return;
                    }
                    let mut auth_header = None;
                    loop {
                        let mut line = String::new();
                        if reader.read_line(&mut line).await.unwrap_or(0) == 0 {
                            return;
                        }
                        if line == "\r\n" {
                            break;
                        }
                        if let Some((k, v)) = line.split_once(':')
                            && k.trim().eq_ignore_ascii_case("Proxy-Authorization")
                        {
                            auth_header = Some(v.trim().to_string());
                        }
                    }
                    let target = request_line
                        .split_whitespace()
                        .nth(1)
                        .unwrap_or("")
                        .to_string();
                    captured_inner
                        .lock()
                        .unwrap()
                        .push((target.clone(), auth_header));

                    // Send HTTP/1.1 200 AND pipeline initial greeting bytes in the same write!
                    let inner = reader.into_inner();
                    let _ = inner
                        .write_all(b"HTTP/1.1 200 Connection Established\r\nProxy-Agent: mock\r\n\r\nPIPELINED:")
                        .await;
                    let _ = inner.flush().await;

                    // Echo remaining bidirectional payload back prefixed with "ECHO:"
                    let mut buf = [0u8; 64];
                    if let Ok(n) = inner.read(&mut buf).await
                        && n > 0
                    {
                        let _ = inner.write_all(&buf[..n]).await;
                        let _ = inner.flush().await;
                    }
                });
            }
        });

        let cancel = CancellationToken::new();
        let config = ProxyConfig {
            mode: ProxyMode::Custom,
            custom_url: Some(format!("http://alice:s3cr3t@{mock_addr}")),
        };
        let resolved = resolve_proxy(&config, &cancel).await.expect("start relay");
        assert_eq!(resolved.effective_label, format!("http://{mock_addr}"));
        assert!(!resolved.effective_label.contains("alice"));
        assert!(!resolved.effective_label.contains("s3cr3t"));

        let relay_url = resolved.proxy_url.as_deref().expect("relay proxy url");
        let parsed = parse_proxy_url(relay_url).expect("parse relay url");
        let (relay_addr, relay_user, relay_pass) = match parsed {
            ProxyEndpoint::Socks5 {
                host,
                port,
                username: Some(u),
                password: Some(p),
            } => (format!("{host}:{port}"), u, p),
            other => panic!("expected authenticated socks5 relay, got {other:?}"),
        };
        assert_eq!(relay_user.len(), RELAY_CREDENTIAL_LEN);
        assert_eq!(relay_pass.len(), RELAY_CREDENTIAL_LEN);
        assert!(relay_user.chars().all(|c| c.is_ascii_alphanumeric()));
        assert!(relay_pass.chars().all(|c| c.is_ascii_alphanumeric()));

        // 1. No-auth must be rejected
        let no_auth_err = Socks5Stream::connect(relay_addr.as_str(), ("149.154.167.50", 443))
            .await
            .unwrap_err();
        assert!(
            matches!(no_auth_err, SocksError::NoAcceptableAuthMethods),
            "expected NoAcceptableAuthMethods, got {no_auth_err:?}"
        );

        // 2. Wrong credentials must be rejected
        let wrong_auth_err = Socks5Stream::connect_with_password(
            relay_addr.as_str(),
            ("149.154.167.50", 443),
            &relay_user,
            "wrong_password",
        )
        .await
        .unwrap_err();
        assert!(
            matches!(wrong_auth_err, SocksError::PasswordAuthFailure(_)),
            "expected PasswordAuthFailure, got {wrong_auth_err:?}"
        );

        // 3. Valid credentials across IPv4, Domain, and IPv6 + pipelined bytes + bidirectional payload
        let targets: [(&str, u16, &str); 3] = [
            ("149.154.167.50", 443, "149.154.167.50:443"),
            ("venus.web.telegram.org", 443, "venus.web.telegram.org:443"),
            ("2001:67c:4e8:f004::a", 443, "[2001:67c:4e8:f004::a]:443"),
        ];

        for (host, port, expected_authority) in targets {
            let mut stream = Socks5Stream::connect_with_password(
                relay_addr.as_str(),
                (host, port),
                &relay_user,
                relay_pass.as_str(),
            )
            .await
            .unwrap_or_else(|e| panic!("connect for {host}:{port} failed: {e}"));

            let mut pipelined = [0u8; 10];
            stream
                .read_exact(&mut pipelined)
                .await
                .expect("read preserved pipelined trailing bytes");
            assert_eq!(&pipelined, b"PIPELINED:");

            stream.write_all(b"HELLO_MT").await.expect("write payload");
            stream.flush().await.unwrap();
            let mut echo = [0u8; 8];
            stream.read_exact(&mut echo).await.expect("read echo");
            assert_eq!(&echo, b"HELLO_MT");

            let reqs = captured_requests.lock().unwrap();
            let last = reqs.last().expect("captured CONNECT request");
            assert_eq!(last.0, expected_authority);
            assert_eq!(
                last.1.as_deref(),
                Some("Basic YWxpY2U6czNjcjN0") // base64("alice:s3cr3t")
            );
        }

        // 4. Dropping LoopbackTunnelGuard shuts down the relay immediately
        drop(resolved);
        tokio::time::sleep(Duration::from_millis(30)).await;
        let post_drop = Socks5Stream::connect_with_password(
            relay_addr.as_str(),
            ("149.154.167.50", 443),
            &relay_user,
            relay_pass.as_str(),
        )
        .await;
        assert!(post_drop.is_err(), "relay must stop accepting after guard drop");

        server_task.abort();
    }

    #[tokio::test]
    async fn https_custom_url_maps_to_http_connect_and_reports_clear_error_on_tls_bytes() {
        let tls_like_server = TcpListener::bind("127.0.0.1:0").await.expect("bind mock tls");
        let tls_addr = tls_like_server.local_addr().unwrap();
        let server_task = tokio::spawn(async move {
            if let Ok((mut conn, _)) = tls_like_server.accept().await {
                let mut tmp = [0u8; 1024];
                let _ = conn.read(&mut tmp).await;
                // Simulate a TLS Server Alert / Handshake binary record (non-HTTP/1.x)
                let _ = conn.write_all(&[0x15, 0x03, 0x03, 0x00, 0x02, 0x02, 0x28]).await;
                let _ = conn.flush().await;
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        });

        let cancel = CancellationToken::new();
        let resolved = resolve_proxy(
            &ProxyConfig {
                mode: ProxyMode::Custom,
                custom_url: Some(format!("https://alice:secret@{tls_addr}")),
            },
            &cancel,
        )
        .await
        .expect("https:// maps to HttpConnect loopback relay");

        let parsed = parse_proxy_url(resolved.proxy_url.as_deref().unwrap()).unwrap();
        let (relay_addr, u, p) = match parsed {
            ProxyEndpoint::Socks5 {
                host,
                port,
                username: Some(u),
                password: Some(p),
            } => (format!("{host}:{port}"), u, p),
            other => panic!("unexpected endpoint: {other:?}"),
        };

        let res = Socks5Stream::connect_with_password(
            relay_addr.as_str(),
            ("149.154.167.50", 443),
            &u,
            p.as_str(),
        )
        .await;
        assert!(res.is_err(), "TLS server response must fail SOCKS5 CONNECT");

        let recorded = resolved
            .relay_guard
            .as_ref()
            .and_then(LoopbackTunnelGuard::last_error)
            .expect("guard should capture non-HTTP TLS error");
        assert!(
            recorded.contains("non-HTTP/1.x") && recorded.contains("TLS-to-proxy is unsupported"),
            "unexpected error detail: {recorded}"
        );
        assert!(!recorded.contains("alice") && !recorded.contains("secret"));

        server_task.abort();
    }

    #[tokio::test]
    async fn fragmented_http_connect_responses_succeed_and_clear_prior_last_error() {
        let mock_proxy = TcpListener::bind("127.0.0.1:0").await.expect("bind mock proxy");
        let mock_addr = mock_proxy.local_addr().unwrap();

        let mode_counter = Arc::new(Mutex::new(0usize));
        let mode_clone = Arc::clone(&mode_counter);

        let server_task = tokio::spawn(async move {
            loop {
                let Ok((mut conn, _)) = mock_proxy.accept().await else {
                    break;
                };
                let step = {
                    let mut g = mode_clone.lock().unwrap();
                    let cur = *g;
                    *g += 1;
                    cur
                };
                tokio::spawn(async move {
                    let mut buf = [0u8; 1024];
                    let _ = conn.read(&mut buf).await;
                    match step {
                        // First request: fail with 407 to populate LoopbackTunnelGuard::last_error
                        0 => {
                            let _ = conn
                                .write_all(b"HTTP/1.1 407 Proxy Auth Required\r\n\r\n")
                                .await;
                            let _ = conn.flush().await;
                        }
                        // Second request: byte-by-byte (1-byte TCP writes)
                        1 => {
                            let payload = b"HTTP/1.1 200 Connection Established\r\n\r\nBANNER";
                            for byte in payload {
                                let _ = conn.write_all(&[*byte]).await;
                                let _ = conn.flush().await;
                                tokio::time::sleep(Duration::from_millis(2)).await;
                            }
                        }
                        // Third request: 5-byte "HTTP/" first chunk, then remainder + pipelined payload
                        _ => {
                            let _ = conn.write_all(b"HTTP/").await;
                            let _ = conn.flush().await;
                            tokio::time::sleep(Duration::from_millis(10)).await;
                            let _ = conn
                                .write_all(b"1.1 200 Connection Established\r\n\r\nPIPE5")
                                .await;
                            let _ = conn.flush().await;
                        }
                    }
                });
            }
        });

        let cancel = CancellationToken::new();
        let resolved = resolve_proxy(
            &ProxyConfig {
                mode: ProxyMode::Custom,
                custom_url: Some(format!("http://127.0.0.1:{}", mock_addr.port())),
            },
            &cancel,
        )
        .await
        .expect("start relay");

        let ProxyEndpoint::Socks5 {
            host,
            port,
            username: Some(relay_user),
            password: Some(relay_pass),
        } = parse_proxy_url(resolved.proxy_url.as_deref().unwrap()).unwrap()
        else {
            panic!("expected socks5 relay");
        };
        let relay_addr = format!("{host}:{port}");

        // 1. Trigger 407 error so last_error becomes Some(...)
        let err_407 = Socks5Stream::connect_with_password(
            relay_addr.as_str(),
            ("149.154.167.50", 443),
            &relay_user,
            relay_pass.as_str(),
        )
        .await;
        assert!(err_407.is_err());
        assert!(
            resolved
                .relay_guard
                .as_ref()
                .and_then(LoopbackTunnelGuard::last_error)
                .is_some_and(|m| m.contains("407"))
        );

        // 2. Byte-by-byte fragmented HTTP CONNECT response succeeds and clears last_error
        let mut s1 = Socks5Stream::connect_with_password(
            relay_addr.as_str(),
            ("149.154.167.50", 443),
            &relay_user,
            relay_pass.as_str(),
        )
        .await
        .expect("byte-by-byte fragmented HTTP CONNECT must succeed");
        let mut banner = [0u8; 6];
        s1.read_exact(&mut banner).await.expect("read BANNER");
        assert_eq!(&banner, b"BANNER");
        assert_eq!(
            resolved
                .relay_guard
                .as_ref()
                .and_then(LoopbackTunnelGuard::last_error),
            None,
            "successful handshake must clear prior last_error"
        );

        // 3. 5-byte ("HTTP/") fragmented HTTP CONNECT response + pipelined payload
        let mut s2 = Socks5Stream::connect_with_password(
            relay_addr.as_str(),
            ("149.154.167.50", 443),
            &relay_user,
            relay_pass.as_str(),
        )
        .await
        .expect("5-byte fragmented HTTP/ CONNECT must succeed");
        let mut pipe5 = [0u8; 5];
        s2.read_exact(&mut pipe5).await.expect("read PIPE5");
        assert_eq!(&pipe5, b"PIPE5");

        server_task.abort();
    }

    #[test]
    fn parse_proxy_url_never_leaks_pre_scheme_credentials_and_handles_empty_username() {
        use crate::error::UiError;

        let leak_inputs = [
            "alice:secret@127.0.0.1:8080/http://x",
            "*/ pass_secret_fuzz'[2001:db8::1]socks=https://127.0.0.1socks5://",
        ];
        for raw in leak_inputs {
            let err = parse_proxy_url(raw).unwrap_err();
            let ui_err = UiError::from(err);
            let rendered = ui_err.to_string().to_ascii_lowercase();
            assert!(
                !rendered.contains("secret"),
                "UiError leaked secret for {raw:?}: {rendered}"
            );
            assert!(
                !rendered.contains("alice"),
                "UiError leaked username for {raw:?}: {rendered}"
            );
        }

        // Valid unknown scheme token (<=16 safe chars) can still display the scheme name
        let err_ftp = parse_proxy_url("ftp://127.0.0.1:21").unwrap_err();
        assert!(err_ftp.to_string().contains("'ftp'"));

        // Empty username with non-empty password:
        // - socks5://:pass@host:port MUST be rejected (never silently drop password)
        let err_socks5_empty_user =
            parse_proxy_url("socks5://:pass@127.0.0.1:1080").unwrap_err();
        assert!(
            matches!(err_socks5_empty_user, AppError::ProxyConfig(ref m) if m.contains("non-empty username"))
        );
        let manual_socks5_bad = ProxyEndpoint::Socks5 {
            host: "127.0.0.1".into(),
            port: 1080,
            username: None,
            password: Some(Zeroizing::new("pass".into())),
        };
        assert!(manual_socks5_bad.to_socks5_url().is_err());

        // - http://:token@host:port preserves Some("") so Proxy-Authorization: Basic :token is sent
        let http_empty_user = parse_proxy_url("http://:token@127.0.0.1:8080").unwrap();
        assert_eq!(
            http_empty_user,
            ProxyEndpoint::HttpConnect {
                host: "127.0.0.1".into(),
                port: 8080,
                username: Some(String::new()),
                password: Some(Zeroizing::new("token".into())),
            }
        );

        // parse_host_port rejects '=' and parse_pac_directive handles proto=host:port entries
        assert!(parse_host_port("http=127.0.0.1:7890").is_err());
        assert_eq!(
            parse_pac_directive("PROXY http=127.0.0.1:7890; DIRECT").unwrap(),
            Some(ProxyEndpoint::HttpConnect {
                host: "127.0.0.1".into(),
                port: 7890,
                username: None,
                password: None,
            })
        );
        assert_eq!(
            parse_pac_directive("socks=127.0.0.1:10808").unwrap(),
            Some(ProxyEndpoint::Socks5 {
                host: "127.0.0.1".into(),
                port: 10808,
                username: None,
                password: None,
            })
        );
        assert_eq!(
            parse_pac_directive("https=127.0.0.1:8443").unwrap(),
            Some(ProxyEndpoint::HttpConnect {
                host: "127.0.0.1".into(),
                port: 8443,
                username: None,
                password: None,
            })
        );
    }

    #[tokio::test]
    async fn socks5_relay_rejects_control_bytes_port_zero_and_sends_empty_user_basic_auth() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let mock_proxy = TcpListener::bind("127.0.0.1:0").await.expect("bind mock proxy");
        let mock_addr = mock_proxy.local_addr().unwrap();
        let upstream_hits = Arc::new(AtomicUsize::new(0));
        let hits_clone = Arc::clone(&upstream_hits);
        let auth_seen = Arc::new(Mutex::new(None::<String>));
        let auth_clone = Arc::clone(&auth_seen);

        let server_task = tokio::spawn(async move {
            loop {
                let Ok((mut conn, _)) = mock_proxy.accept().await else {
                    break;
                };
                hits_clone.fetch_add(1, Ordering::SeqCst);
                let auth_inner = Arc::clone(&auth_clone);
                tokio::spawn(async move {
                    let mut reader = BufReader::new(&mut conn);
                    let mut line = String::new();
                    while reader.read_line(&mut line).await.unwrap_or(0) > 0 {
                        if line == "\r\n" {
                            break;
                        }
                        if let Some((k, v)) = line.split_once(':')
                            && k.trim().eq_ignore_ascii_case("Proxy-Authorization")
                        {
                            *auth_inner.lock().unwrap() = Some(v.trim().to_string());
                        }
                        line.clear();
                    }
                    let inner = reader.into_inner();
                    let _ = inner
                        .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\nOK")
                        .await;
                    let _ = inner.flush().await;
                });
            }
        });

        let cancel = CancellationToken::new();
        let resolved = resolve_proxy(
            &ProxyConfig {
                mode: ProxyMode::Custom,
                custom_url: Some(format!("http://:token@{mock_addr}")),
            },
            &cancel,
        )
        .await
        .expect("start relay with empty-user token");

        let ProxyEndpoint::Socks5 {
            host,
            port,
            username: Some(relay_user),
            password: Some(relay_pass),
        } = parse_proxy_url(resolved.proxy_url.as_deref().unwrap()).unwrap()
        else {
            panic!("expected socks5 relay");
        };
        let relay_addr = format!("{host}:{port}");

        // 1. Domain with ESC (\x1b) control character must be rejected before touching upstream
        let err_esc = Socks5Stream::connect_with_password(
            relay_addr.as_str(),
            ("evil.com\x1b[31m", 443),
            &relay_user,
            relay_pass.as_str(),
        )
        .await;
        assert!(err_esc.is_err());
        assert_eq!(upstream_hits.load(Ordering::SeqCst), 0);

        // 2. port == 0 across IPv4, Domain, IPv6 must be rejected before touching upstream
        for target in [
            ("149.154.167.50", 0u16),
            ("venus.web.telegram.org", 0u16),
            ("2001:67c:4e8:f004::a", 0u16),
        ] {
            let err_p0 = Socks5Stream::connect_with_password(
                relay_addr.as_str(),
                target,
                &relay_user,
                relay_pass.as_str(),
            )
            .await;
            assert!(err_p0.is_err(), "port == 0 should be rejected for {target:?}");
        }
        assert_eq!(upstream_hits.load(Ordering::SeqCst), 0);

        // 3. Valid CONNECT preserves empty username + token as Basic :token (OnRva2Vu)
        let mut s = Socks5Stream::connect_with_password(
            relay_addr.as_str(),
            ("149.154.167.50", 443),
            &relay_user,
            relay_pass.as_str(),
        )
        .await
        .expect("valid connect with Basic :token");
        let mut ok = [0u8; 2];
        s.read_exact(&mut ok).await.unwrap();
        assert_eq!(&ok, b"OK");
        assert_eq!(upstream_hits.load(Ordering::SeqCst), 1);
        assert_eq!(
            auth_seen.lock().unwrap().as_deref(),
            Some("Basic OnRva2Vu") // base64(":token")
        );

        server_task.abort();
    }
}
