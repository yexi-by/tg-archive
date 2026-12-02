use std::future::Future;
use std::num::NonZeroU32;
use std::path::Path;
use std::time::Duration;

use grammers_client::Client;
use grammers_client::client::ClientConfiguration;
use grammers_mtsender::{AutoSleep, ConnectionParams, InvocationError, SenderPool, SenderPoolHandle};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::error::{AppError, AppResult, sanitize_error_message};
use crate::models::{AccountSlot, ProxyConfig};

use super::proxy::{self, LoopbackTunnelGuard};
use super::tdata_bridge::{
    PasscodeVault, TELEGRAM_DESKTOP_API_ID, TdataAccountSession, load_account_session,
};

pub const DEFAULT_SHUTDOWN_TIMEOUT: Duration = Duration::from_millis(1_500);
const DEFAULT_ABORT_SETTLE_TIMEOUT: Duration = Duration::from_millis(100);

#[derive(Debug, Clone)]
pub struct SessionConnectOptions {
    pub proxy: ProxyConfig,
    pub flood_sleep_threshold: Duration,
    pub flood_retries: NonZeroU32,
    pub shutdown_timeout: Duration,
}

impl Default for SessionConnectOptions {
    fn default() -> Self {
        Self {
            proxy: ProxyConfig::default(),
            flood_sleep_threshold: Duration::from_secs(30),
            flood_retries: NonZeroU32::new(3).expect("non-zero retry count"),
            shutdown_timeout: DEFAULT_SHUTDOWN_TIMEOUT,
        }
    }
}

pub struct TelegramSessionHandle {
    slot: AccountSlot,
    client: Client,
    pool_handle: SenderPoolHandle,
    runner_handle: Option<JoinHandle<()>>,
    session_cancel: CancellationToken,
    shutdown_timeout: Duration,
    effective_proxy_label: String,
    _relay_guard: Option<LoopbackTunnelGuard>,
}

impl TelegramSessionHandle {
    pub fn client(&self) -> &Client {
        &self.client
    }

    pub fn slot(&self) -> &AccountSlot {
        &self.slot
    }

    pub fn pool_handle(&self) -> &SenderPoolHandle {
        &self.pool_handle
    }

    pub fn effective_proxy_label(&self) -> &str {
        &self.effective_proxy_label
    }

    pub fn runner_finished(&self) -> bool {
        self.runner_handle
            .as_ref()
            .is_none_or(JoinHandle::is_finished)
    }

    pub fn last_relay_error(&self) -> Option<String> {
        self._relay_guard
            .as_ref()
            .and_then(LoopbackTunnelGuard::last_error)
    }

    /// Maps an `InvocationError`, promoting any recorded upstream HTTP/TLS proxy failure
    /// into a clear `AppError::ProxyConfig`.
    pub fn map_invocation_error(&self, err: InvocationError) -> AppError {
        if let Some(proxy_err) = self.last_relay_error() {
            return AppError::ProxyConfig(proxy_err);
        }
        AppError::Telegram(sanitize_error_message(&err.to_string()))
    }

    pub async fn shutdown(self) {
        let timeout = self.shutdown_timeout;
        self.shutdown_within(timeout).await;
    }

    /// Cancels active relay/network waits, requests `SenderPoolHandle::quit()`,
    /// awaits the runner up to `timeout`, aborts it if stalled, and drops the relay guard.
    pub async fn shutdown_within(mut self, timeout: Duration) {
        self.session_cancel.cancel();
        let _ = self.pool_handle.quit();

        if let Some(mut handle) = self.runner_handle.take()
            && tokio::time::timeout(timeout, &mut handle).await.is_err()
        {
            handle.abort();
            let _ = tokio::time::timeout(DEFAULT_ABORT_SETTLE_TIMEOUT, handle).await;
        }

        drop(self._relay_guard.take());
    }
}

