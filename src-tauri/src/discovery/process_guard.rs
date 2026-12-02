use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::OwnedMutexGuard;
use tokio_util::sync::CancellationToken;

use crate::error::{AppError, AppResult};

use super::canonical_tdata_key;
use super::scanner::{DiscoveryProcessInfo, collect_running_processes, resolve_process_candidate};

pub trait ProcessInspector: Send + Sync {
    fn list_running(&self) -> AppResult<Vec<DiscoveryProcessInfo>>;
}

pub trait WindowCloser: Send + Sync {
    fn send_wm_close(&self, pids: &[u32]) -> AppResult<usize>;
    fn send_end_session(&self, pids: &[u32]) -> AppResult<usize>;
    fn is_pid_alive(&self, pid: u32) -> bool;
}

pub trait ProcessLauncher: Send + Sync {
    fn launch(&self, spec: &RelaunchSpec) -> AppResult<()>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelaunchSpec {
    pub exe_path: PathBuf,
    pub launch_args: Vec<String>,
    pub working_dir: Option<PathBuf>,
}

#[derive(Debug, Clone)]
pub struct ProcessGuardConfig {
    pub wm_close_timeout: Duration,
    pub end_session_timeout: Duration,
    pub poll_interval: Duration,
    pub tcp_drain_delay: Duration,
}

impl Default for ProcessGuardConfig {
    fn default() -> Self {
        Self {
            wm_close_timeout: Duration::from_millis(1_500),
            end_session_timeout: Duration::from_millis(2_500),
            poll_interval: Duration::from_millis(50),
            tcp_drain_delay: Duration::from_millis(2_000),
        }
    }
}

#[derive(Debug, Clone)]
pub struct AcquireOptions {
    pub client_id: String,
    pub tdata_path: PathBuf,
    pub auto_restart: bool,
    pub force_close: bool,
    pub fallback_exe_path: Option<PathBuf>,
    pub fallback_launch_args: Vec<String>,
    pub appdata_dir: Option<PathBuf>,
}

/// 基于 `sysinfo` 的默认进程检测器。
#[derive(Debug, Default)]
pub struct SysinfoProcessInspector;

impl ProcessInspector for SysinfoProcessInspector {
    fn list_running(&self) -> AppResult<Vec<DiscoveryProcessInfo>> {
        collect_running_processes()
    }
}

/// 基于独立子进程的默认客户端启动器。
#[derive(Debug, Default)]
pub struct StdProcessLauncher;

impl ProcessLauncher for StdProcessLauncher {
    fn launch(&self, spec: &RelaunchSpec) -> AppResult<()> {
        let mut cmd = Command::new(&spec.exe_path);
        cmd.args(&spec.launch_args);
        if let Some(dir) = &spec.working_dir {
            cmd.current_dir(dir);
        }
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        cmd.spawn().map_err(|e| {
            AppError::ProcessGuard(format!(
                "自动重启客户端 {} 失败: {e}",
                spec.exe_path.display()
            ))
        })?;
        Ok(())
    }
}

/// Win32 优雅关闭器：先发送 `WM_CLOSE`，托盘常驻窗口未退出时补发 `WM_QUERYENDSESSION`/`WM_ENDSESSION`。
#[derive(Debug, Default)]
pub struct Win32WindowCloser;

#[cfg(windows)]
impl WindowCloser for Win32WindowCloser {
    fn send_wm_close(&self, pids: &[u32]) -> AppResult<usize> {
        use windows::Win32::Foundation::{LPARAM, WPARAM};
        use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_CLOSE};

