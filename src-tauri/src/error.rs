use std::fmt;

use serde::{Deserialize, Serialize};

#[derive(Debug, thiserror::Error)]
pub enum AppError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("database error: {0}")]
    Database(#[from] rusqlite::Error),

    #[error("JSON serialization error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("invalid input: {0}")]
    InvalidInput(String),

    #[error("resource not found: {0}")]
    NotFound(String),

    #[error("local passcode required for client {client_id}")]
    PasscodeRequired { client_id: String },

    #[error("invalid local passcode for client {client_id}")]
    InvalidPasscode { client_id: String },

    #[error("tdata key file not found at {0}")]
    KeyFileNotFound(String),

    #[error("no logged-in accounts found for client {0}")]
    NoAccounts(String),

    #[error("running client confirmation required for {client_id} (pids: {pids:?})")]
    ClientRunningConfirmationRequired { client_id: String, pids: Vec<u32> },

    #[error("process guard error: {0}")]
    ProcessGuard(String),

    #[error("proxy configuration error: {0}")]
    ProxyConfig(String),

    #[error("telegram protocol error: {0}")]
    Telegram(String),

    #[error("operation cancelled")]
    Cancelled,

    #[error("internal error: {0}")]
    Internal(String),
}

pub type AppResult<T> = Result<T, AppError>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiError {
    pub code: String,
    pub message: String,
    pub detail: Option<String>,
    pub retryable: bool,
}

impl fmt::Display for UiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.detail {
            Some(detail) => write!(f, "[{}] {}: {}", self.code, self.message, detail),
            None => write!(f, "[{}] {}", self.code, self.message),
        }
    }
}

impl From<AppError> for UiError {
    fn from(err: AppError) -> Self {
        match err {
            AppError::Io(e) => Self {
                code: "io_error".to_string(),
                message: "本地文件读写失败".to_string(),
                detail: Some(sanitize_error_message(&e.to_string())),
                retryable: true,
            },
            AppError::Database(e) => Self {
                code: "database_error".to_string(),
                message: "本地缓存数据库操作失败".to_string(),
                detail: Some(sanitize_error_message(&e.to_string())),
                retryable: true,
            },
            AppError::Json(e) => Self {
                code: "serialization_error".to_string(),
                message: "数据序列化失败".to_string(),
                detail: Some(sanitize_error_message(&e.to_string())),
                retryable: false,
            },
            AppError::InvalidInput(msg) => Self {
                code: "invalid_input".to_string(),
                message: "输入参数无效".to_string(),
                detail: Some(sanitize_error_message(&msg)),
                retryable: false,
            },
            AppError::NotFound(msg) => Self {
                code: "not_found".to_string(),
                message: "未找到目标记录或路径".to_string(),
                detail: Some(sanitize_error_message(&msg)),
                retryable: false,
            },
            AppError::PasscodeRequired { client_id } => Self {
                code: "passcode_required".to_string(),
                message: "该客户端已启用本地密码，请先解锁".to_string(),
                detail: Some(format!("client_id={client_id}")),
                retryable: true,
            },
            AppError::InvalidPasscode { client_id } => Self {
                code: "invalid_passcode".to_string(),
                message: "本地密码不正确，请重新输入".to_string(),
                detail: Some(format!("client_id={client_id}")),
                retryable: true,
            },
            AppError::KeyFileNotFound(path) => Self {
                code: "key_file_not_found".to_string(),
                message: "未找到 tdata 密钥索引文件".to_string(),
                detail: Some(sanitize_error_message(&path)),
                retryable: false,
            },
            AppError::NoAccounts(client_id) => Self {
                code: "no_accounts".to_string(),
                message: "该客户端目录中未检测到已登录账号".to_string(),
                detail: Some(format!("client_id={client_id}")),
                retryable: false,
            },
            AppError::ClientRunningConfirmationRequired { client_id, pids } => Self {
                code: "client_running_confirmation_required".to_string(),
                message: "目标客户端正在运行，需要关闭后才能继续操作".to_string(),
                detail: Some(format!("client_id={client_id}, pids={pids:?}")),
                retryable: true,
            },
            AppError::ProcessGuard(msg) => Self {
                code: "process_guard_error".to_string(),
                message: "客户端进程守护或重启失败".to_string(),
                detail: Some(sanitize_error_message(&msg)),
                retryable: true,
            },
            AppError::ProxyConfig(msg) => Self {
                code: "proxy_config_error".to_string(),
                message: "代理配置无效或连接失败".to_string(),
                detail: Some(sanitize_error_message(&msg)),
                retryable: true,
            },
            AppError::Telegram(msg) => Self {
                code: "telegram_error".to_string(),
                message: "Telegram 网络通信异常".to_string(),
                detail: Some(sanitize_error_message(&msg)),
                retryable: true,
            },
            AppError::Cancelled => Self {
                code: "cancelled".to_string(),
                message: "操作已取消".to_string(),
                detail: None,
                retryable: true,
            },
            AppError::Internal(msg) => Self {
                code: "internal_error".to_string(),
                message: "发生内部错误".to_string(),
                detail: Some(sanitize_error_message(&msg)),
                retryable: false,
            },
        }
    }
}

