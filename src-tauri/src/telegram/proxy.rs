use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::{JoinHandle, JoinSet};
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::error::{AppError, AppResult};
use crate::models::{ProxyConfig, ProxyMode};

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);

/// 解析后的代理目标端点。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProxyEndpoint {
    Direct,
    Socks5 {
        host: String,
        port: u16,
        username: Option<String>,
        password: Option<String>,
    },
    HttpConnect {
        host: String,
        port: u16,
        username: Option<String>,
        password: Option<String>,
    },
}

impl ProxyEndpoint {
    pub fn display_label(&self) -> String {
        match self {
            Self::Direct => "direct".to_string(),
            Self::Socks5 { host, port, .. } => format!("socks5://{}", format_host_port(host, *port)),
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
            return Err(AppError::ProxyConfig("内部错误：期望 SOCKS5 代理端点".to_string()));
        };

        let mut url = Url::parse(&format!("socks5://{}", format_host_port(host, *port)))
            .map_err(|e| AppError::ProxyConfig(format!("构造 SOCKS5 代理地址失败: {e}")))?;
        if let Some(user) = username {
            url.set_username(user)
                .map_err(|_| AppError::ProxyConfig("设置 SOCKS5 用户名失败".to_string()))?;
        }
        if let Some(pass) = password {
            url.set_password(Some(pass))
                .map_err(|_| AppError::ProxyConfig("设置 SOCKS5 密码失败".to_string()))?;
        }
        Ok(url.to_string())
    }
}

/// 持有本地回环 SOCKS5-to-HTTP-CONNECT 中继的 RAII 守卫，释放时自动终止监听循环。
pub struct LoopbackTunnelGuard {
    local_addr: SocketAddr,
    cancel: CancellationToken,
    accept_task: JoinHandle<()>,
    last_error: Arc<Mutex<Option<String>>>,
}

impl LoopbackTunnelGuard {
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub fn last_error(&self) -> Option<String> {
        self.last_error
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }
}

impl Drop for LoopbackTunnelGuard {
    fn drop(&mut self) {
        self.cancel.cancel();
        self.accept_task.abort();
    }
}

/// 解析并激活后的连接代理结果，可直接传递给 `grammers_mtsender::ConnectionParams`。
pub struct ResolvedProxy {
    pub proxy_url: Option<String>,
    pub effective_label: String,
    pub relay_guard: Option<LoopbackTunnelGuard>,
}

/// 根据客户端配置解析有效代理；若上游为 HTTP CONNECT，则自动启动本地回环转发。
pub async fn resolve_proxy(
    config: &ProxyConfig,
    cancel: &CancellationToken,
) -> AppResult<ResolvedProxy> {
    if cancel.is_cancelled() {
        return Err(AppError::Cancelled);
    }

    let endpoint = match config.mode {
        ProxyMode::Direct => ProxyEndpoint::Direct,
        ProxyMode::Custom => {
            let raw = config
                .custom_url
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| AppError::ProxyConfig("自定义代理地址不能为空".to_string()))?;
            parse_proxy_url(raw)?
        }
        ProxyMode::System => resolve_system_proxy(),
    };

    activate_endpoint(endpoint, cancel).await
}

async fn activate_endpoint(
    endpoint: ProxyEndpoint,
    cancel: &CancellationToken,
) -> AppResult<ResolvedProxy> {
    let effective_label = endpoint.display_label();
    match endpoint {
        ProxyEndpoint::Direct => Ok(ResolvedProxy {
            proxy_url: None,
            effective_label,
            relay_guard: None,
        }),
        ProxyEndpoint::Socks5 { .. } => Ok(ResolvedProxy {
            proxy_url: Some(endpoint.to_socks5_url()?),
            effective_label,
            relay_guard: None,
        }),
        ProxyEndpoint::HttpConnect {
            host,
            port,
            username,
            password,
        } => {
            let guard =
                start_loopback_http_relay(host, port, username, password, cancel.child_token())
                    .await?;
            let local_url = format!("socks5://127.0.0.1:{}", guard.local_addr().port());
            Ok(ResolvedProxy {
                proxy_url: Some(local_url),
                effective_label,
                relay_guard: Some(guard),
            })
        }
    }
}

