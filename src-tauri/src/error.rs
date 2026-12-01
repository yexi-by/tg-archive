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

    let mut search_from = 0;
    while let Some(rel_sep) = slice[search_from..].find("://") {
        let sep_idx = search_from + rel_sep;
        let mut scheme_start = sep_idx;
        let mut inner_starts = Vec::new();
        for (idx, ch) in slice[..sep_idx].char_indices().rev() {
            if ch.is_ascii_alphanumeric() || matches!(ch, '+' | '-' | '.') {
                if matches!(ch, '+' | '-' | '.') && idx + 1 < sep_idx {
                    inner_starts.push((idx + 1, ch));
                }
                scheme_start = idx;
            } else {
                break;
            }
        }

        let scheme = &slice[scheme_start..sep_idx];
        let valid_scheme = !scheme.is_empty() && scheme.as_bytes()[0].is_ascii_alphabetic();
        if valid_scheme {
            if scheme_start == 0 {
                return 0;
            }
            let prefix = &slice[..scheme_start];
            if is_completed_url_prefix(prefix, scheme, None) {
                return scheme_start;
            }
        }

        for &(cand_start, sep_ch) in inner_starts.iter().rev() {
            let cand_scheme = &slice[cand_start..sep_idx];
            if !cand_scheme.is_empty()
                && cand_scheme.as_bytes()[0].is_ascii_alphabetic()
                && is_completed_url_prefix(&slice[..cand_start], cand_scheme, Some(sep_ch))
            {
                return cand_start;
            }
        }

        search_from = sep_idx + 3;
    }

    ws_end
}

fn is_known_transport_scheme(scheme: &str) -> bool {
    matches!(
        scheme.to_ascii_lowercase().as_str(),
        "http" | "https" | "socks" | "socks4" | "socks4a" | "socks5" | "ws" | "wss"
    )
}

fn is_multi_url_boundary_char(c: char) -> bool {
    matches!(
        c,
        ',' | '|' | '&' | ';' | '!' | ')' | ']' | '>' | '"' | '\'' | '`' | '}' | '='
    ) || (!c.is_ascii() && !c.is_alphanumeric())
}

fn is_multi_url_end_char(c: char) -> bool {
    is_multi_url_boundary_char(c) || matches!(c, '(' | '[' | '<' | '{')
}

fn is_completed_authority_trailing(
    host: &str,
    has_port: bool,
    trailing: &str,
    scheme: &str,
    has_userinfo_at: bool,
    inner_sep: Option<char>,
) -> bool {
    if trailing.is_empty() || scheme.len() < 2 {
        return false;
    }
    let explicit = looks_like_explicit_host(host);
    if !has_userinfo_at && !explicit && !is_known_transport_scheme(scheme) {
        return false;
    }
    if trailing == ":" {
        return (has_port || explicit) && (has_userinfo_at || is_known_transport_scheme(scheme));
    }
    if (has_userinfo_at || (is_known_transport_scheme(scheme) && (explicit || has_port)))
        && let Some(first) = trailing.chars().next()
        && matches!(first, ',' | '&' | ';' | '|' | ')' | ']' | '>' | '}' | '+')
        && (trailing.ends_with(|c: char| {
            is_multi_url_end_char(c) || matches!(c, ':' | '/' | '+') || !c.is_ascii()
        }) || (inner_sep.is_some() && trailing.contains('=')))
    {
        let trimmed_start = trailing.trim_start_matches(|c: char| {
            matches!(c, ',' | '&' | ';' | '|' | ')' | ']' | '>' | '}' | ':' | '+')
        });
        let trimmed_body = trimmed_start.trim_end_matches(|c: char| {
            is_multi_url_end_char(c) || matches!(c, ':' | '/' | '+') || !c.is_ascii()
        });
        if !trimmed_body.is_empty()
            && (has_userinfo_at || trimmed_start.contains('='))
            && trimmed_body.chars().all(|c| {
                c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | ':' | '=' | ',' | '&' | '+')
            })
        {
            return true;
        }
    }
    if let Some(first) = trailing.chars().next()
        && (is_multi_url_boundary_char(first) || !first.is_ascii())
    {
        let is_closing_wrapper = matches!(first, ')' | ']' | '>' | '}');
        let valid_end = trailing.ends_with(|c: char| is_multi_url_end_char(c) || !c.is_ascii())
            || (is_closing_wrapper && trailing.ends_with(':'));
        if valid_end {
            let has_ascii_alnum = trailing.chars().any(|c| c.is_ascii_alphanumeric());
            if !has_ascii_alnum {
                return explicit || has_port || scheme.len() >= 2;
            }
            if !first.is_ascii()
                && (has_userinfo_at || !trailing.chars().any(|c| c.is_ascii_alphabetic()))
            {
                return true;
            }
            if is_closing_wrapper
                && let Some(last) = trailing.chars().next_back()
                && matches!(last, '(' | '[' | '<' | '{' | ':')
                && trailing.len() > first.len_utf8() + last.len_utf8()
            {
                let middle = &trailing[first.len_utf8()..trailing.len() - last.len_utf8()];
                if middle.chars().all(|c| c.is_ascii_alphabetic()) {
                    return true;
                }
            }
        }
    }
    if trailing.starts_with(['/', '?', '#']) {
        if !has_userinfo_at && trailing.ends_with('=') && scheme.len() < 3 {
            return false;
        }
        if explicit {
            return true;
        }
        let ends_with_sep = trailing.ends_with(is_multi_url_end_char)
            || trailing.ends_with(['/', ':', '_'])
            || (trailing.chars().any(|c| !c.is_ascii() && !c.is_alphanumeric())
                && trailing.ends_with(|c: char| !c.is_ascii()));
        if ends_with_sep {
            return has_port || scheme.len() >= 2;
        }
        if (has_userinfo_at || has_port)
            && inner_sep.is_some()
            && is_known_transport_scheme(scheme)
        {
            return true;
        }
        return has_port && trailing.ends_with('=');
    }
    if (has_port || explicit)
        && let Some(after_colon) = trailing.strip_prefix(':')
        && after_colon.starts_with(|c: char| {
            c.is_ascii_alphabetic() || (!c.is_ascii() && c.is_alphanumeric())
        })
    {
        let after_word = after_colon.trim_start_matches(|c: char| {
            c.is_ascii_alphanumeric()
                || matches!(c, '_' | '-')
                || (!c.is_ascii() && c.is_alphanumeric())
        });
        if after_word.is_empty() {
            if inner_sep.is_some() && (has_userinfo_at || is_known_transport_scheme(scheme)) {
                return true;
            }
        } else if let Some(aw_first) = after_word.chars().next()
            && (after_word.ends_with(|c: char| is_multi_url_end_char(c) || !c.is_ascii())
                || (after_word == "/" && (has_userinfo_at || is_known_transport_scheme(scheme)))
                || (has_userinfo_at && after_word.ends_with(':')))
        {
            let has_ascii_alnum = after_word.chars().any(|c| c.is_ascii_alphanumeric());
            if !has_ascii_alnum
                || (!aw_first.is_ascii()
                    && (has_userinfo_at || !after_word.chars().any(|c| c.is_ascii_alphabetic())))
            {
                return true;
            }
        }
    }
    false
}