        let hwnds = collect_windows_for_pids(pids);
        let mut sent = 0usize;
        for hwnd in hwnds {
            if unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) }.is_ok() {
                sent += 1;
            }
        }
        Ok(sent)
    }

    fn send_end_session(&self, pids: &[u32]) -> AppResult<usize> {
        use windows::Win32::Foundation::{LPARAM, WPARAM};
        use windows::Win32::UI::WindowsAndMessaging::{
            SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_ENDSESSION, WM_QUERYENDSESSION,
        };

        let hwnds = collect_windows_for_pids(pids);
        let mut sent = 0usize;
        for hwnd in hwnds {
            if !pids.iter().any(|&pid| self.is_pid_alive(pid)) {
                break;
            }
            let mut query_result = 0usize;
            let _ = unsafe {
                SendMessageTimeoutW(
                    hwnd,
                    WM_QUERYENDSESSION,
                    WPARAM(0),
                    LPARAM(0),
                    SMTO_ABORTIFHUNG,
                    500,
                    Some(&mut query_result),
                )
            };
            if !pids.iter().any(|&pid| self.is_pid_alive(pid)) {
                sent += 1;
                break;
            }
            let _ = unsafe {
                SendMessageTimeoutW(
                    hwnd,
                    WM_ENDSESSION,
                    WPARAM(1),
                    LPARAM(0),
                    SMTO_ABORTIFHUNG,
                    1_000,
                    None,
                )
            };
            sent += 1;
        }
        Ok(sent)
    }

    fn is_pid_alive(&self, pid: u32) -> bool {
        use windows::Win32::Foundation::{CloseHandle, ERROR_ACCESS_DENIED, GetLastError, STILL_ACTIVE};
        use windows::Win32::System::Threading::{
            GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        };

        match unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) } {
            Ok(handle) => {
                let mut exit_code: u32 = 0;
                let ok = unsafe { GetExitCodeProcess(handle, &mut exit_code) }.is_ok();
                let _ = unsafe { CloseHandle(handle) };
                ok && exit_code == STILL_ACTIVE.0 as u32
            }
            Err(_) => {
                let err = unsafe { GetLastError() };
                err == ERROR_ACCESS_DENIED
            }
        }
    }
}