/// 解析自定义或环境变量代理 URL（支持 `socks5://`、`socks://`、`http://`、`https://` 及裸 `host:port`）。
pub fn parse_proxy_url(raw: &str) -> AppResult<ProxyEndpoint> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(AppError::ProxyConfig("代理地址不能为空".to_string()));
    }

    let normalized = if trimmed.contains("://") {
        trimmed.to_string()
    } else {
        format!("http://{trimmed}")
    };

    let parsed = Url::parse(&normalized)
        .map_err(|e| AppError::ProxyConfig(format!("代理地址格式无效: {e}")))?;

    let host = parsed
        .host_str()
        .filter(|h| !h.is_empty())
        .ok_or_else(|| AppError::ProxyConfig("代理地址缺少主机名".to_string()))?
        .trim_matches(['[', ']'])
        .to_string();
    let port = parsed
        .port()
        .filter(|&p| p > 0)
        .ok_or_else(|| AppError::ProxyConfig("代理地址必须包含有效端口（1-65535）".to_string()))?;

    let username = if parsed.username().is_empty() {
        None
    } else {
        Some(parsed.username().to_string())
    };
    let password = parsed.password().map(ToString::to_string);

    match parsed.scheme().to_ascii_lowercase().as_str() {
        "socks5" | "socks5h" | "socks" => Ok(ProxyEndpoint::Socks5 {
            host,
            port,
            username,
            password,
        }),
        "http" | "https" => Ok(ProxyEndpoint::HttpConnect {
            host,
            port,
            username,
            password,
        }),
        other => Err(AppError::ProxyConfig(format!(
            "不支持的代理协议 '{other}'，请使用 socks5:// 或 http://"
        ))),
    }
}

/// 解析 Windows 注册表 `ProxyServer` 字符串（支持 `host:port` 或 `http=...;https=...;socks=...`）。
pub fn parse_windows_proxy_server(raw: &str) -> AppResult<ProxyEndpoint> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(AppError::ProxyConfig("系统代理 ProxyServer 为空".to_string()));
    }

    if !trimmed.contains('=') {
        return parse_proxy_url(trimmed);
    }

    let mut socks = None;
    let mut https = None;
    let mut http = None;

    for part in trimmed.split(';').map(str::trim).filter(|s| !s.is_empty()) {
        let Some((scheme, addr)) = part.split_once('=') else {
            continue;
        };
        let addr = addr.trim();
        if addr.is_empty() {
            continue;
        }
        match scheme.trim().to_ascii_lowercase().as_str() {
            "socks" | "socks5" => socks = Some(addr),
            "https" => https = Some(addr),
            "http" => http = Some(addr),
            _ => {}
        }
    }

    if let Some(addr) = socks {
        let with_scheme = if addr.contains("://") {
            addr.to_string()
        } else {
            format!("socks5://{addr}")
        };
        return parse_proxy_url(&with_scheme);
    }
    if let Some(addr) = https.or(http) {
        return parse_proxy_url(addr);
    }

    Err(AppError::ProxyConfig(
        "系统代理 ProxyServer 中未包含受支持的代理条目".to_string(),
    ))
}

fn resolve_system_proxy() -> ProxyEndpoint {
    if let Some(server) = read_windows_registry_proxy()
        && let Ok(ep) = parse_windows_proxy_server(&server)
    {
        return ep;
    }

    for key in ["ALL_PROXY", "all_proxy", "HTTPS_PROXY", "https_proxy", "HTTP_PROXY", "http_proxy"] {
        if let Ok(val) = std::env::var(key)
            && !val.trim().is_empty()
            && let Ok(ep) = parse_proxy_url(&val)
        {
            return ep;
        }
    }

    ProxyEndpoint::Direct
}

#[cfg(windows)]
fn read_windows_registry_proxy() -> Option<String> {
    use windows::Win32::System::Registry::{HKEY, HKEY_CURRENT_USER, KEY_READ, RegCloseKey, RegOpenKeyExW};
    use windows::core::PCWSTR;

    let subkey: Vec<u16> = "Software\\Microsoft\\Windows\\CurrentVersion\\Internet Settings\0"
        .encode_utf16()
        .collect();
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
        return None;
    }

    let enabled = query_reg_dword(hkey, "ProxyEnable").unwrap_or(0) != 0;
    let server = if enabled {
        query_reg_string(hkey, "ProxyServer")
    } else {
        None
    };
    let _ = unsafe { RegCloseKey(hkey) };
    server
}

