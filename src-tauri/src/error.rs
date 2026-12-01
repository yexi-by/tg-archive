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
        let authority_end = remainder
            .find(|c: char| c.is_whitespace() || matches!(c, '/' | '?' | '#' | '"' | '\'' | ')'))
            .unwrap_or(remainder.len());
        let authority = &remainder[..authority_end];

        if let Some(at_idx) = authority.rfind('@') {
            result.push_str("***@");
            result.push_str(&authority[at_idx + 1..]);
        } else {
            result.push_str(authority);
        }

        cursor = scheme_end + authority_end;
    }

    result.push_str(&raw[cursor..]);
    result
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
}
