use std::fmt;

use serde::{Deserialize, Serialize};

#[derive(Debug, thiserror::Error)]
pub enum AppError {
    #[error("文件读写失败: {0}")]
    Io(#[from] std::io::Error),

    #[error("数据库操作失败: {0}")]
    Database(#[from] rusqlite::Error),

    #[error("JSON 序列化失败: {0}")]
    Json(#[from] serde_json::Error),

    #[error("输入参数无效: {0}")]
    InvalidInput(String),

    #[error("未找到目标资源: {0}")]
    NotFound(String),

    #[error("客户端 {client_id} 需要输入本地密码")]
    PasscodeRequired { client_id: String },

    #[error("客户端 {client_id} 的本地密码不正确")]
    InvalidPasscode { client_id: String },

    #[error("未在 {0} 找到 tdata 密钥索引文件")]
    KeyFileNotFound(String),

    #[error("客户端 {0} 未检测到已登录账号")]
    NoAccounts(String),

    #[error("客户端 {client_id} 正在运行，需要确认关闭（PID: {pids:?}）")]
    ClientRunningConfirmationRequired { client_id: String, pids: Vec<u32> },

    #[error("进程守护异常: {0}")]
    ProcessGuard(String),

    #[error("代理配置错误: {0}")]
    ProxyConfig(String),

    #[error("Telegram 协议通信错误: {0}")]
    Telegram(String),

    #[error("操作已取消")]
    Cancelled,

    #[error("内部错误: {0}")]
    Internal(String),
}

pub type AppResult<T> = Result<T, AppError>;

/// 返回给前端界面的结构化错误对象。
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
                detail: Some(e.to_string()),
                retryable: true,
            },
            AppError::Database(e) => Self {
                code: "database_error".to_string(),
                message: "本地缓存数据库操作失败".to_string(),
                detail: Some(e.to_string()),
                retryable: true,
            },
            AppError::Json(e) => Self {
                code: "serialization_error".to_string(),
                message: "数据序列化失败".to_string(),
                detail: Some(e.to_string()),
                retryable: false,
            },
            AppError::InvalidInput(msg) => Self {
                code: "invalid_input".to_string(),
                message: "输入参数无效".to_string(),
                detail: Some(msg),
                retryable: false,
            },
            AppError::NotFound(msg) => Self {
                code: "not_found".to_string(),
                message: "未找到目标记录或路径".to_string(),
                detail: Some(msg),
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
                detail: Some(path),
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
                detail: Some(msg),
                retryable: true,
            },
            AppError::ProxyConfig(msg) => Self {
                code: "proxy_config_error".to_string(),
                message: "代理配置无效或连接失败".to_string(),
                detail: Some(msg),
                retryable: true,
            },
            AppError::Telegram(msg) => Self {
                code: "telegram_error".to_string(),
                message: "Telegram 网络通信异常".to_string(),
                detail: Some(msg),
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
                detail: Some(msg),
                retryable: false,
            },
        }
    }
}