/// Redacts embedded credentials (`scheme://user:pass@host`) from error strings
/// before returning diagnostics across IPC or writing logs.
pub fn sanitize_error_message(raw: &str) -> String {
    let mut result = String::with_capacity(raw.len());
    let mut cursor = 0;

    while let Some(rel_idx) = raw[cursor..].find("://") {
        let scheme_end = cursor + rel_idx + 3;
        result.push_str(&raw[cursor..scheme_end]);

        let remainder = &raw[scheme_end..];
        let token_end = find_next_url_boundary(remainder);
        let token = &remainder[..token_end];

        if let Some(at_idx) = find_userinfo_separator(token) {
            result.push_str("***@");
            result.push_str(&token[at_idx + 1..]);
        } else {
            result.push_str(token);
        }

        cursor = scheme_end + token_end;
    }

    result.push_str(&raw[cursor..]);
    result
}

fn find_next_url_boundary(s: &str) -> usize {
    let ws_end = s.find(char::is_whitespace).unwrap_or(s.len());
    let slice = &s[..ws_end];

    if let Some(next_sep) = slice.find("://") {
        let mut scheme_start = next_sep;
        for (idx, ch) in slice[..next_sep].char_indices().rev() {
            if ch.is_ascii_alphanumeric() || matches!(ch, '+' | '-' | '.') {
                scheme_start = idx;
            } else {
                break;
            }
        }
        return scheme_start;
    }

    ws_end
}

fn find_userinfo_separator(token: &str) -> Option<usize> {
    if !token.contains('@') {
        return None;
    }

    let first_delim = token.find(['/', '?', '#']);
    let head = match first_delim {
        Some(idx) => &token[..idx],
        None => token,
    };

    if let Some(at_idx) = head.rfind('@')
        && split_host_and_port(&head[at_idx + 1..]).is_some()
    {
        return Some(at_idx);
    }

    let delim_idx = first_delim?;
    let require_explicit_port = if head.contains('@') {
        false
    } else {
        match split_host_and_port(head) {
            Some((host, Some(_))) if !looks_like_explicit_host(host) => true,
            Some(_) => return None,
            None => false,
        }
    };

    let tail = &token[delim_idx + 1..];
    for (rel_at, _) in tail.match_indices('@') {
        let at_idx = delim_idx + 1 + rel_at;
        let after_at = &token[at_idx + 1..];
        let host_end = after_at.find(['/', '?', '#']).unwrap_or(after_at.len());
        if let Some((_, port)) = split_host_and_port(&after_at[..host_end])
            && (!require_explicit_port || port.is_some())
        {
            return Some(at_idx);
        }
    }

    None
}

fn strip_trailing_wrapper(s: &str) -> &str {
    s.trim_end_matches(['"', '\'', ')', ',', ';', '.'])
}

fn split_host_and_port(raw_host: &str) -> Option<(&str, Option<u16>)> {
    let s = strip_trailing_wrapper(raw_host);
    if s.is_empty() {
        return None;
    }

    if s.starts_with('[') {
        let close = s.find(']')?;
        let ipv6 = &s[1..close];
        if ipv6.is_empty()
            || !ipv6.contains(':')
            || !ipv6
                .chars()
                .all(|c| c.is_ascii_hexdigit() || matches!(c, ':' | '.' | '%'))
        {
            return None;
        }
        let rest = &s[close + 1..];
        if rest.is_empty() {
            return Some((&s[..=close], None));
        }
        let port_str = rest.strip_prefix(':')?;
        let port = parse_port(port_str)?;
        return Some((&s[..=close], Some(port)));
    }

    let (host, port) = match s.split_once(':') {
        Some((h, p)) => {
            if p.contains(':') {
                return None;
            }
            (h, Some(parse_port(p)?))
        }
        None => (s, None),
    };

    if !is_valid_hostname(host) {
        return None;
    }

    Some((host, port))
}

fn parse_port(p: &str) -> Option<u16> {
    if p.is_empty() || p.len() > 5 || !p.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let port: u16 = p.parse().ok()?;
    (port >= 1).then_some(port)
}