#[cfg(windows)]
fn collect_windows_for_pids(pids: &[u32]) -> Vec<windows::Win32::Foundation::HWND> {
    use windows::Win32::Foundation::{HWND, LPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{EnumWindows, GetWindowThreadProcessId};
    use windows::core::BOOL;

    struct EnumState<'a> {
        pids: &'a [u32],
        hwnds: Vec<HWND>,
    }

    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let state = unsafe { &mut *(lparam.0 as *mut EnumState<'_>) };
        let mut proc_id: u32 = 0;
        unsafe {
            GetWindowThreadProcessId(hwnd, Some(&mut proc_id));
        }
        if state.pids.contains(&proc_id) {
            state.hwnds.push(hwnd);
        }
        BOOL(1)
    }

    let mut state = EnumState {
        pids,
        hwnds: Vec::new(),
    };
    let _ = unsafe { EnumWindows(Some(enum_proc), LPARAM((&mut state as *mut EnumState<'_>) as isize)) };
    state.hwnds
}

#[cfg(not(windows))]
impl WindowCloser for Win32WindowCloser {
    fn send_wm_close(&self, _pids: &[u32]) -> AppResult<usize> {
        Ok(0)
    }

    fn send_end_session(&self, _pids: &[u32]) -> AppResult<usize> {
        Ok(0)
    }

    fn is_pid_alive(&self, _pid: u32) -> bool {
        false
    }
}

/// 按规范化 `tdata_path` 协调独占访问，仅优雅关闭并恢复匹配的客户端实例。
pub struct ProcessGuard {
    locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    inspector: Arc<dyn ProcessInspector>,
    closer: Arc<dyn WindowCloser>,
    launcher: Arc<dyn ProcessLauncher>,
    config: ProcessGuardConfig,
}

impl Default for ProcessGuard {
    fn default() -> Self {
        Self::new()
    }
}

impl ProcessGuard {
    pub fn new() -> Self {
        Self::with_deps(
            Arc::new(SysinfoProcessInspector),
            Arc::new(Win32WindowCloser),
            Arc::new(StdProcessLauncher),
            ProcessGuardConfig::default(),
        )
    }

    pub fn with_deps(
        inspector: Arc<dyn ProcessInspector>,
        closer: Arc<dyn WindowCloser>,
        launcher: Arc<dyn ProcessLauncher>,
        config: ProcessGuardConfig,
    ) -> Self {
        Self {
            locks: Mutex::new(HashMap::new()),
            inspector,
            closer,
            launcher,
            config,
        }
    }

    pub fn lock_for(&self, tdata_path: &Path) -> Arc<tokio::sync::Mutex<()>> {
        let key = canonical_tdata_key(tdata_path);
        let mut map = self
            .locks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Arc::clone(
            map.entry(key)
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))),
        )
    }

    pub async fn acquire(
        &self,
        opts: AcquireOptions,
        cancel: CancellationToken,
    ) -> AppResult<ClientSessionLease> {
        if cancel.is_cancelled() {
            return Err(AppError::Cancelled);
        }

        let mutex = self.lock_for(&opts.tdata_path);
        let lock_guard = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(AppError::Cancelled),
            guard = mutex.lock_owned() => guard,
        };

        let target_key = canonical_tdata_key(&opts.tdata_path);
        let inspector = Arc::clone(&self.inspector);
        let processes = run_blocking_cancellable(&cancel, move || inspector.list_running()).await?;

        let mut matching_pids = Vec::new();
        let mut detected_exe: Option<PathBuf> = None;
        let mut detected_args: Vec<String> = Vec::new();
        let mut detected_cwd: Option<PathBuf> = None;

        for proc_info in processes {
            let Some(resolved) =
                resolve_process_candidate(&proc_info, opts.appdata_dir.as_deref())
            else {
                continue;
            };
            if canonical_tdata_key(&resolved.tdata_path) == target_key {
                matching_pids.push(proc_info.pid);
                if detected_exe.is_none() {
                    detected_exe = resolved.exe_path;
                    detected_args = resolved.launch_args;
                    detected_cwd = proc_info.cwd;
                }
            }
        }

        if matching_pids.is_empty() {
            return Ok(ClientSessionLease {
                _lock_guard: lock_guard,
                relaunch_spec: None,
                launcher: Arc::clone(&self.launcher),
                closed_pids: Vec::new(),
            });
        }

        if !opts.auto_restart && !opts.force_close {
            return Err(AppError::ClientRunningConfirmationRequired {
                client_id: opts.client_id,
                pids: matching_pids,
            });
        }

        let exe_path = detected_exe
            .or(opts.fallback_exe_path)
            .ok_or_else(|| {
                AppError::ProcessGuard(format!(
                    "缺少客户端 {} 的可执行文件路径，无法在关闭后自动恢复，已拒绝关闭",
                    opts.client_id
                ))
            })?;
        let launch_args = if !detected_args.is_empty() {
            detected_args
        } else {
            opts.fallback_launch_args
        };
        let working_dir = detected_cwd.or_else(|| exe_path.parent().map(Path::to_path_buf));

        let spec = RelaunchSpec {
            exe_path,
            launch_args,
            working_dir,
        };

        // 发送关闭信号前先激活自动重启守卫，确保关闭过程中取消或出错时仍能恢复原客户端。
        let mut arm = RelaunchArm {
            spec: Some(spec.clone()),
            launcher: Arc::clone(&self.launcher),
        };

        {
            let closer = Arc::clone(&self.closer);
            let pids = matching_pids.clone();
            run_blocking_cancellable(&cancel, move || closer.send_wm_close(&pids)).await?;
        }
        let mut alive = self
            .wait_until_exited(&matching_pids, self.config.wm_close_timeout, &cancel)
            .await?;

        if !alive.is_empty() {
            {
                let closer = Arc::clone(&self.closer);
                let pids = alive.clone();
                run_blocking_cancellable(&cancel, move || closer.send_end_session(&pids)).await?;
            }
            alive = self
                .wait_until_exited(&alive, self.config.end_session_timeout, &cancel)
                .await?;
        }

        if !alive.is_empty() {
            let _ = arm.spec.take();
            return Err(AppError::ProcessGuard(format!(
                "客户端 {} 未能在超时内优雅退出（残留 PID: {alive:?}）",
                opts.client_id
            )));
        }

        if !self.config.tcp_drain_delay.is_zero() {
            tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(AppError::Cancelled),
                _ = tokio::time::sleep(self.config.tcp_drain_delay) => {}
            }
        }

        let relaunch_spec = arm.spec.take();
        Ok(ClientSessionLease {
            _lock_guard: lock_guard,
            relaunch_spec,
            launcher: Arc::clone(&self.launcher),
            closed_pids: matching_pids,
        })
    }

    async fn wait_until_exited(
        &self,
        pids: &[u32],
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> AppResult<Vec<u32>> {
        let deadline = Instant::now() + timeout;
        loop {
            let closer = Arc::clone(&self.closer);
            let pids_vec = pids.to_vec();
            let alive: Vec<u32> = run_blocking_cancellable(cancel, move || {
                Ok(pids_vec
                    .into_iter()
                    .filter(|&pid| closer.is_pid_alive(pid))
                    .collect())
            })
            .await?;

            if alive.is_empty() || Instant::now() >= deadline {
                return Ok(alive);
            }

            tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(AppError::Cancelled),
                _ = tokio::time::sleep(self.config.poll_interval) => {}
            }
        }
    }
}