impl Drop for TelegramSessionHandle {
    fn drop(&mut self) {
        self.session_cancel.cancel();
        let _ = self.pool_handle.quit();
        if let Some(handle) = self.runner_handle.take() {
            handle.abort();
        }
    }
}

/// Connects a single unlocked [`TdataAccountSession`] into a [`TelegramSessionHandle`].
pub async fn connect_from_session(
    account: TdataAccountSession,
    opts: &SessionConnectOptions,
    cancel: &CancellationToken,
) -> AppResult<TelegramSessionHandle> {
    if cancel.is_cancelled() {
        return Err(AppError::Cancelled);
    }

    let session_cancel = cancel.child_token();
    let resolved = proxy::resolve_proxy(&opts.proxy, &session_cancel).await?;

    let params = ConnectionParams {
        proxy_url: resolved.proxy_url,
        retry_policy: Box::new(AutoSleep {
            tries: opts.flood_retries,
            threshold: opts.flood_sleep_threshold,
            io_errors_as_flood_of: Some(Duration::from_secs(1)),
        }),
        ..ConnectionParams::default()
    };

    let pool = SenderPool::with_configuration(account.session, TELEGRAM_DESKTOP_API_ID, params);
    // Drop unused update stream so read-only archival sessions never log channel backpressure.
    drop(pool.updates);

    let pool_handle = pool.handle.thin.clone();
    let client = Client::with_configuration(
        pool.handle,
        ClientConfiguration {
            auto_cache_peers: true,
        },
    );
    let runner_handle = tokio::spawn(pool.runner.run());

    Ok(TelegramSessionHandle {
        slot: account.slot,
        client,
        pool_handle,
        runner_handle: Some(runner_handle),
        session_cancel,
        shutdown_timeout: opts.shutdown_timeout,
        effective_proxy_label: resolved.effective_label,
        _relay_guard: resolved.relay_guard,
    })
}

/// Loads an account slot from `tdata_path` and builds a [`TelegramSessionHandle`].
pub async fn connect_account_session(
    client_id: &str,
    tdata_path: &Path,
    passcode: Option<&str>,
    target_user_id: i64,
    opts: &SessionConnectOptions,
    cancel: &CancellationToken,
) -> AppResult<TelegramSessionHandle> {
    if cancel.is_cancelled() {
        return Err(AppError::Cancelled);
    }
    let account = load_account_session(client_id, tdata_path, passcode, target_user_id)?;
    connect_from_session(account, opts, cancel).await
}

/// Loads an account slot using [`PasscodeVault`] and builds a [`TelegramSessionHandle`].
pub async fn connect_account_session_with_vault(
    client_id: &str,
    tdata_path: &Path,
    vault: &PasscodeVault,
    target_user_id: i64,
    opts: &SessionConnectOptions,
    cancel: &CancellationToken,
) -> AppResult<TelegramSessionHandle> {
    let passcode = vault.get_passcode(client_id);
    connect_account_session(
        client_id,
        tdata_path,
        passcode.as_deref().map(String::as_str),
        target_user_id,
        opts,
        cancel,
    )
    .await
}