#[cfg(windows)]
fn query_reg_dword(hkey: windows::Win32::System::Registry::HKEY, name: &str) -> Option<u32> {
    use windows::Win32::System::Registry::{RRF_RT_REG_DWORD, RegGetValueW};
    use windows::core::PCWSTR;

    let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    let mut val: u32 = 0;
    let mut size = std::mem::size_of::<u32>() as u32;
    let ok = unsafe {
        RegGetValueW(
            hkey,
            PCWSTR::null(),
            PCWSTR(wide.as_ptr()),
            RRF_RT_REG_DWORD,
            None,
            Some((&mut val as *mut u32).cast()),
            Some(&mut size),
        )
    };
    ok.is_ok().then_some(val)
}

#[cfg(windows)]
fn query_reg_string(hkey: windows::Win32::System::Registry::HKEY, name: &str) -> Option<String> {
    use windows::Win32::System::Registry::{RRF_RT_REG_SZ, RegGetValueW};
    use windows::core::PCWSTR;

    let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    let mut size: u32 = 0;
    let probe = unsafe {
        RegGetValueW(
            hkey,
            PCWSTR::null(),
            PCWSTR(wide.as_ptr()),
            RRF_RT_REG_SZ,
            None,
            None,
            Some(&mut size),
        )
    };
    if probe.is_err() || size < 2 {
        return None;
    }
    let mut buf = vec![0u16; (size as usize).div_ceil(2)];
    let ok = unsafe {
        RegGetValueW(
            hkey,
            PCWSTR::null(),
            PCWSTR(wide.as_ptr()),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut size),
        )
    };
    if ok.is_err() {
        return None;
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let text = String::from_utf16_lossy(&buf[..len]).trim().to_string();
    (!text.is_empty()).then_some(text)
}

#[cfg(not(windows))]
fn read_windows_registry_proxy() -> Option<String> {
    None
}

async fn start_loopback_http_relay(
    upstream_host: String,
    upstream_port: u16,
    upstream_user: Option<String>,
    upstream_pass: Option<String>,
    cancel: CancellationToken,
) -> AppResult<LoopbackTunnelGuard> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .map_err(|e| AppError::ProxyConfig(format!("绑定本地代理中继端口失败: {e}")))?;
    let local_addr = listener
        .local_addr()
        .map_err(|e| AppError::ProxyConfig(format!("获取本地代理中继端口失败: {e}")))?;

    let last_error = Arc::new(Mutex::new(None));
    let cancel_bg = cancel.clone();
    let err_bg = Arc::clone(&last_error);

    let accept_task = tokio::spawn(async move {
        let mut active: JoinSet<()> = JoinSet::new();
        loop {
            while active.try_join_next().is_some() {}
            tokio::select! {
                biased;
                _ = cancel_bg.cancelled() => {
                    active.abort_all();
                    break;
                }
                Some(_) = active.join_next(), if !active.is_empty() => {}
                accepted = listener.accept() => {
                    let Ok((stream, _)) = accepted else { break; };
                    let host = upstream_host.clone();
                    let user = upstream_user.clone();
                    let pass = upstream_pass.clone();
                    let conn_cancel = cancel_bg.clone();
                    let err_slot = Arc::clone(&err_bg);
                    active.spawn(async move {
                        if let Err(err) = handle_socks5_to_http(
                            stream, &host, upstream_port, user.as_deref(), pass.as_deref(), &conn_cancel,
                        ).await
                            && !matches!(err, AppError::Cancelled)
                        {
                            *err_slot.lock().unwrap_or_else(|p| p.into_inner()) = Some(err.to_string());
                        }
                    });
                }
            }
        }
    });

    Ok(LoopbackTunnelGuard {
        local_addr,
        cancel,
        accept_task,
        last_error,
    })
}