fn is_valid_hostname(host: &str) -> bool {
    if host.is_empty()
        || host.starts_with('.')
        || host.ends_with('.')
        || host.starts_with('-')
        || host.ends_with('-')
        || host.contains("..")
    {
        return false;
    }
    host.chars()
        .all(|c| c.is_alphanumeric() || matches!(c, '-' | '.' | '_'))
}

fn looks_like_explicit_host(host: &str) -> bool {
    host.starts_with('[') || host.contains('.') || host.eq_ignore_ascii_case("localhost")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_url_credentials_from_error_details() {
        let sanitized = sanitize_error_message(
            "failed via socks5://alice:secret123@127.0.0.1:1080 and http://bob:pw@proxy.local:8080/connect",
        );
        assert_eq!(
            sanitized,
            "failed via socks5://***@127.0.0.1:1080 and http://***@proxy.local:8080/connect"
        );
        assert!(!sanitized.contains("alice"));
        assert!(!sanitized.contains("secret123"));
        assert!(!sanitized.contains("bob"));
        assert!(!sanitized.contains("pw@"));
    }

    #[test]
    fn preserves_non_credential_urls_and_converts_app_error() {
        let err = AppError::ProxyConfig(
            "connection refused on https://user:token@10.0.0.2:8443".to_string(),
        );
        let ui_err = UiError::from(err);
        assert_eq!(ui_err.code, "proxy_config_error");
        assert!(ui_err.retryable);
        assert_eq!(
            ui_err.detail.as_deref(),
            Some("connection refused on https://***@10.0.0.2:8443")
        );

        let clean = sanitize_error_message("direct endpoint https://example.org:443/path");
        assert_eq!(clean, "direct endpoint https://example.org:443/path");
    }

    #[test]
    fn redacts_special_chars_and_subdelims_in_userinfo() {
        let cases = [
            (
                "socks5://alice:supersecret@127.0.0.1:10808",
                "socks5://***@127.0.0.1:10808",
            ),
            (
                "socks5://alice:p@ssw0rd@127.0.0.1:10808",
                "socks5://***@127.0.0.1:10808",
            ),
            (
                "http://alice:p'w@proxy.example.com:8080",
                "http://***@proxy.example.com:8080",
            ),
            (
                "socks5://alice:p)w@127.0.0.1:10808",
                "socks5://***@127.0.0.1:10808",
            ),
            (
                "socks5://alice:p/w@127.0.0.1:10808",
                "socks5://***@127.0.0.1:10808",
            ),
            (
                "https://alice:p?w@proxy.example.com:8443",
                "https://***@proxy.example.com:8443",
            ),
            (
                "http://alice:p#w@proxy.example.com:8080",
                "http://***@proxy.example.com:8080",
            ),
            (
                r#"http://alice:p"w@proxy.example.com:8080"#,
                "http://***@proxy.example.com:8080",
            ),
        ];

        for (input, expected) in cases {
            assert_eq!(sanitize_error_message(input), expected, "input: {input}");
        }
    }

    #[test]
    fn avoids_false_positives_on_non_credential_urls_with_at_sign() {
        let query_email = "https://example.com/search?email=user@domain.com";
        assert_eq!(sanitize_error_message(query_email), query_email);

        let query_email_with_port = "https://example.com:8443/search?email=user@domain.com";
        assert_eq!(
            sanitize_error_message(query_email_with_port),
            query_email_with_port
        );

        let plain_path = "https://example.com/path/to/resource";
        assert_eq!(sanitize_error_message(plain_path), plain_path);
    }

    #[test]
    fn handles_wrapped_quotes_parens_multiple_urls_and_trailing_text() {
        let msg = r#"connect failed via "http://alice:p'w@proxy.example.com:8080" and (socks5://bob:p)w@127.0.0.1:10808), docs at https://example.com/search?email=user@domain.com before timeout"#;
        let expected = r#"connect failed via "http://***@proxy.example.com:8080" and (socks5://***@127.0.0.1:10808), docs at https://example.com/search?email=user@domain.com before timeout"#;
        assert_eq!(sanitize_error_message(msg), expected);

        let both_cred_and_query_at =
            "https://alice:p/w@proxy.example.com:8443/search?email=user@domain.com";
        assert_eq!(
            sanitize_error_message(both_cred_and_query_at),
            "https://***@proxy.example.com:8443/search?email=user@domain.com"
        );

        let utf8_adjacent = "代理失败：http://alice:p'w@127.0.0.1:10808,https://example.com/search?email=user@domain.com";
        assert_eq!(
            sanitize_error_message(utf8_adjacent),
            "代理失败：http://***@127.0.0.1:10808,https://example.com/search?email=user@domain.com"
        );
    }
}