/// Races an arbitrary async operation against `cancel` so `AutoSleep` flood waits
/// or network stalls abort cleanly with `AppError::Cancelled`.
pub async fn run_cancellable<T, F>(cancel: &CancellationToken, fut: F) -> AppResult<T>
where
    F: Future<Output = AppResult<T>>,
{
    if cancel.is_cancelled() {
        return Err(AppError::Cancelled);
    }
    tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(AppError::Cancelled),
        res = fut => res,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;
    use tokio::net::TcpListener;

    use crate::models::ProxyMode;
    use crate::telegram::tdata_bridge::tests::SyntheticTdataBuilder;

    #[tokio::test]
    async fn creates_session_handle_from_synthetic_tdata_and_shuts_down_cleanly() {
        let dir = SyntheticTdataBuilder::new()
            .add_account(0, 2, 100_001, [0x42u8; 256])
            .build();

        let opts = SessionConnectOptions {
            proxy: ProxyConfig {
                mode: ProxyMode::Direct,
                custom_url: None,
            },
            ..SessionConnectOptions::default()
        };

        let cancel = CancellationToken::new();
        let handle = connect_account_session(
            "client_synth",
            dir.path(),
            None,
            100_001,
            &opts,
            &cancel,
        )
        .await
        .expect("build TelegramSessionHandle");

        assert_eq!(handle.slot().id, "client_synth:100001");
        assert_eq!(handle.slot().user_id, 100_001);
        assert_eq!(handle.slot().dc_id, 2);
        assert_eq!(handle.effective_proxy_label(), "direct");
        assert!(!handle.runner_finished());

        let _client_ref = handle.client();
        let _pool_ref = handle.pool_handle();

        let started = Instant::now();
        handle.shutdown().await;
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[tokio::test]
    async fn bounded_shutdown_aborts_stalled_runner_under_3s_sla() {
        use std::sync::Arc;

        let blackhole = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind blackhole listener");
        let blackhole_addr = blackhole.local_addr().unwrap();

        let connected_notify = Arc::new(tokio::sync::Notify::new());
        let connected_signal = Arc::clone(&connected_notify);
        // Accept connections and intentionally hold them silent so SenderPoolRunner::create_connection stalls.
        let blackhole_task = tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((stream, _)) = blackhole.accept().await {
                held.push(stream);
                connected_signal.notify_one();
            }
        });

        let dir = SyntheticTdataBuilder::new()
            .add_account(0, 2, 100_001, [0x42u8; 256])
            .build();

        let opts = SessionConnectOptions {
            proxy: ProxyConfig {
                mode: ProxyMode::Custom,
                custom_url: Some(format!("socks5://{blackhole_addr}")),
            },
            shutdown_timeout: Duration::from_millis(250),
            ..SessionConnectOptions::default()
        };

        let cancel = CancellationToken::new();
        let handle = connect_account_session(
            "client_stall",
            dir.path(),
            None,
            100_001,
            &opts,
            &cancel,
        )
        .await
        .expect("create stalled session handle");

        let client_clone = handle.client().clone();
        let stalled_rpc = tokio::spawn(async move { client_clone.get_me().await });

        // Wait deterministically until SenderPoolRunner connects to the blackhole socket.
        tokio::time::timeout(Duration::from_secs(2), connected_notify.notified())
            .await
            .expect("SenderPoolRunner must connect to blackhole proxy before shutdown");

        let started = Instant::now();
        handle.shutdown_within(Duration::from_millis(300)).await;
        let elapsed = started.elapsed();

        assert!(
            elapsed < Duration::from_secs(3),
            "bounded shutdown took {elapsed:?}, exceeding 3s SLA"
        );

        let rpc_res = tokio::time::timeout(Duration::from_secs(1), stalled_rpc)
            .await
            .expect("stalled rpc future should fail promptly after runner abort")
            .expect("join rpc task");
        assert!(rpc_res.is_err());

        blackhole_task.abort();
    }

    #[tokio::test]
    async fn run_cancellable_aborts_immediately_when_token_cancels() {
        use std::sync::Arc;

        let started_notify = Arc::new(tokio::sync::Notify::new());
        let started_waiter = Arc::clone(&started_notify);
        let cancel = CancellationToken::new();
        let cancel_clone = cancel.clone();
        tokio::spawn(async move {
            started_waiter.notified().await;
            cancel_clone.cancel();
        });

        let started = Instant::now();
        let res: AppResult<()> = run_cancellable(&cancel, async {
            started_notify.notify_one();
            tokio::time::sleep(Duration::from_secs(10)).await;
            Ok(())
        })
        .await;
        assert!(matches!(res, Err(AppError::Cancelled)));
        assert!(started.elapsed() < Duration::from_secs(1));
    }
}