async fn handle_socks5_to_http(
    mut client: TcpStream,
    upstream_host: &str,
    upstream_port: u16,
    upstream_user: Option<&str>,
    upstream_pass: Option<&str>,
    cancel: &CancellationToken,
) -> AppResult<()> {
    // 1. 极简无认证 SOCKS5 握手
    let mut header = [0u8; 2];
    client.read_exact(&mut header).await?;
    if header[0] != 0x05 {
        return Err(AppError::ProxyConfig("本地 SOCKS5 握手版本无效".to_string()));
    }
    let mut methods = vec![0u8; usize::from(header[1])];
    client.read_exact(&mut methods).await?;
    client.write_all(&[0x05, 0x00]).await?;

    // 2. 读取 SOCKS5 CONNECT 目标地址
    let mut req = [0u8; 4];
    client.read_exact(&mut req).await?;
    if req[0] != 0x05 || req[1] != 0x01 {
        return Err(AppError::ProxyConfig("仅支持 SOCKS5 CONNECT 请求".to_string()));
    }
    let target = match req[3] {
        0x01 => {
            let mut ip = [0u8; 4];
            let mut port = [0u8; 2];
            client.read_exact(&mut ip).await?;
            client.read_exact(&mut port).await?;
            format!("{}:{}", Ipv4Addr::from(ip), u16::from_be_bytes(port))
        }
        0x03 => {
            let mut len = [0u8; 1];
            client.read_exact(&mut len).await?;
            let mut domain = vec![0u8; usize::from(len[0])];
            let mut port = [0u8; 2];
            client.read_exact(&mut domain).await?;
            client.read_exact(&mut port).await?;
            format!(
                "{}:{}",
                String::from_utf8_lossy(&domain),
                u16::from_be_bytes(port)
            )
        }
        0x04 => {
            let mut ip = [0u8; 16];
            let mut port = [0u8; 2];
            client.read_exact(&mut ip).await?;
            client.read_exact(&mut port).await?;
            format!("[{}]:{}", Ipv6Addr::from(ip), u16::from_be_bytes(port))
        }
        _ => return Err(AppError::ProxyConfig("不支持的 SOCKS5 地址类型".to_string())),
    };

    // 3. 建立上游 HTTP CONNECT 隧道
    let upstream_addr = format_host_port(upstream_host, upstream_port);
    let mut upstream = tokio::select! {
        biased;
        _ = cancel.cancelled() => return Err(AppError::Cancelled),
        res = tokio::time::timeout(HANDSHAKE_TIMEOUT, TcpStream::connect(&upstream_addr)) => {
            res.map_err(|_| AppError::ProxyConfig("连接上游 HTTP 代理超时".to_string()))?
                .map_err(|e| AppError::ProxyConfig(format!("连接上游 HTTP 代理 {upstream_addr} 失败: {e}")))?
        }
    };

    let mut connect_req = format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n");
    if upstream_user.is_some() || upstream_pass.is_some() {
        let cred = format!(
            "{}:{}",
            upstream_user.unwrap_or(""),
            upstream_pass.unwrap_or("")
        );
        connect_req.push_str(&format!(
            "Proxy-Authorization: Basic {}\r\n",
            BASE64_STANDARD.encode(cred.as_bytes())
        ));
    }
    connect_req.push_str("\r\n");
    upstream.write_all(connect_req.as_bytes()).await?;

    let mut resp_buf = Vec::with_capacity(512);
    let mut chunk = [0u8; 512];
    let header_end = loop {
        let n = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(AppError::Cancelled),
            res = tokio::time::timeout(HANDSHAKE_TIMEOUT, upstream.read(&mut chunk)) => {
                res.map_err(|_| AppError::ProxyConfig("上游 HTTP CONNECT 握手超时".to_string()))??
            }
        };
        if n == 0 {
            return Err(AppError::ProxyConfig("上游 HTTP 代理提前关闭连接".to_string()));
        }
        resp_buf.extend_from_slice(&chunk[..n]);
        if let Some(pos) = resp_buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
        if resp_buf.len() > 8192 {
            return Err(AppError::ProxyConfig("上游 HTTP 代理响应头过长".to_string()));
        }
    };

    let status_line = std::str::from_utf8(&resp_buf[..header_end])
        .unwrap_or("")
        .lines()
        .next()
        .unwrap_or("");
    let code = status_line.split_whitespace().nth(1).unwrap_or("");
    if code != "200" {
        let _ = client.write_all(&[0x05, 0x01, 0x00, 0x01, 0, 0, 0, 0, 0, 0]).await;
        return Err(AppError::ProxyConfig(format!(
            "上游 HTTP 代理拒绝 CONNECT 请求（状态码: {code}）"
        )));
    }

    // 4. 回复 SOCKS5 成功并透传剩余字节与双向流量
    client
        .write_all(&[0x05, 0x00, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
        .await?;
    if header_end < resp_buf.len() {
        client.write_all(&resp_buf[header_end..]).await?;
    }

    tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(AppError::Cancelled),
        res = tokio::io::copy_bidirectional(&mut client, &mut upstream) => {
            let _ = res;
            Ok(())
        }
    }
}