fn is_completed_url_prefix(prefix: &str, scheme: &str, inner_sep: Option<char>) -> bool {
    let prefix = match inner_sep {
        Some(sep_ch) => match prefix.strip_suffix(sep_ch) {
            Some(stripped) => stripped,
            None => return false,
        },
        None => prefix,
    };

    if let Some(at_idx) = find_userinfo_separator(prefix) {
        let after_at = &prefix[at_idx + 1..];
        if let Some((host, port, consumed)) = parse_leading_authority(after_at) {
            if inner_sep.is_some() && consumed == after_at.len() {
                return (looks_like_explicit_host(host) || port.is_some())
                    && is_known_transport_scheme(scheme);
            }
            return is_completed_authority_trailing(
                host,
                port.is_some(),
                &after_at[consumed..],
                scheme,
                true,
                inner_sep,
            );
        }
        return false;
    }
    let Some((host, port, consumed)) = parse_leading_authority(prefix) else {
        return false;
    };
    if consumed == prefix.len() {
        return inner_sep.is_some()
            && (looks_like_explicit_host(host) || port.is_some())
            && is_known_transport_scheme(scheme);
    }
    is_completed_authority_trailing(
        host,
        port.is_some(),
        &prefix[consumed..],
        scheme,
        false,
        inner_sep,
    )
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct CandidateScore {
    strong_authority: bool,
    no_query_eq: bool,
    authority_strength: u8,
    no_delim_in_before: bool,
    no_trailing_ascii_authority_at: bool,
    reverse_at_idx: std::cmp::Reverse<usize>,
}

fn find_userinfo_separator(token: &str) -> Option<usize> {
    if !token.contains('@') {
        return None;
    }

    let mut best: Option<(CandidateScore, usize)> = None;

    for (at_idx, _) in token.match_indices('@') {
        if at_idx == 0 {
            continue;
        }
        let after_at = &token[at_idx + 1..];
        let Some((host, port, consumed)) = parse_leading_authority(after_at) else {
            continue;
        };
        let has_port = port.is_some();

        if !is_eligible_candidate(token, at_idx, host, has_port) {
            continue;
        }

        let before = &token[..at_idx];
        let no_query_eq = !(before.contains('?') && before.contains('='));
        let authority_strength = authority_strength(host, has_port);
        let strong_authority = authority_strength >= 2;
        let no_delim_in_before = !before.contains(['/', '?', '#']);

        let after_host = &after_at[consumed..];
        let authority_tail = match after_host.find(['/', '?', '#']) {
            Some(idx) => &after_host[..idx],
            None => after_host,
        };
        let ascii_prefix = match authority_tail.find(|c: char| !c.is_ascii()) {
            Some(idx) => &authority_tail[..idx],
            None => authority_tail,
        };
        let no_trailing_ascii_authority_at = !ascii_prefix.contains('@');

        let score = CandidateScore {
            strong_authority,
            no_query_eq,
            authority_strength,
            no_delim_in_before,
            no_trailing_ascii_authority_at,
            reverse_at_idx: std::cmp::Reverse(at_idx),
        };

        if best.is_none_or(|(best_score, _)| score > best_score) {
            best = Some((score, at_idx));
        }
    }

    best.map(|(_, at_idx)| at_idx)
}

fn is_eligible_candidate(token: &str, at_idx: usize, host: &str, has_port: bool) -> bool {
    let before = &token[..at_idx];
    let Some(delim_idx) = before.find(['/', '?', '#']) else {
        return true;
    };

    let prefix = &before[..delim_idx];
    let delim = before.as_bytes()[delim_idx] as char;
    let rest_before = &before[delim_idx..];

    let Some((prefix_h, prefix_p, consumed)) = parse_leading_authority(prefix) else {
        return true;
    };
    if consumed < prefix.len() {
        return true;
    }

    match delim {
        '#' | '?' => has_port,
        '/' => {
            if rest_before.contains('?') {
                has_port
            } else {
                // Tradeoff: `<single_label>:<digits>/<path>@<domain>` (e.g. `intranet:8080/v1/user@domain.com`)
                // shares syntax with portless credential hosts whose slash-password ends before an explicit domain.
                // Restrict the portless `prefix_p` fallback to numeric or nested-`://` slash segments.
                let has_non_alpha_segment = rest_before.len() > 1
                    && (rest_before[1..].bytes().all(|b| b.is_ascii_digit())
                        || rest_before.contains("://"));
                has_port
                    || (prefix_p.is_some()
                        && !looks_like_explicit_host(prefix_h)
                        && looks_like_explicit_host(host)
                        && has_non_alpha_segment)
            }
        }
        _ => false,
    }
}

fn authority_strength(host: &str, has_port: bool) -> u8 {
    match (looks_like_explicit_host(host), has_port) {
        (true, true) => 3,
        (false, true) => 2,
        (true, false) => 1,
        (false, false) => 0,
    }
}

fn is_valid_bracketed_ipv6(ipv6: &str) -> bool {
    let addr = match ipv6.split_once('%') {
        Some((addr_part, zone_part)) => {
            if zone_part.is_empty()
                || !zone_part
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
            {
                return false;
            }
            addr_part
        }
        None => ipv6,
    };

    addr.bytes().filter(|&b| b == b':').count() >= 2
        && addr
            .chars()
            .all(|c| c.is_ascii_hexdigit() || matches!(c, ':' | '.'))
}

fn parse_leading_authority(s: &str) -> Option<(&str, Option<&str>, usize)> {
    if s.is_empty() {
        return None;
    }

    let (host, after_host_idx) = if s.starts_with('[') {
        let close = s.find(']')?;
        let ipv6 = &s[1..close];
        if !is_valid_bracketed_ipv6(ipv6) {
            return None;
        }
        (&s[..=close], close + 1)
    } else {
        let mut raw_end = 0;
        for (idx, ch) in s.char_indices() {
            if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '.' | '_') {
                raw_end = idx + ch.len_utf8();
            } else {
                break;
            }
        }
        let mut host_end = s[..raw_end].trim_end_matches('.').len();
        let mut host = &s[..host_end];
        if !is_valid_hostname(host) {
            if raw_end == s.len()
                && let Some(without_dash) = host.strip_suffix('-')
            {
                let trimmed = without_dash.trim_end_matches('.');
                if is_valid_hostname(trimmed) && looks_like_explicit_host(trimmed) {
                    host_end = trimmed.len();
                    host = trimmed;
                } else {
                    return None;
                }
            } else {
                return None;
            }
        }
        (host, host_end)
    };

    let rest = &s[after_host_idx..];
    if let Some(after_colon) = rest.strip_prefix(':') {
        let digit_end = after_colon
            .bytes()
            .take_while(|b| b.is_ascii_digit())
            .count();
        if digit_end > 0 {
            let port_str = &after_colon[..digit_end];
            let consumed = after_host_idx + 1 + digit_end;
            if !is_valid_authority_boundary(&s[consumed..], true, true) {
                return None;
            }
            return Some((host, Some(port_str), consumed));
        }

        if after_colon.is_empty() || after_colon.starts_with(char::is_whitespace) {
            return Some((host, None, after_host_idx));
        }
        if looks_like_explicit_host(host)
            && after_colon.starts_with(|c: char| c.is_ascii_alphabetic())
        {
            let after_word = after_colon
                .trim_start_matches(|c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'));
            if !after_word.starts_with('@')
                && !(after_word.starts_with(['/', '?', '#']) && after_word.contains('@'))
            {
                return Some((host, None, after_host_idx));
            }
        }
        return None;
    }

    if !is_valid_authority_boundary(
        rest,
        false,
        looks_like_explicit_host(host) && rest == "-",
    ) {
        return None;
    }

    Some((host, None, after_host_idx))
}

#[cfg(test)]
fn parse_leading_host_and_port(s: &str) -> Option<(&str, Option<u16>, usize)> {
    let (host, port_str, consumed) = parse_leading_authority(s)?;
    let port = match port_str {
        Some(p) => Some(parse_port(p)?),
        None => None,
    };
    Some((host, port, consumed))
}

fn is_valid_authority_boundary(after: &str, has_port: bool, allow_trailing_dash: bool) -> bool {
    let Some(next) = after.chars().next() else {
        return true;
    };
    let tail = &after[next.len_utf8()..];
    match next {
        ':' => {
            if tail.is_empty() || tail.starts_with(char::is_whitespace) {
                return true;
            }
            if !has_port {
                return false;
            }
            if tail.starts_with(|c: char| !c.is_ascii()) {
                return true;
            }
            if tail.starts_with(|c: char| c.is_ascii_alphabetic()) {
                let after_word = tail.trim_start_matches(|c: char| {
                    c.is_ascii_alphanumeric() || matches!(c, '_' | '-')
                });
                return !after_word.starts_with('@');
            }
            false
        }
        '.' | ']' => !tail.starts_with(|c: char| c.is_ascii_alphanumeric()),
        '-' => allow_trailing_dash && tail.is_empty(),
        '@' | '_' => false,
        c if c.is_ascii_alphanumeric() => false,
        c if c.is_whitespace() || !c.is_ascii() => true,
        '/' | '?' | '#' | '(' | ')' | '[' | '<' | '>' | '!' | '"' | '\'' | ',' | ';' | '|'
        | '}' | '&' | '=' | '+' | '`' => true,
        _ => false,
    }
}

#[cfg(test)]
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
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_'))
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
        let cases = [
            "https://example.com/search?email=user@domain.com",
            "https://example.com:8443/user@domain.com",
            "https://example.com:8443/search?email=user@domain.com",
            "https://intranet:8080/search?email=user@domain.com",
            "http://intranet:8080/search?email=user@domain.com",
            "https://example.com#section@1",
            "https://intranet:8080#section@domain.com",
            "https://intranet:8080?email=user@domain.com",
            "https://example.com/path/to/resource",
        ];

        for input in cases {
            assert_eq!(sanitize_error_message(input), input, "input: {input}");
        }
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

    #[test]
    fn redacts_wrappers_and_unspaced_cjk_boundaries() {
        let cases = [
            (
                "proxy error (http://alice:pw@127.0.0.1:10808): connection refused",
                "proxy error (http://***@127.0.0.1:10808): connection refused",
            ),
            (
                "failed for [http://alice:pw@127.0.0.1:10808]: timeout",
                "failed for [http://***@127.0.0.1:10808]: timeout",
            ),
            (
                "failed for <http://alice:pw@127.0.0.1:10808>: timeout",
                "failed for <http://***@127.0.0.1:10808>: timeout",
            ),
            (
                "could not connect to http://alice:pw@127.0.0.1:10808!",
                "could not connect to http://***@127.0.0.1:10808!",
            ),
            (
                "`http://alice:pw@127.0.0.1:10808`",
                "`http://***@127.0.0.1:10808`",
            ),
            (
                "代理配置错误（http://alice:pw@127.0.0.1:10808），请检查网络",
                "代理配置错误（http://***@127.0.0.1:10808），请检查网络",
            ),
            (
                "连接http://alice:pw@127.0.0.1:10808失败",
                "连接http://***@127.0.0.1:10808失败",
            ),
            (
                "连接http://alice:pw@proxy.example.com，超时",
                "连接http://***@proxy.example.com，超时",
            ),
            (
                "代理地址为http://用户:密码@127.0.0.1:10808。",
                "代理地址为http://***@127.0.0.1:10808。",
            ),
            (
                "代理（socks5://u:p/w@[::1]:10808）失败",
                "代理（socks5://***@[::1]:10808）失败",
            ),
            (
                "代理：http://alice:pw@127.0.0.1:10808，联系foo@bar.com",
                "代理：http://***@127.0.0.1:10808，联系foo@bar.com",
            ),
            (
                "代理：[http://alice:pw@127.0.0.1:10808]，联系foo@bar.com",
                "代理：[http://***@127.0.0.1:10808]，联系foo@bar.com",
            ),
            (
                "http://alice:密码/foo@127.0.0.1:10808",
                "http://***@127.0.0.1:10808",
            ),
            (
                "http://alice:p@ss]w@127.0.0.1:10808",
                "http://***@127.0.0.1:10808",
            ),
        ];

        for (input, expected) in cases {
            assert_eq!(sanitize_error_message(input), expected, "input: {input}");
        }
    }

    #[test]
    fn redacts_scheme_delimiters_and_numeric_slash_passwords_and_multi_urls() {
        let cases = [
            (
                "http://alice:a://b@127.0.0.1:8080",
                "http://***@127.0.0.1:8080",
            ),
            (
                "http://alice:a://b@127.0.0.1:8080,https://bob:pw@10.0.0.2:8080",
                "http://***@127.0.0.1:8080,https://***@10.0.0.2:8080",
            ),
            (
                "http://alice:1234/a://b@proxy.example.com",
                "http://***@proxy.example.com",
            ),
            (
                "http://https://user:pass@host:8080",
                "http://https://***@host:8080",
            ),
            (
                "http://alice:1234/56@proxy.example.com",
                "http://***@proxy.example.com",
            ),
            (
                "代理：http://alice:1234/56@proxy.example.com，超时",
                "代理：http://***@proxy.example.com，超时",
            ),
            (
                "first socks5://a:b'c@127.0.0.1:1080 then https://d:e/f@proxy.local:8443",
                "first socks5://***@127.0.0.1:1080 then https://***@proxy.local:8443",
            ),
            (
                "socks5://a:b'c@127.0.0.1:1080,https://d:e/f@proxy.local:8443",
                "socks5://***@127.0.0.1:1080,https://***@proxy.local:8443",
            ),
            (
                "http://example.com,https://alice:pw@127.0.0.1:10808",
                "http://example.com,https://***@127.0.0.1:10808",
            ),
            (
                "代理1：http://alice:pw@127.0.0.1:10808，代理2：https://bob:pw@10.0.0.2:8080",
                "代理1：http://***@127.0.0.1:10808，代理2：https://***@10.0.0.2:8080",
            ),
        ];

        for (input, expected) in cases {
            assert_eq!(sanitize_error_message(input), expected, "input: {input}");
        }
    }

    #[test]
    fn redacts_exhaustive_85_matrix_cases() {
        let cases = [
            // Iter 1 Basic (1-3)
            (
                "failed via socks5://alice:secret123@127.0.0.1:1080 and http://bob:pw@proxy.local:8080/connect",
                "failed via socks5://***@127.0.0.1:1080 and http://***@proxy.local:8080/connect",
            ),
            (
                "connection refused on https://user:token@10.0.0.2:8443",
                "connection refused on https://***@10.0.0.2:8443",
            ),
            (
                "direct endpoint https://example.org:443/path",
                "direct endpoint https://example.org:443/path",
            ),
            // Challenge 1 (Sub-delims, 4-11)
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
            // Iter 2-3 Wrappers & CJK (12-26)
            (
                "proxy error (http://alice:pw@127.0.0.1:10808): connection refused",
                "proxy error (http://***@127.0.0.1:10808): connection refused",
            ),
            (
                "failed for [http://alice:pw@127.0.0.1:10808]: timeout",
                "failed for [http://***@127.0.0.1:10808]: timeout",
            ),
            (
                "failed for <http://alice:pw@127.0.0.1:10808>: timeout",
                "failed for <http://***@127.0.0.1:10808>: timeout",
            ),
            (
                "could not connect to http://alice:pw@127.0.0.1:10808!",
                "could not connect to http://***@127.0.0.1:10808!",
            ),
            (
                "`http://alice:pw@127.0.0.1:10808`",
                "`http://***@127.0.0.1:10808`",
            ),
            (
                "代理配置错误（http://alice:pw@127.0.0.1:10808），请检查网络",
                "代理配置错误（http://***@127.0.0.1:10808），请检查网络",
            ),
            (
                "连接http://alice:pw@127.0.0.1:10808失败",
                "连接http://***@127.0.0.1:10808失败",
            ),
            (
                "连接http://alice:pw@proxy.example.com，超时",
                "连接http://***@proxy.example.com，超时",
            ),
            (
                "代理地址为http://用户:密码@127.0.0.1:10808。",
                "代理地址为http://***@127.0.0.1:10808。",
            ),
            (
                "代理（socks5://u:p/w@[::1]:10808）失败",
                "代理（socks5://***@[::1]:10808）失败",
            ),
            (
                "代理：http://alice:pw@127.0.0.1:10808，联系foo@bar.com",
                "代理：http://***@127.0.0.1:10808，联系foo@bar.com",
            ),
            (
                "代理：[http://alice:pw@127.0.0.1:10808]，联系foo@bar.com",
                "代理：[http://***@127.0.0.1:10808]，联系foo@bar.com",
            ),
            (
                "http://alice:密码/foo@127.0.0.1:10808",
                "http://***@127.0.0.1:10808",
            ),
            (
                "http://alice:p@ss]w@127.0.0.1:10808",
                "http://***@127.0.0.1:10808",
            ),
            (
                "http://alice:p@ss,w@127.0.0.1:10808",
                "http://***@127.0.0.1:10808",
            ),
            // Iter 3 :// & Multi-URL (27-37)
            (
                "http://alice:a://b@127.0.0.1:8080",
                "http://***@127.0.0.1:8080",
            ),
            (
                "http://alice:a://b@127.0.0.1:8080,https://bob:pw@10.0.0.2:8080",
                "http://***@127.0.0.1:8080,https://***@10.0.0.2:8080",
            ),
            (
                "http://alice:1234/a://b@proxy.example.com",
                "http://***@proxy.example.com",
            ),
            (
                "http://https://user:pass@host:8080",
                "http://https://***@host:8080",
            ),
            (
                "http://alice:1234/56@proxy.example.com",
                "http://***@proxy.example.com",
            ),
            (
                "代理：http://alice:1234/56@proxy.example.com，超时",
                "代理：http://***@proxy.example.com，超时",
            ),
            (
                "first socks5://a:b'c@127.0.0.1:1080 then https://d:e/f@proxy.local:8443",
                "first socks5://***@127.0.0.1:1080 then https://***@proxy.local:8443",
            ),
            (
                "socks5://a:b'c@127.0.0.1:1080,https://d:e/f@proxy.local:8443",
                "socks5://***@127.0.0.1:1080,https://***@proxy.local:8443",
            ),
            (
                "http://example.com,https://alice:pw@127.0.0.1:10808",
                "http://example.com,https://***@127.0.0.1:10808",
            ),
            (
                "代理1：http://alice:pw@127.0.0.1:10808，代理2：https://bob:pw@10.0.0.2:8080",
                "代理1：http://***@127.0.0.1:10808，代理2：https://***@10.0.0.2:8080",
            ),
            (
                "https://alice:p/w@proxy.example.com:8443/search?email=user@domain.com",
                "https://***@proxy.example.com:8443/search?email=user@domain.com",
            ),
            // Challenges A-C (38-43)
            (
                "http://alice:1234!pw/56@127.0.0.1:10808",
                "http://***@127.0.0.1:10808",
            ),
            (
                "http://alice:1234,56/78@127.0.0.1:10808",
                "http://***@127.0.0.1:10808",
            ),
            (
                "http://alice!pw/56@127.0.0.1:10808",
                "http://***@127.0.0.1:10808",
            ),
            (
                "http://alice.smith/pw@127.0.0.1:10808",
                "http://***@127.0.0.1:10808",
            ),
            (
                "http://alice/pw@127.0.0.1:10808",
                "http://***@127.0.0.1:10808",
            ),
            (
                "http://alice:p@ss/w@127.0.0.1:10808",
                "http://***@127.0.0.1:10808",
            ),
            // Challenge D (44-49)
            (
                "socks5://u:p/w@[fe80::1%eth0]:10808",
                "socks5://***@[fe80::1%eth0]:10808",
            ),
            (
                "socks5://u:p/w@[fe80::1%25eth0.1]:10808",
                "socks5://***@[fe80::1%25eth0.1]:10808",
            ),
            (
                "socks5://u:p/w@[fe80::1%en-0_1]:10808",
                "socks5://***@[fe80::1%en-0_1]:10808",
            ),
            (
                "http://alice:pw@127.0.0.1:10808|http://bob:secret@10.0.0.1:8080",
                "http://***@127.0.0.1:10808|http://***@10.0.0.1:8080",
            ),
            (
                "proxy http://alice:pw@127.0.0.1:10808:timeout",
                "proxy http://***@127.0.0.1:10808:timeout",
            ),
            (
                "proxy http://alice:pw@[::1]:10808:timeout",
                "proxy http://***@[::1]:10808:timeout",
            ),
            // Reviewer Challenge 1 & Multi-URL (50-57)
            (
                "http://intranet:8080/path,https://alice:pw@127.0.0.1:10808",
                "http://intranet:8080/path,https://***@127.0.0.1:10808",
            ),
            (
                "http://intranet:8080/path|https://alice:pw@127.0.0.1:10808",
                "http://intranet:8080/path|https://***@127.0.0.1:10808",
            ),
            (
                "http://intranet:8080/path;https://alice:pw@127.0.0.1:10808",
                "http://intranet:8080/path;https://***@127.0.0.1:10808",
            ),
            (
                "http://intranet:8080/path，https://alice:pw@127.0.0.1:10808",
                "http://intranet:8080/path，https://***@127.0.0.1:10808",
            ),
            (
                "http://intranet:8080:timeout,https://alice:pw@127.0.0.1:10808",
                "http://intranet:8080:timeout,https://***@127.0.0.1:10808",
            ),
            (
                "代理1：http://alice:pw@127.0.0.1:10808，请访问https://bob:pw@10.0.0.2:8080",
                "代理1：http://***@127.0.0.1:10808，请访问https://***@10.0.0.2:8080",
            ),
            (
                "连接http://intranet:8080失败并尝试https://bob:pw@10.0.0.2:8080",
                "连接http://intranet:8080失败并尝试https://***@10.0.0.2:8080",
            ),
            (
                "连接http://intranet:8080/path，请访问https://bob:pw@10.0.0.2:8080",
                "连接http://intranet:8080/path，请访问https://***@10.0.0.2:8080",
            ),
            // CJK & New Boundary Edge Cases (58-75)
            (
                "http://alice:1234:56/78@127.0.0.1:10808",
                "http://***@127.0.0.1:10808",
            ),
            (
                "http://alice:1234:timeout/56@127.0.0.1:10808",
                "http://***@127.0.0.1:10808",
            ),
            (
                "http://alice:1234:timeout@127.0.0.1:10808",
                "http://***@127.0.0.1:10808",
            ),
            (
                "http://alice:p@ss，w@127.0.0.1:10808",
                "http://***@127.0.0.1:10808",
            ),
            (
                "http://alice:1234/密码a://b@127.0.0.1:10808",
                "http://***@127.0.0.1:10808",
            ),
            (
                "http://alice:1234!pw/a://b@127.0.0.1:10808",
                "http://***@127.0.0.1:10808",
            ),
            (
                "http://alice:1234!pw,a://b@127.0.0.1:10808",
                "http://***@127.0.0.1:10808",
            ),
            (
                "http://alice:p@ss/a://b@127.0.0.1:10808",
                "http://***@127.0.0.1:10808",
            ),
            (
                "http://alice:p@127.0.0.1:10808:pw@10.0.0.1:8080",
                "http://***@10.0.0.1:8080",
            ),
            (
                "http://alice:p|w@127.0.0.1:10808",
                "http://***@127.0.0.1:10808",
            ),
            (
                "http://alice:p|w@127.0.0.1:10808|http://bob:secret@10.0.0.1:8080",
                "http://***@127.0.0.1:10808|http://***@10.0.0.1:8080",
            ),
            (
                "http://alice:pw@127.0.0.1:10808,[http://bob:secret@10.0.0.1:8080]",
                "http://***@127.0.0.1:10808,[http://***@10.0.0.1:8080]",
            ),
            (
                "proxy(http://alice:pw@127.0.0.1:10808)and(http://bob:secret@10.0.0.1:8080)",
                "proxy(http://***@127.0.0.1:10808)and(http://***@10.0.0.1:8080)",
            ),
            (
                "proxy http://alice:pw@127.0.0.1:10808:timeout,contact@foo.com",
                "proxy http://***@127.0.0.1:10808:timeout,contact@foo.com",
            ),
            (
                "http://alice.smith/pw@[fe80::1%eth0]:10808",
                "http://***@[fe80::1%eth0]:10808",
            ),
            (
                "http://alice:p@[fe80::1%eth0]@127.0.0.1:10808",
                "http://***@127.0.0.1:10808",
            ),
            (
                "http://alice:1234(a://b@127.0.0.1:10808",
                "http://***@127.0.0.1:10808",
            ),
            (
                "http://intranet/path,https://alice:pw@127.0.0.1:10808",
                "http://intranet/path,https://***@127.0.0.1:10808",
            ),
            // Non-Credential False Positives (76-85)
            (
                "https://example.com/search?email=user@domain.com",
                "https://example.com/search?email=user@domain.com",
            ),
            (
                "https://example.com:8443/user@domain.com",
                "https://example.com:8443/user@domain.com",
            ),
            (
                "https://example.com:8443/search?email=user@domain.com",
                "https://example.com:8443/search?email=user@domain.com",
            ),
            (
                "https://intranet:8080/search?email=user@domain.com",
                "https://intranet:8080/search?email=user@domain.com",
            ),
            (
                "http://intranet:8080/search?email=user@domain.com",
                "http://intranet:8080/search?email=user@domain.com",
            ),
            (
                "https://example.com#section@1",
                "https://example.com#section@1",
            ),
            (
                "https://intranet:8080#section@domain.com",
                "https://intranet:8080#section@domain.com",
            ),
            (
                "https://intranet:8080?email=user@domain.com",
                "https://intranet:8080?email=user@domain.com",
            ),
            (
                "https://example.com/user@domain.com",
                "https://example.com/user@domain.com",
            ),
            (
                "https://example.com/path/to/resource",
                "https://example.com/path/to/resource",
            ),
            // Additional Explorer 1 & Challenger coverage
            (
                "http://alice:p@ss/w@proxy.example.com",
                "http://***@proxy.example.com",
            ),
            (
                "http://alice:p@ss/w@127.0.0.1:10808/search?email=user@domain.com",
                "http://***@127.0.0.1:10808/search?email=user@domain.com",
            ),
            (
                "http://alice:p?w=1@127.0.0.1:10808",
                "http://***@127.0.0.1:10808",
            ),
            (
                "http://alice:1234?w@127.0.0.1:10808",
                "http://***@127.0.0.1:10808",
            ),
        ];

        assert!(cases.len() >= 85);
        for (input, expected) in cases {
            assert_eq!(sanitize_error_message(input), expected, "input: {input}");
        }
    }

    #[test]
    fn parses_leading_host_and_port_grammar_cases() {
        assert_eq!(
            parse_leading_host_and_port("[fe80::1%eth0]:10808"),
            Some(("[fe80::1%eth0]", Some(10808), 20))
        );
        assert_eq!(
            parse_leading_host_and_port("[fe80::1%25eth0.1]:10808"),
            Some(("[fe80::1%25eth0.1]", Some(10808), 24))
        );
        assert_eq!(
            parse_leading_host_and_port("[::1]:10808"),
            Some(("[::1]", Some(10808), 11))
        );
        assert_eq!(parse_leading_host_and_port("[fe80::1%]"), None);
        assert_eq!(parse_leading_host_and_port("[%eth0]"), None);
        assert_eq!(parse_leading_host_and_port("[fe80::1%eth0%1]"), None);
        assert_eq!(parse_leading_host_and_port("alice:pass"), None);
        assert_eq!(parse_leading_host_and_port("127.0.0.1:10808:8080"), None);
        assert_eq!(
            parse_leading_host_and_port("127.0.0.1:10808:timeout"),
            Some(("127.0.0.1", Some(10808), 15))
        );
        assert_eq!(
            parse_leading_host_and_port("proxy.example.com:timeout"),
            Some(("proxy.example.com", None, 17))
        );
        assert_eq!(
            parse_leading_host_and_port("127.0.0.1:10808(backup)"),
            Some(("127.0.0.1", Some(10808), 15))
        );
        assert_eq!(
            parse_leading_host_and_port("127.0.0.1:10808[1]"),
            Some(("127.0.0.1", Some(10808), 15))
        );
        assert_eq!(
            parse_leading_host_and_port("127.0.0.1:10808<next>"),
            Some(("127.0.0.1", Some(10808), 15))
        );
    }

    #[test]
    fn resolves_r4_multi_url_scoring_eligibility_and_scheme_split_challenges() {
        let cases = [
            // Challenge 1: Multi-URL boundaries (!, ):, :non-ascii-word + sep)
            (
                "http://alice:pw@127.0.0.1:10808!https://bob:secret@10.0.0.1:8080",
                "http://***@127.0.0.1:10808!https://***@10.0.0.1:8080",
            ),
            (
                "proxy(http://alice:pw@127.0.0.1:10808):https://bob:secret@10.0.0.1:8080",
                "proxy(http://***@127.0.0.1:10808):https://***@10.0.0.1:8080",
            ),
            (
                "http://alice:pw@127.0.0.1:10808:超时,https://bob:secret@10.0.0.1:8080",
                "http://***@127.0.0.1:10808:超时,https://***@10.0.0.1:8080",
            ),
            (
                "http://alice:pw@127.0.0.1:10808:超时，https://bob:secret@10.0.0.1:8080",
                "http://***@127.0.0.1:10808:超时，https://***@10.0.0.1:8080",
            ),
            (
                "http://alice:pw@127.0.0.1:10808:超时，代理2：https://bob:secret@10.0.0.1:8080",
                "http://***@127.0.0.1:10808:超时，代理2：https://***@10.0.0.1:8080",
            ),
            // Challenge 2: strong_authority ranks above no_query_eq
            (
                "http://alice:p@ss?w=1@127.0.0.1:10808",
                "http://***@127.0.0.1:10808",
            ),
            (
                "http://alice:p@ss?k=v@proxy.example.com:8080",
                "http://***@proxy.example.com:8080",
            ),
            (
                "https://alice:p/w@proxy.example.com:8443/search?email=user@127.0.0.1:8080",
                "https://***@proxy.example.com:8443/search?email=user@127.0.0.1:8080",
            ),
            // Challenge 3: ?= with port.is_some(), and non-credential intranet:port/alpha@domain
            (
                "http://alice/pw?k=1@127.0.0.1:10808",
                "http://***@127.0.0.1:10808",
            ),
            (
                "http://alice:1234/pw?k=1@127.0.0.1:10808",
                "http://***@127.0.0.1:10808",
            ),
            (
                "https://intranet:8080/user@domain.com",
                "https://intranet:8080/user@domain.com",
            ),
            // Challenge 4: Do not over-split inside userinfo containing ://
            (
                "http://alice:1234,pw,a://b@127.0.0.1:10808",
                "http://***@127.0.0.1:10808",
            ),
            (
                "http://alice,pw,ab://c@127.0.0.1:10808",
                "http://***@127.0.0.1:10808",
            ),
            (
                "http://alice:1234/pw,a://b@127.0.0.1:10808",
                "http://***@127.0.0.1:10808",
            ),
            (
                "http://alice.smith/a://b@127.0.0.1:10808",
                "http://***@127.0.0.1:10808",
            ),
            (
                "http://alice:1234/a?b=c://d@127.0.0.1:10808",
                "http://***@127.0.0.1:10808",
            ),
            // Challenge 5: Uncommon trailing authority boundaries
            (
                "http://alice:pw@127.0.0.1:10808(backup)",
                "http://***@127.0.0.1:10808(backup)",
            ),
            (
                "http://alice:pw@127.0.0.1:10808[1]",
                "http://***@127.0.0.1:10808[1]",
            ),
            (
                "http://alice:pw@127.0.0.1:10808<next>",
                "http://***@127.0.0.1:10808<next>",
            ),
            (
                "http://alice:pw@proxy.example.com:timeout",
                "http://***@proxy.example.com:timeout",
            ),
        ];

        for (input, expected) in cases {
            assert_eq!(sanitize_error_message(input), expected, "input: {input}");
        }
    }

    #[test]
    fn fuzz_10000_utf8_cjk_url_redaction_never_panics_or_hangs() {
        const FRAGMENTS: &[&str] = &[
            "http://",
            "https://",
            "socks5://",
            "a://b",
            "alice",
            "bob",
            "1234",
            "pw",
            "用户",
            "密码",
            "代理：",
            "，联系",
            "失败",
            "@",
            "/",
            "?",
            "#",
            ":",
            "!",
            ",",
            "|",
            ";",
            "(",
            ")",
            "[",
            "]",
            "\"",
            "'",
            "127.0.0.1:10808",
            "proxy.example.com",
            "[fe80::1%eth0]:10808",
            "[::1]:10808",
            "foo@bar.com",
            "email=user@domain.com",
            " ",
            "。",
            "（",
            "）",
        ];

        let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
        let mut next_u64 = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };

        for case_idx in 0..10_000 {
            let parts = (next_u64() % 12) + 1;
            let mut input = String::new();
            for _ in 0..parts {
                let frag = FRAGMENTS[(next_u64() as usize) % FRAGMENTS.len()];
                input.push_str(frag);
            }
            let sanitized = sanitize_error_message(&input);
            assert!(
                sanitized.len() <= input.len() + 3 * input.matches("://").count(),
                "unexpected growth on case {case_idx}: input={input:?}, sanitized={sanitized:?}"
            );
        }
    }

    #[test]
    fn resolves_m1_challenger_r5_multi_url_intranet_and_userinfo_scheme_edge_cases() {
        let cases = [
            // 1. Multi-URL separators & '-' / '.' scheme boundaries
            (
                "http://alice:pw@127.0.0.1:10808-https://bob:secret@10.0.0.1:8080",
                "http://***@127.0.0.1:10808-https://***@10.0.0.1:8080",
            ),
            (
                "http://alice:pw@127.0.0.1:10808.https://bob:secret@10.0.0.1:8080",
                "http://***@127.0.0.1:10808.https://***@10.0.0.1:8080",
            ),
            (
                "proxy(http://alice:pw@127.0.0.1:10808):timeout,https://bob:secret@10.0.0.1:8080",
                "proxy(http://***@127.0.0.1:10808):timeout,https://***@10.0.0.1:8080",
            ),
            (
                "http://alice:pw@127.0.0.1:10808,next=https://bob:secret@10.0.0.1:8080",
                "http://***@127.0.0.1:10808,next=https://***@10.0.0.1:8080",
            ),
            (
                "http://alice:pw@127.0.0.1:10808&next=https://bob:secret@10.0.0.1:8080",
                "http://***@127.0.0.1:10808&next=https://***@10.0.0.1:8080",
            ),
            (
                "http://alice:pw@127.0.0.1:10808,backup:https://bob:secret@10.0.0.1:8080",
                "http://***@127.0.0.1:10808,backup:https://***@10.0.0.1:8080",
            ),
            (
                "http://alice:pw@127.0.0.1:10808:timeout:https://bob:secret@10.0.0.1:8080",
                "http://***@127.0.0.1:10808:timeout:https://***@10.0.0.1:8080",
            ),
            // 2. Intranet :port REST/email-in-path false positives
            (
                "https://intranet:8080/v1/user@domain.com",
                "https://intranet:8080/v1/user@domain.com",
            ),
            (
                "https://intranet:8080/user_1@domain.com",
                "https://intranet:8080/user_1@domain.com",
            ),
            (
                "https://intranet:8080/user-1@domain.com",
                "https://intranet:8080/user-1@domain.com",
            ),
            (
                "https://intranet:8080/user.name@domain.com",
                "https://intranet:8080/user.name@domain.com",
            ),
            (
                "http://alice:1234/56@proxy.example.com",
                "http://***@proxy.example.com",
            ),
            (
                "http://alice:1234/a://b@proxy.example.com",
                "http://***@proxy.example.com",
            ),
            // 3. Userinfo '://' over-split suppression
            (
                "http://alice:1234/a?b=xy://d@127.0.0.1:10808",
                "http://***@127.0.0.1:10808",
            ),
            (
                "http://alice:1234/a?b=ab://d@127.0.0.1:10808",
                "http://***@127.0.0.1:10808",
            ),
            (
                "http://alice:1234/a?b=cde://d@127.0.0.1:10808",
                "http://***@127.0.0.1:10808",
            ),
            (
                "http://alice:1234/a?b=ftp://d@127.0.0.1:10808",
                "http://***@127.0.0.1:10808",
            ),
            (
                "http://alice:1234/a?b=c&k=xy://d@127.0.0.1:10808",
                "http://***@127.0.0.1:10808",
            ),
        ];

        for (input, expected) in cases {
            assert_eq!(sanitize_error_message(input), expected, "input: {input}");
        }
    }

    #[test]
    fn redacts_multi_url_across_colon_slash_v1_dash_and_v1_colon_boundaries() {
        let cases = [
            // ':' boundary
            (
                "http://u1:SECRET_ONE@127.0.0.1:10808:https://u2:SECRET_TWO@127.0.0.1:10808",
                "http://***@127.0.0.1:10808:https://***@127.0.0.1:10808",
            ),
            (
                "http://u1:SECRET_ONE@intranet:8080:https://u2:SECRET_TWO@127.0.0.1:10808",
                "http://***@intranet:8080:https://***@127.0.0.1:10808",
            ),
            (
                "http://intranet:8080:https://u2:SECRET_TWO@127.0.0.1:10808",
                "http://intranet:8080:https://***@127.0.0.1:10808",
            ),
            // '/' boundary
            (
                "http://u1:SECRET_ONE@127.0.0.1:10808/https://u2:SECRET_TWO@127.0.0.1:10808",
                "http://***@127.0.0.1:10808/https://***@127.0.0.1:10808",
            ),
            (
                "http://u1:SECRET_ONE@intranet:8080/https://u2:SECRET_TWO@127.0.0.1:10808",
                "http://***@intranet:8080/https://***@127.0.0.1:10808",
            ),
            (
                "http://intranet:8080/https://u2:SECRET_TWO@127.0.0.1:10808",
                "http://intranet:8080/https://***@127.0.0.1:10808",
            ),
            // '/v1-' boundary
            (
                "http://u1:SECRET_ONE@127.0.0.1:10808/v1-https://u2:SECRET_TWO@127.0.0.1:10808",
                "http://***@127.0.0.1:10808/v1-https://***@127.0.0.1:10808",
            ),
            (
                "http://u1:SECRET_ONE@intranet:8080/v1-https://u2:SECRET_TWO@127.0.0.1:10808",
                "http://***@intranet:8080/v1-https://***@127.0.0.1:10808",
            ),
            (
                "http://intranet:8080/v1-https://u2:SECRET_TWO@127.0.0.1:10808",
                "http://intranet:8080/v1-https://***@127.0.0.1:10808",
            ),
            // '/v1:' boundary
            (
                "http://u1:SECRET_ONE@127.0.0.1:10808/v1:https://u2:SECRET_TWO@127.0.0.1:10808",
                "http://***@127.0.0.1:10808/v1:https://***@127.0.0.1:10808",
            ),
            (
                "http://u1:SECRET_ONE@intranet:8080/v1:https://u2:SECRET_TWO@127.0.0.1:10808",
                "http://***@intranet:8080/v1:https://***@127.0.0.1:10808",
            ),
            (
                "http://intranet:8080/v1:https://u2:SECRET_TWO@127.0.0.1:10808",
                "http://intranet:8080/v1:https://***@127.0.0.1:10808",
            ),
            // '-' boundary on single-label intranet:port
            (
                "http://intranet:8080-https://u2:SECRET_TWO@127.0.0.1:10808",
                "http://intranet:8080-https://***@127.0.0.1:10808",
            ),
        ];

        for (input, expected) in cases {
            let out = sanitize_error_message(input);
            assert_eq!(out, expected, "input: {input}");
            assert!(!out.contains("SECRET_ONE"), "leaked SECRET_ONE: {out}");
            assert!(!out.contains("SECRET_TWO"), "leaked SECRET_TWO: {out}");
        }
    }

    #[test]
    fn redacts_multi_url_across_ampersand_and_plus_boundaries() {
        let cases = [
            // '&' boundaries across explicit hosts, single-label intranet:port, and queries
            (
                "http://u1:SECRET_ONE@127.0.0.1:10808&https://u2:SECRET_TWO@127.0.0.1:10808",
                "http://***@127.0.0.1:10808&https://***@127.0.0.1:10808",
            ),
            (
                "http://u1:SECRET_ONE@proxy.example.com:8080&socks5://u2:SECRET_TWO@127.0.0.1:10808",
                "http://***@proxy.example.com:8080&socks5://***@127.0.0.1:10808",
            ),
            (
                "http://u1:SECRET_ONE@intranet:8080&https://u2:SECRET_TWO@intranet:8080",
                "http://***@intranet:8080&https://***@intranet:8080",
            ),
            (
                "http://u1:SECRET_ONE@intranet:8080?a=1&https://u2:SECRET_TWO@127.0.0.1:10808",
                "http://***@intranet:8080?a=1&https://***@127.0.0.1:10808",
            ),
            (
                "http://u1:SECRET_ONE@intranet:8080/v1?a=1&https://u2:SECRET_TWO@127.0.0.1:10808",
                "http://***@intranet:8080/v1?a=1&https://***@127.0.0.1:10808",
            ),
            (
                "http://u1:SECRET_ONE@127.0.0.1:10808&foo=1&https://u2:SECRET_TWO@127.0.0.1:10808",
                "http://***@127.0.0.1:10808&foo=1&https://***@127.0.0.1:10808",
            ),
            (
                "http://intranet:8080&https://u2:SECRET_TWO@127.0.0.1:10808",
                "http://intranet:8080&https://***@127.0.0.1:10808",
            ),
            (
                "http://intranet:8080?a=1&https://u2:SECRET_TWO@127.0.0.1:10808",
                "http://intranet:8080?a=1&https://***@127.0.0.1:10808",
            ),
            (
                "http://alice:pw@127.0.0.1:8080/a?x=1&y=2",
                "http://***@127.0.0.1:8080/a?x=1&y=2",
            ),
            // '+' boundaries across explicit hosts and single-label intranet:port
            (
                "http://u1:SECRET_ONE@127.0.0.1:10808+https://u2:SECRET_TWO@127.0.0.1:10808",
                "http://***@127.0.0.1:10808+https://***@127.0.0.1:10808",
            ),
            (
                "http://u1:SECRET_ONE@127.0.0.1:10808+foo=1+https://u2:SECRET_TWO@127.0.0.1:10808",
                "http://***@127.0.0.1:10808+foo=1+https://***@127.0.0.1:10808",
            ),
            (
                "http://u1:SECRET_ONE@127.0.0.1:10808&foo=1+https://u2:SECRET_TWO@127.0.0.1:10808",
                "http://***@127.0.0.1:10808&foo=1+https://***@127.0.0.1:10808",
            ),
            (
                "http://u1:SECRET_ONE@127.0.0.1:10808+foo=1&https://u2:SECRET_TWO@127.0.0.1:10808",
                "http://***@127.0.0.1:10808+foo=1&https://***@127.0.0.1:10808",
            ),
            (
                "http://u1:SECRET_ONE@proxy.example.com:8080+https://u2:SECRET_TWO@127.0.0.1:10808",
                "http://***@proxy.example.com:8080+https://***@127.0.0.1:10808",
            ),
            (
                "http://u1:SECRET_ONE@intranet:8080+https://u2:SECRET_TWO@127.0.0.1:10808",
                "http://***@intranet:8080+https://***@127.0.0.1:10808",
            ),
            (
                "http://u1:SECRET_ONE@proxy.example.com+https://u2:SECRET_TWO@127.0.0.1:10808",
                "http://***@proxy.example.com+https://***@127.0.0.1:10808",
            ),
            // Preserve query scheme suppression with '+' separator
            (
                "http://alice:1234/a?b=c+xy://d@127.0.0.1:10808",
                "http://***@127.0.0.1:10808",
            ),
            (
                "http://alice:1234/a?b=c+ftp://d@127.0.0.1:10808",
                "http://***@127.0.0.1:10808",
            ),
        ];

        for (input, expected) in cases {
            let out = sanitize_error_message(input);
            assert_eq!(out, expected, "input: {input}");
            assert!(!out.contains("SECRET_ONE"), "leaked SECRET_ONE: {out}");
            assert!(!out.contains("SECRET_TWO"), "leaked SECRET_TWO: {out}");
            assert!(!out.contains("pw@"), "leaked pw: {out}");
        }
    }

    #[test]
    fn redacts_full_multi_url_matrix_without_credential_leaks() {
        let schemes1 = [
            "http://u1:SECRET_ONE@",
            "socks5://u1:SECRET_ONE@",
            "http://",
        ];
        let hosts1 = [
            "127.0.0.1:10808",
            "proxy.example.com:8080",
            "intranet:8080",
            "proxy.example.com",
        ];
        let trails = [
            "",
            "/v1",
            "?a=1",
            "+foo=1",
            "&foo=1",
            ":timeout",
            "/v1?a=1",
        ];
        let seps = [",", "|", "&", "+", "-", "/", ":", ";"];
        let schemes2 = ["https", "socks5"];

        let mut total_cases = 0usize;
        for s1 in schemes1 {
            for h1 in hosts1 {
                for trail in trails {
                    for sep in seps {
                        for s2 in schemes2 {
                            let input =
                                format!("{s1}{h1}{trail}{sep}{s2}://u2:SECRET_TWO@127.0.0.1:10808");
                            let out = sanitize_error_message(&input);
                            assert!(
                                !out.contains("SECRET_ONE"),
                                "leaked SECRET_ONE in {input:?} -> {out:?}"
                            );
                            assert!(
                                !out.contains("SECRET_TWO"),
                                "leaked SECRET_TWO in {input:?} -> {out:?}"
                            );
                            total_cases += 1;
                        }
                    }
                }
            }
        }
        assert_eq!(total_cases, 1344);

        // Bracketed IPv6 with trailing '-' before second URL
        let ipv6_dash = "http://u1:SECRET_ONE@[::1]-https://u2:SECRET_TWO@127.0.0.1:10808";
        let out_v6 = sanitize_error_message(ipv6_dash);
        assert_eq!(
            out_v6,
            "http://***@[::1]-https://***@127.0.0.1:10808"
        );

        // Non-credential & single-label host protections preserved
        assert_eq!(
            sanitize_error_message("https://intranet:8080/v1/user@domain.com"),
            "https://intranet:8080/v1/user@domain.com"
        );
        assert_eq!(
            sanitize_error_message("https://example.com/search?email=user@domain.com"),
            "https://example.com/search?email=user@domain.com"
        );
        assert_eq!(parse_leading_host_and_port("myhost-"), None);
        assert_eq!(parse_leading_host_and_port("bad-host-:8080"), None);
    }

    #[test]
    fn redacts_invalid_zero_and_out_of_range_port_proxy_urls_without_intranet_false_positives() {
        let cases = [
            (
                "connect failed via socks5://bob:OutRangePortSecret@127.0.0.1:99999 (timeout)",
                "connect failed via socks5://***@127.0.0.1:99999 (timeout)",
            ),
            (
                "connect failed via socks5://bob:ZeroPortSecret@127.0.0.1:0 (timeout)",
                "connect failed via socks5://***@127.0.0.1:0 (timeout)",
            ),
            (
                "connect failed via socks5://bob:p@ss:w0rd@127.0.0.1:99999 (timeout)",
                "connect failed via socks5://***@127.0.0.1:99999 (timeout)",
            ),
            (
                "socks5://bob:HugePortSecret@127.0.0.1:999999999999",
                "socks5://***@127.0.0.1:999999999999",
            ),
            (
                "http://alice:pw@[::1]:0",
                "http://***@[::1]:0",
            ),
            (
                "socks5://u1:SECRET_ONE@127.0.0.1:99999,http://u2:SECRET_TWO@127.0.0.1:0",
                "socks5://***@127.0.0.1:99999,http://***@127.0.0.1:0",
            ),
            (
                "https://intranet:0/v1/user@domain.com",
                "https://intranet:0/v1/user@domain.com",
            ),
            (
                "https://intranet:99999/v1/user@domain.com",
                "https://intranet:99999/v1/user@domain.com",
            ),
        ];

        for (input, expected) in cases {
            let out = sanitize_error_message(input);
            assert_eq!(out, expected, "input: {input}");
        }

        let ui_out_range = UiError::from(AppError::ProxyConfig(
            "connect failed via socks5://bob:OutRangePortSecret@127.0.0.1:99999 (timeout)"
                .to_string(),
        ));
        assert_eq!(ui_out_range.code, "proxy_config_error");
        assert_eq!(
            ui_out_range.detail.as_deref(),
            Some("connect failed via socks5://***@127.0.0.1:99999 (timeout)")
        );
        assert!(!ui_out_range.to_string().contains("OutRangePortSecret"));

        let ui_zero_port = UiError::from(AppError::ProxyConfig(
            "connect failed via socks5://bob:ZeroPortSecret@127.0.0.1:0 (timeout)".to_string(),
        ));
        assert_eq!(ui_zero_port.code, "proxy_config_error");
        assert_eq!(
            ui_zero_port.detail.as_deref(),
            Some("connect failed via socks5://***@127.0.0.1:0 (timeout)")
        );
        assert!(!ui_zero_port.to_string().contains("ZeroPortSecret"));
    }
}