async fn run_blocking_cancellable<T, F>(cancel: &CancellationToken, f: F) -> AppResult<T>
where
    T: Send + 'static,
    F: FnOnce() -> AppResult<T> + Send + 'static,
{
    if cancel.is_cancelled() {
        return Err(AppError::Cancelled);
    }
    let mut handle = tokio::task::spawn_blocking(f);
    tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(AppError::Cancelled),
        res = &mut handle => match res {
            Ok(inner) => inner,
            Err(join_err) => Err(AppError::ProcessGuard(format!(
                "进程守护阻塞任务执行异常: {join_err}"
            ))),
        },
    }
}

struct RelaunchArm {
    spec: Option<RelaunchSpec>,
    launcher: Arc<dyn ProcessLauncher>,
}

impl Drop for RelaunchArm {
    fn drop(&mut self) {
        if let Some(spec) = self.spec.take()
            && let Err(err) = self.launcher.launch(&spec)
        {
            tracing::error!("自动重启客户端失败: {err}");
        }
    }
}

/// 独占访问指定 `tdata` 目录的 RAII 租约，释放或取消时自动恢复被关闭的原客户端。
pub struct ClientSessionLease {
    _lock_guard: OwnedMutexGuard<()>,
    relaunch_spec: Option<RelaunchSpec>,
    launcher: Arc<dyn ProcessLauncher>,
    closed_pids: Vec<u32>,
}

impl ClientSessionLease {
    pub fn closed_pids(&self) -> &[u32] {
        &self.closed_pids
    }

    pub fn will_relaunch(&self) -> bool {
        self.relaunch_spec.is_some()
    }

    pub fn release(mut self) -> AppResult<bool> {
        if let Some(spec) = self.relaunch_spec.take() {
            self.launcher.launch(&spec)?;
            return Ok(true);
        }
        Ok(false)
    }
}