fn format_host_port(host: &str, port: u16) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_proxy_urls_and_windows_proxy_server() {
        assert_eq!(
            parse_proxy_url("socks5://127.0.0.1:7891").unwrap(),
            ProxyEndpoint::Socks5 {
                host: "127.0.0.1".into(),
                port: 7891,
                username: None,
                password: None,
            }
        );
        assert_eq!(
            parse_proxy_url("127.0.0.1:7890").unwrap(),
            ProxyEndpoint::HttpConnect {
                host: "127.0.0.1".into(),
                port: 7890,
                username: None,
                password: None,
            }
        );
        assert_eq!(
            parse_windows_proxy_server("http=127.0.0.1:7890;socks=127.0.0.1:7891").unwrap(),
            ProxyEndpoint::Socks5 {
                host: "127.0.0.1".into(),
                port: 7891,
                username: None,
                password: None,
            }
        );
        assert!(parse_proxy_url("ftp://127.0.0.1:21").is_err());
        assert!(parse_proxy_url("").is_err());
    }

    #[tokio::test]
    async fn loopback_http_relay_forwards_socks5_traffic_to_http_connect() {
        let echo = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let echo_addr = echo.local_addr().unwrap();
        let echo_task = tokio::spawn(async move {
            let (mut s, _) = echo.accept().await.unwrap();
            let mut buf = [0u8; 4];
            s.read_exact(&mut buf).await.unwrap();
            s.write_all(&buf).await.unwrap();
        });

        let http_proxy = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let proxy_addr = http_proxy.local_addr().unwrap();
        let proxy_task = tokio::spawn(async move {
            let (mut s, _) = http_proxy.accept().await.unwrap();
            let mut buf = [0u8; 512];
            let n = s.read(&mut buf).await.unwrap();
            let req = std::str::from_utf8(&buf[..n]).unwrap();
            let target = req.lines().next().unwrap().split_whitespace().nth(1).unwrap();
            let mut target_stream = TcpStream::connect(target).await.unwrap();
            s.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n").await.unwrap();
            let _ = tokio::io::copy_bidirectional(&mut s, &mut target_stream).await;
        });

        let resolved = resolve_proxy(
            &ProxyConfig {
                mode: ProxyMode::Custom,
                custom_url: Some(format!("http://{proxy_addr}")),
            },
            &CancellationToken::new(),
        )
        .await
        .unwrap();

        let local_port = Url::parse(resolved.proxy_url.as_deref().unwrap())
            .unwrap()
            .port()
            .unwrap();
        let mut client = TcpStream::connect((Ipv4Addr::LOCALHOST, local_port)).await.unwrap();
        // SOCKS5 无认证握手 + IPv4 CONNECT
        client.write_all(&[0x05, 0x01, 0x00]).await.unwrap();
        let mut greet = [0u8; 2];
        client.read_exact(&mut greet).await.unwrap();
        assert_eq!(greet, [0x05, 0x00]);

        let mut req = vec![0x05, 0x01, 0x00, 0x01];
        req.extend_from_slice(&Ipv4Addr::LOCALHOST.octets());
        req.extend_from_slice(&echo_addr.port().to_be_bytes());
        client.write_all(&req).await.unwrap();
        let mut rep = [0u8; 10];
        client.read_exact(&mut rep).await.unwrap();
        assert_eq!(rep[1], 0x00);

        client.write_all(b"PING").await.unwrap();
        let mut out = [0u8; 4];
        client.read_exact(&mut out).await.unwrap();
        assert_eq!(&out, b"PING");

        drop(resolved);
        let _ = tokio::join!(echo_task, proxy_task);
    }
}