impl Drop for ClientSessionLease {
    fn drop(&mut self) {
        if let Some(spec) = self.relaunch_spec.take()
            && let Err(err) = self.launcher.launch(&spec)
        {
            tracing::error!("Drop 自动重启客户端失败: {err}");
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    struct MockInspector {
        processes: Mutex<Vec<DiscoveryProcessInfo>>,
    }

    impl ProcessInspector for MockInspector {
        fn list_running(&self) -> AppResult<Vec<DiscoveryProcessInfo>> {
            Ok(self.processes.lock().unwrap().clone())
        }
    }

    struct MockCloser {
        alive: Mutex<HashSet<u32>>,
        wm_close_calls: Mutex<Vec<Vec<u32>>>,
        end_session_calls: Mutex<Vec<Vec<u32>>>,
        exit_on_wm_close: bool,
    }

    impl WindowCloser for MockCloser {
        fn send_wm_close(&self, pids: &[u32]) -> AppResult<usize> {
            self.wm_close_calls.lock().unwrap().push(pids.to_vec());
            if self.exit_on_wm_close {
                let mut alive = self.alive.lock().unwrap();
                for pid in pids {
                    alive.remove(pid);
                }
            }
            Ok(pids.len())
        }

        fn send_end_session(&self, pids: &[u32]) -> AppResult<usize> {
            self.end_session_calls.lock().unwrap().push(pids.to_vec());
            let mut alive = self.alive.lock().unwrap();
            for pid in pids {
                alive.remove(pid);
            }
            Ok(pids.len())
        }

        fn is_pid_alive(&self, pid: u32) -> bool {
            self.alive.lock().unwrap().contains(&pid)
        }
    }

    #[derive(Default)]
    struct MockLauncher {
        launched: Mutex<Vec<RelaunchSpec>>,
    }

    impl ProcessLauncher for MockLauncher {
        fn launch(&self, spec: &RelaunchSpec) -> AppResult<()> {
            self.launched.lock().unwrap().push(spec.clone());
            Ok(())
        }
    }

    fn fast_config() -> ProcessGuardConfig {
        ProcessGuardConfig {
            wm_close_timeout: Duration::from_millis(80),
            end_session_timeout: Duration::from_millis(80),
            poll_interval: Duration::from_millis(10),
            tcp_drain_delay: Duration::from_millis(10),
        }
    }

    #[tokio::test]
    async fn isolates_matching_client_requires_confirmation_and_relaunches_on_drop() {
        let root = tempfile::tempdir().unwrap();
        let client_a = root.path().join("ClientA");
        let client_b = root.path().join("ClientB");
        std::fs::create_dir_all(client_a.join("tdata")).unwrap();
        std::fs::create_dir_all(client_b.join("tdata")).unwrap();

        let exe_a = client_a.join("Telegram.exe");
        let exe_b = client_b.join("Telegram.exe");
        let inspector = Arc::new(MockInspector {
            processes: Mutex::new(vec![
                DiscoveryProcessInfo {
                    pid: 101,
                    name: "Telegram.exe".into(),
                    exe_path: Some(exe_a.clone()),
                    cmd: vec![exe_a.display().to_string(), "-workdir".into(), client_a.display().to_string()],
                    cwd: Some(client_a.clone()),
                },
                DiscoveryProcessInfo {
                    pid: 202,
                    name: "Telegram.exe".into(),
                    exe_path: Some(exe_b.clone()),
                    cmd: vec![exe_b.display().to_string()],
                    cwd: Some(client_b.clone()),
                },
            ]),
        });
        let closer = Arc::new(MockCloser {
            alive: Mutex::new(HashSet::from([101, 202])),
            wm_close_calls: Mutex::new(Vec::new()),
            end_session_calls: Mutex::new(Vec::new()),
            exit_on_wm_close: false,
        });
        let launcher = Arc::new(MockLauncher::default());
        let guard = ProcessGuard::with_deps(
            inspector,
            closer.clone() as Arc<dyn WindowCloser>,
            launcher.clone() as Arc<dyn ProcessLauncher>,
            fast_config(),
        );

        // 未确认且未开启自动重启时，返回确认错误且不发送关闭信号
        let err = guard
            .acquire(
                AcquireOptions {
                    client_id: "c_a".into(),
                    tdata_path: client_a.join("tdata"),
                    auto_restart: false,
                    force_close: false,
                    fallback_exe_path: None,
                    fallback_launch_args: Vec::new(),
                    appdata_dir: None,
                },
                CancellationToken::new(),
            )
            .await
            .err()
            .unwrap();
        assert!(matches!(err, AppError::ClientRunningConfirmationRequired { pids, .. } if pids == vec![101]));
        assert!(closer.wm_close_calls.lock().unwrap().is_empty());

        // 确认后仅关闭 ClientA（含托盘 WM_ENDSESSION 回退），离开作用域时自动重启
        {
            let lease = guard
                .acquire(
                    AcquireOptions {
                        client_id: "c_a".into(),
                        tdata_path: client_a.join("tdata"),
                        auto_restart: false,
                        force_close: true,
                        fallback_exe_path: None,
                        fallback_launch_args: Vec::new(),
                        appdata_dir: None,
                    },
                    CancellationToken::new(),
                )
                .await
                .unwrap();
            assert_eq!(lease.closed_pids(), &[101]);
            assert!(closer.is_pid_alive(202));
        }

        let launched = launcher.launched.lock().unwrap();
        assert_eq!(launched.len(), 1);
        assert_eq!(launched[0].exe_path, exe_a);
        assert_eq!(launched[0].launch_args, vec!["-workdir", &client_a.display().to_string()]);
    }
}
