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

/// Default production inspector backed by `sysinfo 0.40`.
#[derive(Debug, Default)]
pub struct SysinfoProcessInspector;

impl ProcessInspector for SysinfoProcessInspector {
    fn list_running(&self) -> AppResult<Vec<DiscoveryProcessInfo>> {
        collect_running_processes()
    }
}

/// Default production launcher using detached `std::process::Command::spawn()`.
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
                "failed to relaunch client {}: {e}",
                spec.exe_path.display()
            ))
        })?;
        Ok(())
    }
}

/// Default production Win32 window closer using `EnumWindows`, `WM_CLOSE`, and
/// `WM_QUERYENDSESSION`/`WM_ENDSESSION` fallback for tray-minimized Qt windows.
#[derive(Debug, Default)]
pub struct Win32WindowCloser;

#[cfg(windows)]
impl WindowCloser for Win32WindowCloser {
    fn send_wm_close(&self, pids: &[u32]) -> AppResult<usize> {
        use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
        use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_CLOSE};

        let hwnds = collect_hwnds_for_pids(pids);
        if !hwnds.is_empty() {
            let mut posted = 0usize;
            for hwnd in hwnds {
                let res = unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) };
                if res.is_ok() {
                    posted += 1;
                }
            }
            let _ = HWND::default();
            return Ok(posted);
        }

        Ok(send_wm_close_other_desktops(pids))
    }

    fn send_end_session(&self, pids: &[u32]) -> AppResult<usize> {
        let hwnds = collect_hwnds_for_pids(pids);
        if !hwnds.is_empty() {
            return Ok(dispatch_end_session_to_hwnds(self, pids, hwnds));
        }

        Ok(send_end_session_other_desktops(self, pids))
    }

    fn is_pid_alive(&self, pid: u32) -> bool {
        use windows::Win32::Foundation::{
            CloseHandle, ERROR_ACCESS_DENIED, GetLastError, STILL_ACTIVE, WAIT_TIMEOUT,
        };
        use windows::Win32::System::Threading::{
            GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
            PROCESS_SYNCHRONIZE, WaitForSingleObject,
        };

        let handle = unsafe {
            OpenProcess(
                PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
                false,
                pid,
            )
        };
        match handle {
            Ok(h) => {
                let wait = unsafe { WaitForSingleObject(h, 0) };
                let mut exit_code: u32 = 0;
                let got_code = unsafe { GetExitCodeProcess(h, &mut exit_code) }.is_ok();
                let _ = unsafe { CloseHandle(h) };
                wait == WAIT_TIMEOUT && (!got_code || exit_code == STILL_ACTIVE.0 as u32)
            }
            Err(_) => {
                let err = unsafe { GetLastError() };
                err == ERROR_ACCESS_DENIED
            }
        }
    }
}

#[cfg(windows)]
fn dispatch_end_session_to_hwnds(
    closer: &Win32WindowCloser,
    pids: &[u32],
    hwnds: Vec<windows::Win32::Foundation::HWND>,
) -> usize {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_ENDSESSION, WM_QUERYENDSESSION,
    };

    if hwnds.is_empty() {
        return 0;
    }

    let raw_hwnds: Vec<usize> = hwnds.into_iter().map(|h| h.0 as usize).collect();
    let next_idx = AtomicUsize::new(0);
    let sent = AtomicUsize::new(0);
    let worker_count = raw_hwnds.len().min(16);
    let deadline = Instant::now() + Duration::from_millis(1_500);

    std::thread::scope(|scope| {
        for _ in 0..worker_count {
            scope.spawn(|| {
                loop {
                    if Instant::now() >= deadline {
                        break;
                    }
                    if !pids.iter().any(|&pid| closer.is_pid_alive(pid)) {
                        break;
                    }
                    let idx = next_idx.fetch_add(1, Ordering::Relaxed);
                    let Some(&raw_hwnd) = raw_hwnds.get(idx) else {
                        break;
                    };
                    let hwnd = HWND(raw_hwnd as *mut std::ffi::c_void);

                    let query_timeout_ms = deadline
                        .saturating_duration_since(Instant::now())
                        .as_millis()
                        .min(500) as u32;
                    if query_timeout_ms == 0 {
                        break;
                    }
                    let mut query_result: usize = 0;
                    let _ = unsafe {
                        SendMessageTimeoutW(
                            hwnd,
                            WM_QUERYENDSESSION,
                            WPARAM(0),
                            LPARAM(0),
                            SMTO_ABORTIFHUNG,
                            query_timeout_ms,
                            Some(&mut query_result),
                        )
                    };

                    if !pids.iter().any(|&pid| closer.is_pid_alive(pid)) {
                        sent.fetch_add(1, Ordering::Relaxed);
                        break;
                    }

                    let end_timeout_ms = deadline
                        .saturating_duration_since(Instant::now())
                        .as_millis()
                        .min(1_000) as u32;
                    if end_timeout_ms > 0 {
                        let _ = unsafe {
                            SendMessageTimeoutW(
                                hwnd,
                                WM_ENDSESSION,
                                WPARAM(1),
                                LPARAM(0),
                                SMTO_ABORTIFHUNG,
                                end_timeout_ms,
                                None,
                            )
                        };
                    }
                    sent.fetch_add(1, Ordering::Relaxed);
                }
            });
        }
    });

    sent.load(Ordering::Relaxed)
}

#[cfg(windows)]
fn list_accessible_desktop_names() -> Vec<String> {
    use windows::Win32::Foundation::LPARAM;
    use windows::Win32::System::StationsAndDesktops::{EnumDesktopsW, GetProcessWindowStation};
    use windows::core::{BOOL, PCWSTR};

    unsafe extern "system" fn enum_desktop_proc(name: PCWSTR, lparam: LPARAM) -> BOOL {
        let out = unsafe { &mut *(lparam.0 as *mut Vec<String>) };
        if !name.is_null() {
            let s = unsafe { name.to_string() }.unwrap_or_default();
            if !s.is_empty() {
                out.push(s);
            }
        }
        BOOL(1)
    }

    let mut names = Vec::new();
    if let Ok(hwinsta) = unsafe { GetProcessWindowStation() } {
        let ptr = (&mut names as *mut Vec<String>) as isize;
        let _ = unsafe { EnumDesktopsW(Some(hwinsta), Some(enum_desktop_proc), LPARAM(ptr)) };
    }
    names
}

#[cfg(windows)]
fn open_desktop_for_messages(name: &str) -> Option<windows::Win32::System::StationsAndDesktops::HDESK> {
    use windows::Win32::System::StationsAndDesktops::{
        DESKTOP_ENUMERATE, DESKTOP_READOBJECTS, DESKTOP_WRITEOBJECTS, OpenDesktopW,
    };
    use windows::core::PCWSTR;

    let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    let access = DESKTOP_READOBJECTS.0 | DESKTOP_WRITEOBJECTS.0 | DESKTOP_ENUMERATE.0;
    unsafe { OpenDesktopW(PCWSTR(wide.as_ptr()), Default::default(), false, access) }.ok()
}

#[cfg(windows)]
struct ThreadDesktopGuard {
    hdesk: Option<windows::Win32::System::StationsAndDesktops::HDESK>,
    orig_desktop: Option<windows::Win32::System::StationsAndDesktops::HDESK>,
}

#[cfg(windows)]
impl ThreadDesktopGuard {
    fn attach(desktop_name: &str) -> Option<Self> {
        use windows::Win32::System::StationsAndDesktops::{
            CloseDesktop, GetThreadDesktop, SetThreadDesktop,
        };
        use windows::Win32::System::Threading::GetCurrentThreadId;

        let hdesk = open_desktop_for_messages(desktop_name)?;
        // Capture the thread's original desktop BEFORE SetThreadDesktop(hdesk).
        // Never call CloseDesktop on handles returned by GetThreadDesktop.
        let orig_desktop = unsafe { GetThreadDesktop(GetCurrentThreadId()) }
            .ok()
            .filter(|d| !d.is_invalid());
        if unsafe { SetThreadDesktop(hdesk) }.is_err() {
            let _ = unsafe { CloseDesktop(hdesk) };
            return None;
        }
        Some(Self {
            hdesk: Some(hdesk),
            orig_desktop,
        })
    }

    fn restore_and_close_inner(&mut self) -> Option<windows::core::Result<()>> {
        use windows::Win32::System::StationsAndDesktops::{CloseDesktop, SetThreadDesktop};

        let hdesk = self.hdesk.take()?;
        if let Some(orig) = self.orig_desktop.take() {
            let _ = unsafe { SetThreadDesktop(orig) };
        }
        Some(unsafe { CloseDesktop(hdesk) })
    }

    #[cfg(test)]
    fn detach_and_close(mut self) -> windows::core::Result<()> {
        self.restore_and_close_inner().unwrap_or(Ok(()))
    }
}

#[cfg(windows)]
impl Drop for ThreadDesktopGuard {
    fn drop(&mut self) {
        if let Some(Err(err)) = self.restore_and_close_inner() {
            tracing::warn!("CloseDesktop failed after restoring thread desktop: {err}");
        }
    }
}

#[cfg(windows)]
fn send_wm_close_other_desktops(pids: &[u32]) -> usize {
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_CLOSE};

    let mut total = 0usize;
    for desktop_name in list_accessible_desktop_names() {
        let pids_owned = pids.to_vec();
        let posted = std::thread::spawn(move || {
            let Some(_desktop_guard) = ThreadDesktopGuard::attach(&desktop_name) else {
                return 0usize;
            };
            let mut count = 0usize;
            for hwnd in collect_hwnds_for_pids(&pids_owned) {
                if unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) }.is_ok() {
                    count += 1;
                }
            }
            count
        })
        .join()
        .unwrap_or(0);
        total += posted;
    }
    total
}

#[cfg(windows)]
fn send_end_session_other_desktops(closer: &Win32WindowCloser, pids: &[u32]) -> usize {
    let mut total = 0usize;
    for desktop_name in list_accessible_desktop_names() {
        if !pids.iter().any(|&pid| closer.is_pid_alive(pid)) {
            break;
        }
        let pids_owned = pids.to_vec();
        let desktop_copy = desktop_name.clone();
        // Run inside a dedicated thread attached to the target desktop so
        // SendMessageTimeoutW operates on valid desktop HWNDs.
        let sent = std::thread::spawn(move || {
            let Some(_desktop_guard) = ThreadDesktopGuard::attach(&desktop_copy) else {
                return 0usize;
            };
            let hwnds = collect_hwnds_for_pids(&pids_owned);
            if hwnds.is_empty() {
                return 0usize;
            }
            dispatch_end_session_to_hwnds_on_desktop(pids_owned, hwnds, &desktop_copy)
        })
        .join()
        .unwrap_or(0);
        total += sent;
    }
    total
}

#[cfg(windows)]
fn dispatch_end_session_to_hwnds_on_desktop(
    pids: Vec<u32>,
    hwnds: Vec<windows::Win32::Foundation::HWND>,
    desktop_name: &str,
) -> usize {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_ENDSESSION, WM_QUERYENDSESSION,
    };

    let raw_hwnds: Vec<usize> = hwnds.into_iter().map(|h| h.0 as usize).collect();
    let next_idx = AtomicUsize::new(0);
    let sent = AtomicUsize::new(0);
    let worker_count = raw_hwnds.len().min(16);
    let deadline = Instant::now() + Duration::from_millis(1_500);
    let closer = Win32WindowCloser;

    std::thread::scope(|scope| {
        for _ in 0..worker_count {
            scope.spawn(|| {
                let Some(_desktop_guard) = ThreadDesktopGuard::attach(desktop_name) else {
                    return;
                };
                loop {
                    if Instant::now() >= deadline {
                        break;
                    }
                    if !pids.iter().any(|&pid| closer.is_pid_alive(pid)) {
                        break;
                    }
                    let idx = next_idx.fetch_add(1, Ordering::Relaxed);
                    let Some(&raw_hwnd) = raw_hwnds.get(idx) else {
                        break;
                    };
                    let hwnd = HWND(raw_hwnd as *mut std::ffi::c_void);

                    let query_timeout_ms = deadline
                        .saturating_duration_since(Instant::now())
                        .as_millis()
                        .min(500) as u32;
                    if query_timeout_ms == 0 {
                        break;
                    }
                    let mut query_result: usize = 0;
                    let _ = unsafe {
                        SendMessageTimeoutW(
                            hwnd,
                            WM_QUERYENDSESSION,
                            WPARAM(0),
                            LPARAM(0),
                            SMTO_ABORTIFHUNG,
                            query_timeout_ms,
                            Some(&mut query_result),
                        )
                    };

                    if !pids.iter().any(|&pid| closer.is_pid_alive(pid)) {
                        sent.fetch_add(1, Ordering::Relaxed);
                        break;
                    }

                    let end_timeout_ms = deadline
                        .saturating_duration_since(Instant::now())
                        .as_millis()
                        .min(1_000) as u32;
                    if end_timeout_ms > 0 {
                        let _ = unsafe {
                            SendMessageTimeoutW(
                                hwnd,
                                WM_ENDSESSION,
                                WPARAM(1),
                                LPARAM(0),
                                SMTO_ABORTIFHUNG,
                                end_timeout_ms,
                                None,
                            )
                        };
                    }
                    sent.fetch_add(1, Ordering::Relaxed);
                }
            });
        }
    });

    sent.load(Ordering::Relaxed)
}

#[cfg(windows)]
fn collect_hwnds_for_pids(target_pids: &[u32]) -> Vec<windows::Win32::Foundation::HWND> {
    use windows::Win32::Foundation::{HWND, LPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{EnumWindows, GetWindowThreadProcessId};
    use windows::core::BOOL;

    struct EnumContext<'a> {
        target_pids: &'a [u32],
        hwnds: Vec<HWND>,
    }

    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = unsafe { &mut *(lparam.0 as *mut EnumContext<'_>) };
        let mut pid: u32 = 0;
        unsafe {
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
        }
        if pid != 0 && ctx.target_pids.contains(&pid) {
            ctx.hwnds.push(hwnd);
        }
        BOOL(1)
    }

    let mut ctx = EnumContext {
        target_pids,
        hwnds: Vec::new(),
    };
    let ptr = (&mut ctx as *mut EnumContext<'_>) as isize;
    let _ = unsafe { EnumWindows(Some(enum_proc), LPARAM(ptr)) };
    ctx.hwnds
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

/// Coordinates exclusive access per canonical `tdata_path`, isolating and
/// gracefully closing/relaunching only the matching running client instance.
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
        let mut guard = self
            .locks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard
            .entry(key)
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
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
        let mutex_guard = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(AppError::Cancelled),
            guard = mutex.lock_owned() => guard,
        };

        let target_key = canonical_tdata_key(&opts.tdata_path);
        let inspector = Arc::clone(&self.inspector);
        let appdata_dir = opts.appdata_dir.clone();
        let (matching_pids, detected_exe, detected_args, detected_cwd) =
            run_blocking_cancellable(&cancel, move || {
                let running = inspector.list_running()?;
                let mut matching_pids = Vec::new();
                let mut detected_exe: Option<PathBuf> = None;
                let mut detected_args: Vec<String> = Vec::new();
                let mut detected_cwd: Option<PathBuf> = None;

                for proc in running {
                    if let Some(resolved) = resolve_process_candidate(&proc, appdata_dir.as_deref())
                        && canonical_tdata_key(&resolved.tdata_path) == target_key
                    {
                        matching_pids.push(proc.pid);
                        if detected_exe.is_none() {
                            detected_exe = resolved.exe_path;
                            detected_args = resolved.launch_args;
                            detected_cwd = resolved.working_dir;
                        }
                    }
                }
                Ok((matching_pids, detected_exe, detected_args, detected_cwd))
            })
            .await?;

        if matching_pids.is_empty() {
            return Ok(ClientSessionLease {
                relaunch_spec: None,
                launcher: Arc::clone(&self.launcher),
                _mutex_guard: mutex_guard,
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
                    "cannot close running client {} without executable path for relaunch",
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

        // Arm relaunch before sending close signals so cancellation/errors after
        // closing begins never leave the client un-relaunched.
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
            // Process refused graceful exit and is still running; disarm relaunch so
            // we do not spawn a duplicate instance and fail safely before MTProto.
            let _ = arm.spec.take();
            return Err(AppError::ProcessGuard(format!(
                "client {} did not exit gracefully (remaining pids: {alive:?})",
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

        let disarmed_spec = arm.spec.take();
        Ok(ClientSessionLease {
            relaunch_spec: disarmed_spec,
            launcher: Arc::clone(&self.launcher),
            _mutex_guard: mutex_guard,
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
            let pids_owned = pids.to_vec();
            let alive = run_blocking_cancellable(cancel, move || {
                Ok(pids_owned
                    .into_iter()
                    .filter(|&pid| closer.is_pid_alive(pid))
                    .collect::<Vec<u32>>())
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
                "blocking process guard task failed: {join_err}"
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
        if let Some(spec) = self.spec.take() {
            let _ = self.launcher.launch(&spec);
        }
    }
}

/// RAII lease guarding exclusive MTProto access to a client's `tdata` directory.
///
/// Guarantees automatic client relaunch on both [`ClientSessionLease::release`]
/// and synchronous [`Drop`] (including cancellation and error unwinding).
pub struct ClientSessionLease {
    relaunch_spec: Option<RelaunchSpec>,
    launcher: Arc<dyn ProcessLauncher>,
    _mutex_guard: OwnedMutexGuard<()>,
}

impl ClientSessionLease {
    pub fn was_client_closed(&self) -> bool {
        self.relaunch_spec.is_some()
    }

    pub async fn release(mut self) -> AppResult<bool> {
        if let Some(spec) = self.relaunch_spec.take() {
            self.launcher.launch(&spec)?;
            Ok(true)
        } else {
            Ok(false)
        }
    }
}

impl Drop for ClientSessionLease {
    fn drop(&mut self) {
        if let Some(spec) = self.relaunch_spec.take() {
            let _ = self.launcher.launch(&spec);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use tempfile::TempDir;

    struct MockInspector {
        processes: Mutex<Vec<DiscoveryProcessInfo>>,
    }

    impl ProcessInspector for MockInspector {
        fn list_running(&self) -> AppResult<Vec<DiscoveryProcessInfo>> {
            Ok(self.processes.lock().unwrap().clone())
        }
    }

    struct MockWindowCloser {
        wm_close_pids: Mutex<Vec<u32>>,
        end_session_pids: Mutex<Vec<u32>>,
        alive_pids: Mutex<Vec<u32>>,
        exit_on_wm_close: bool,
        exit_on_end_session: bool,
        on_drained: Option<Arc<tokio::sync::Notify>>,
    }

    impl MockWindowCloser {
        fn new(initial_alive: Vec<u32>, exit_on_wm_close: bool, exit_on_end_session: bool) -> Self {
            Self {
                wm_close_pids: Mutex::new(Vec::new()),
                end_session_pids: Mutex::new(Vec::new()),
                alive_pids: Mutex::new(initial_alive),
                exit_on_wm_close,
                exit_on_end_session,
                on_drained: None,
            }
        }

        fn with_on_drained_notify(mut self, notify: Arc<tokio::sync::Notify>) -> Self {
            self.on_drained = Some(notify);
            self
        }
    }

    impl WindowCloser for MockWindowCloser {
        fn send_wm_close(&self, pids: &[u32]) -> AppResult<usize> {
            self.wm_close_pids.lock().unwrap().extend_from_slice(pids);
            if self.exit_on_wm_close {
                self.alive_pids.lock().unwrap().retain(|p| !pids.contains(p));
            }
            Ok(pids.len())
        }

        fn send_end_session(&self, pids: &[u32]) -> AppResult<usize> {
            self.end_session_pids.lock().unwrap().extend_from_slice(pids);
            if self.exit_on_end_session {
                self.alive_pids.lock().unwrap().retain(|p| !pids.contains(p));
            }
            Ok(pids.len())
        }

        fn is_pid_alive(&self, pid: u32) -> bool {
            let alive = self.alive_pids.lock().unwrap().contains(&pid);
            if !alive
                && (!self.wm_close_pids.lock().unwrap().is_empty()
                    || !self.end_session_pids.lock().unwrap().is_empty())
                && let Some(notify) = &self.on_drained
            {
                notify.notify_one();
            }
            alive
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

    fn fast_test_config() -> ProcessGuardConfig {
        ProcessGuardConfig {
            wm_close_timeout: Duration::from_millis(80),
            end_session_timeout: Duration::from_millis(80),
            poll_interval: Duration::from_millis(10),
            tcp_drain_delay: Duration::from_millis(20),
        }
    }

    #[tokio::test]
    async fn isolates_matching_client_requires_confirmation_and_relaunches_on_drop() {
        let temp = TempDir::new().expect("temp dir");
        let target_root = temp.path().join("ClientA");
        let target_tdata = target_root.join("tdata");
        fs::create_dir_all(&target_tdata).unwrap();
        fs::write(target_tdata.join("key_datas"), b"a").unwrap();

        let other_root = temp.path().join("ClientB");
        let other_tdata = other_root.join("tdata");
        fs::create_dir_all(&other_tdata).unwrap();
        fs::write(other_tdata.join("key_datas"), b"b").unwrap();

        let proc_a = DiscoveryProcessInfo {
            pid: 111,
            name: "RenamedA.exe".into(),
            exe_path: Some(target_root.join("RenamedA.exe")),
            cmd: vec![
                target_root.join("RenamedA.exe").to_string_lossy().into_owned(),
                "-workdir".into(),
                target_root.to_string_lossy().into_owned(),
            ],
            cwd: Some(target_root.clone()),
        };
        let proc_b = DiscoveryProcessInfo {
            pid: 222,
            name: "Telegram.exe".into(),
            exe_path: Some(other_root.join("Telegram.exe")),
            cmd: vec![
                other_root.join("Telegram.exe").to_string_lossy().into_owned(),
                "-workdir".into(),
                other_root.to_string_lossy().into_owned(),
            ],
            cwd: Some(other_root),
        };

        let inspector = Arc::new(MockInspector {
            processes: Mutex::new(vec![proc_a, proc_b]),
        });
        let closer = Arc::new(MockWindowCloser::new(vec![111, 222], true, true));
        let launcher = Arc::new(MockLauncher::default());
        let guard = ProcessGuard::with_deps(
            inspector,
            closer.clone(),
            launcher.clone(),
            fast_test_config(),
        );

        let err = guard
            .acquire(
                AcquireOptions {
                    client_id: "client_a".into(),
                    tdata_path: target_tdata.clone(),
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
            .expect("confirmation required");
        assert!(matches!(
            err,
            AppError::ClientRunningConfirmationRequired { ref pids, .. } if pids == &vec![111]
        ));

        {
            let lease = guard
                .acquire(
                    AcquireOptions {
                        client_id: "client_a".into(),
                        tdata_path: target_tdata.clone(),
                        auto_restart: true,
                        force_close: false,
                        fallback_exe_path: None,
                        fallback_launch_args: Vec::new(),
                        appdata_dir: None,
                    },
                    CancellationToken::new(),
                )
                .await
                .expect("acquire with auto_restart");
            assert!(lease.was_client_closed());
            assert_eq!(*closer.wm_close_pids.lock().unwrap(), vec![111]);
            assert!(closer.is_pid_alive(222), "other client must stay untouched");
            assert!(launcher.launched.lock().unwrap().is_empty());
        } // Drop triggers synchronous relaunch!

        let launched = launcher.launched.lock().unwrap();
        assert_eq!(launched.len(), 1);
        assert_eq!(launched[0].exe_path, target_root.join("RenamedA.exe"));
        assert_eq!(
            launched[0].launch_args,
            vec!["-workdir".to_string(), target_root.to_string_lossy().into_owned()]
        );
    }

    #[tokio::test]
    async fn cancellation_during_tcp_drain_still_relaunches_and_mutex_serializes() {
        let temp = TempDir::new().expect("temp dir");
        let tdata = temp.path().join("ClientC").join("tdata");
        fs::create_dir_all(&tdata).unwrap();
        fs::write(tdata.join("key_datas"), b"c").unwrap();

        let proc_c = DiscoveryProcessInfo {
            pid: 333,
            name: "ClientC.exe".into(),
            exe_path: Some(temp.path().join("ClientC").join("ClientC.exe")),
            cmd: vec!["ClientC.exe".into()],
            cwd: None,
        };
        let inspector = Arc::new(MockInspector {
            processes: Mutex::new(vec![proc_c]),
        });
        let drained_notify = Arc::new(tokio::sync::Notify::new());
        let closer = Arc::new(
            MockWindowCloser::new(vec![333], false, true)
                .with_on_drained_notify(Arc::clone(&drained_notify)),
        );
        let launcher = Arc::new(MockLauncher::default());
        let mut cfg = fast_test_config();
        cfg.tcp_drain_delay = Duration::from_millis(600);
        let guard = Arc::new(ProcessGuard::with_deps(
            inspector,
            closer.clone(),
            launcher.clone(),
            cfg,
        ));

        let cancel = CancellationToken::new();
        let cancel_clone = cancel.clone();
        let drained_waiter = Arc::clone(&drained_notify);
        tokio::spawn(async move {
            drained_waiter.notified().await;
            cancel_clone.cancel();
        });

        let started = Instant::now();
        let res = guard
            .acquire(
                AcquireOptions {
                    client_id: "client_c".into(),
                    tdata_path: tdata.clone(),
                    auto_restart: false,
                    force_close: true,
                    fallback_exe_path: None,
                    fallback_launch_args: Vec::new(),
                    appdata_dir: None,
                },
                cancel,
            )
            .await;
        assert!(matches!(res, Err(AppError::Cancelled)));
        assert!(started.elapsed() < Duration::from_secs(2));
        // Tray fallback (WM_ENDSESSION) ran and RelaunchArm relaunched on cancellation!
        assert_eq!(*closer.end_session_pids.lock().unwrap(), vec![333]);
        assert_eq!(launcher.launched.lock().unwrap().len(), 1);

        // Verify per-client mutex serializes concurrent access to the same tdata.
        let lock = guard.lock_for(&tdata);
        let held = lock.lock_owned().await;
        let second_acquired = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&second_acquired);
        let guard_ref = Arc::clone(&guard);
        let tdata_clone = tdata.clone();
        let handle = tokio::spawn(async move {
            let l2 = guard_ref.lock_for(&tdata_clone);
            let _g2 = l2.lock_owned().await;
            flag.store(true, Ordering::SeqCst);
        });
        tokio::time::sleep(Duration::from_millis(40)).await;
        assert!(!second_acquired.load(Ordering::SeqCst));
        drop(held);
        handle.await.unwrap();
        assert!(second_acquired.load(Ordering::SeqCst));
    }

    #[cfg(windows)]
    #[test]
    fn win32_window_closer_child_entrypoint() {
        let Ok(mode) = std::env::var("TG_ARCHIVE_TEST_WINDOW_CHILD") else {
            return;
        };

        use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, MSG, PostQuitMessage,
            RegisterClassW, TranslateMessage, WM_CLOSE, WM_DESTROY, WM_ENDSESSION,
            WM_QUERYENDSESSION, WNDCLASSW,
        };
        use windows::core::PCWSTR;

        static MODE_CODE: AtomicUsize = AtomicUsize::new(0);
        // 0 = wm_close exits, 1 = ignore wm_close & exit on end_session, 2 = hang both,
        // 3 = 4 HWNDs ignoring wm_close and stalling 800ms/1200ms on end_session
        let code = match mode.as_str() {
            "wm_close" => 0,
            "end_session" => 1,
            "hang_multi_stall" => 3,
            _ => 2,
        };
        MODE_CODE.store(code, Ordering::SeqCst);

        // Safety watchdog so a test child can never outlive 15s.
        std::thread::spawn(|| {
            std::thread::sleep(Duration::from_secs(15));
            std::process::exit(0);
        });

        unsafe extern "system" fn wnd_proc(
            hwnd: HWND,
            msg: u32,
            wparam: WPARAM,
            lparam: LPARAM,
        ) -> LRESULT {
            let mode = MODE_CODE.load(Ordering::SeqCst);
            match msg {
                WM_CLOSE => {
                    if mode == 0 {
                        unsafe { PostQuitMessage(0) };
                        return LRESULT(0);
                    }
                    LRESULT(0)
                }
                WM_QUERYENDSESSION => {
                    if mode == 3 {
                        std::thread::sleep(Duration::from_millis(800));
                    }
                    LRESULT(1)
                }
                WM_ENDSESSION => {
                    if mode == 1 {
                        unsafe { PostQuitMessage(0) };
                    } else if mode == 3 {
                        std::thread::sleep(Duration::from_millis(1_200));
                    }
                    LRESULT(0)
                }
                WM_DESTROY => {
                    unsafe { PostQuitMessage(0) };
                    LRESULT(0)
                }
                _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
            }
        }

        let class_name: Vec<u16> = "TgArchiveTestWindowClass\0".encode_utf16().collect();
        let title: Vec<u16> = "TgArchiveTestWindow\0".encode_utf16().collect();
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wnd_proc),
            lpszClassName: PCWSTR(class_name.as_ptr()),
            ..Default::default()
        };
        let window_count = if code == 3 { 4 } else { 1 };
        unsafe {
            RegisterClassW(&wc);
            for _ in 0..window_count {
                let hwnd = CreateWindowExW(
                    Default::default(),
                    PCWSTR(class_name.as_ptr()),
                    PCWSTR(title.as_ptr()),
                    Default::default(),
                    0,
                    0,
                    100,
                    100,
                    None,
                    None,
                    None,
                    None,
                )
                .expect("create hidden test window");
                let _ = hwnd;
            }
        }

        if let Ok(ready_file) = std::env::var("TG_ARCHIVE_TEST_READY_FILE") {
            let _ = fs::write(ready_file, "ready");
        }

        let mut msg = MSG::default();
        unsafe {
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }

    #[cfg(windows)]
    struct ChildKillGuard(Option<std::process::Child>);

    #[cfg(windows)]
    impl Drop for ChildKillGuard {
        fn drop(&mut self) {
            if let Some(mut child) = self.0.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }

    #[cfg(windows)]
    fn spawn_win32_window_child(mode: &str, ready_path: &Path) -> ChildKillGuard {
        let exe = std::env::current_exe().expect("current_exe");
        let child = Command::new(exe)
            .args([
                "--exact",
                "discovery::process_guard::tests::win32_window_closer_child_entrypoint",
                "--nocapture",
            ])
            .env("TG_ARCHIVE_TEST_WINDOW_CHILD", mode)
            .env("TG_ARCHIVE_TEST_READY_FILE", ready_path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn dummy win32 child");

        let deadline = Instant::now() + Duration::from_secs(10);
        while !ready_path.is_file() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(ready_path.is_file(), "dummy win32 child did not become ready");
        ChildKillGuard(Some(child))
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn win32_window_closer_handles_wm_close_tray_fallback_and_hang() {
        let temp = TempDir::new().expect("temp dir");
        let closer = Win32WindowCloser;

        // 1. WM_CLOSE exits cleanly
        let ready1 = temp.path().join("ready1.txt");
        let mut child1 = spawn_win32_window_child("wm_close", &ready1);
        let pid1 = child1.0.as_ref().unwrap().id();
        assert!(closer.is_pid_alive(pid1));
        let sent = closer.send_wm_close(&[pid1]).expect("send wm_close");
        assert!(sent >= 1);
        let deadline = Instant::now() + Duration::from_secs(3);
        while closer.is_pid_alive(pid1) && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(!closer.is_pid_alive(pid1));
        let _ = child1.0.take().unwrap().wait();

        // 2. Tray mode ignores WM_CLOSE, exits on WM_QUERYENDSESSION/WM_ENDSESSION
        let ready2 = temp.path().join("ready2.txt");
        let mut child2 = spawn_win32_window_child("end_session", &ready2);
        let pid2 = child2.0.as_ref().unwrap().id();
        let _ = closer.send_wm_close(&[pid2]).expect("send wm_close");
        tokio::time::sleep(Duration::from_millis(120)).await;
        assert!(closer.is_pid_alive(pid2), "must ignore WM_CLOSE in tray mode");
        let sent_end = closer.send_end_session(&[pid2]).expect("send end_session");
        assert!(sent_end >= 1);
        let deadline2 = Instant::now() + Duration::from_secs(3);
        while closer.is_pid_alive(pid2) && Instant::now() < deadline2 {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(!closer.is_pid_alive(pid2));
        let _ = child2.0.take().unwrap().wait();

        // 3. Hang mode ignores both; ProcessGuard errors cleanly without hanging
        let ready3 = temp.path().join("ready3.txt");
        let client_dir = temp.path().join("HangClient");
        let tdata = client_dir.join("tdata");
        fs::create_dir_all(&tdata).unwrap();
        fs::write(tdata.join("key_datas"), b"h").unwrap();

        let child3 = spawn_win32_window_child("hang", &ready3);
        let pid3 = child3.0.as_ref().unwrap().id();
        let inspector = Arc::new(MockInspector {
            processes: Mutex::new(vec![DiscoveryProcessInfo {
                pid: pid3,
                name: "HangClient.exe".into(),
                exe_path: Some(client_dir.join("HangClient.exe")),
                cmd: vec![
                    "HangClient.exe".into(),
                    "-workdir".into(),
                    client_dir.to_string_lossy().into_owned(),
                ],
                cwd: Some(client_dir),
            }]),
        });
        let launcher = Arc::new(MockLauncher::default());
        let mut cfg = fast_test_config();
        cfg.wm_close_timeout = Duration::from_millis(120);
        cfg.end_session_timeout = Duration::from_millis(120);
        let guard = ProcessGuard::with_deps(
            inspector,
            Arc::new(Win32WindowCloser),
            launcher.clone(),
            cfg,
        );
        let err = guard
            .acquire(
                AcquireOptions {
                    client_id: "hang_client".into(),
                    tdata_path: tdata,
                    auto_restart: true,
                    force_close: false,
                    fallback_exe_path: None,
                    fallback_launch_args: Vec::new(),
                    appdata_dir: None,
                },
                CancellationToken::new(),
            )
            .await
            .err()
            .expect("hang must return ProcessGuard error");
        assert!(matches!(err, AppError::ProcessGuard(_)));
        assert!(launcher.launched.lock().unwrap().is_empty());
        drop(child3);
    }

    #[cfg(windows)]
    #[test]
    fn sysinfo_inspector_and_std_launcher_work_with_harmless_powershell_process() {
        let temp = TempDir::new().expect("temp dir");
        let client_dir = temp.path().join("PsClient");
        let tdata = client_dir.join("tdata");
        fs::create_dir_all(&tdata).unwrap();
        fs::write(tdata.join("key_datas"), b"p").unwrap();

        let marker_out = temp.path().join("relaunch_args.txt");
        let ps_script = format!(
            "& {{ param([Parameter(ValueFromRemainingArguments=$true)]$r); ($r -join '|') | Set-Content -Path '{}'; Start-Sleep -Seconds 15 }}",
            marker_out.display()
        );
        let ps_args = vec![
            "-NoProfile".to_string(),
            "-WindowStyle".to_string(),
            "Hidden".to_string(),
            "-Command".to_string(),
            ps_script,
            "-workdir".to_string(),
            format!("'{}'", client_dir.display()),
        ];

        // Spawn harmless powershell child with `-workdir <client_dir>` and inspect via real SysinfoProcessInspector.
        let child = Command::new("powershell.exe")
            .args(&ps_args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn powershell test process");
        let child_pid = child.id();
        let _kill_guard = ChildKillGuard(Some(child));

        let inspector = SysinfoProcessInspector;
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut matched = false;
        while Instant::now() < deadline {
            let list = inspector.list_running().expect("list_running");
            if let Some(found) = list.into_iter().find(|p| p.pid == child_pid)
                && let Some(resolved) = resolve_process_candidate(&found, None)
                && canonical_tdata_key(&resolved.tdata_path) == canonical_tdata_key(&tdata)
            {
                matched = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(matched, "SysinfoProcessInspector must match -workdir on test child");

        // Test StdProcessLauncher real spawn + arg preservation
        let marker_relaunch = temp.path().join("std_launcher_marker.txt");
        let relaunch_script = format!(
            "& {{ param([Parameter(ValueFromRemainingArguments=$true)]$r); ($r -join '|') | Set-Content -Path '{}' }}",
            marker_relaunch.display()
        );
        let launcher = StdProcessLauncher;
        launcher
            .launch(&RelaunchSpec {
                exe_path: PathBuf::from("powershell.exe"),
                launch_args: vec![
                    "-NoProfile".into(),
                    "-WindowStyle".into(),
                    "Hidden".into(),
                    "-Command".into(),
                    relaunch_script,
                    "-workdir".into(),
                    format!("'{}'", client_dir.display()),
                ],
                working_dir: Some(client_dir.clone()),
            })
            .expect("StdProcessLauncher spawn");

        let deadline2 = Instant::now() + Duration::from_secs(20);
        let mut content = String::new();
        while Instant::now() < deadline2 {
            if marker_relaunch.is_file()
                && let Ok(text) = fs::read_to_string(&marker_relaunch)
                && !text.trim().is_empty()
            {
                content = text;
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(content.contains("-workdir"), "relaunch marker content: {content:?}");
        assert!(
            content.contains(&client_dir.to_string_lossy().into_owned()),
            "relaunch marker content: {content:?}"
        );
    }

    #[tokio::test]
    async fn release_without_running_process_is_noop_and_explicit_release_relaunches_once() {
        let temp = TempDir::new().expect("temp dir");
        let client_dir = temp.path().join("IdleClient");
        let tdata = client_dir.join("tdata");
        fs::create_dir_all(&tdata).unwrap();
        fs::write(tdata.join("key_datas"), b"i").unwrap();

        let inspector = Arc::new(MockInspector {
            processes: Mutex::new(Vec::new()),
        });
        let closer = Arc::new(MockWindowCloser::new(Vec::new(), true, true));
        let launcher = Arc::new(MockLauncher::default());
        let guard = ProcessGuard::with_deps(
            inspector,
            closer,
            launcher.clone(),
            fast_test_config(),
        );

        let lease = guard
            .acquire(
                AcquireOptions {
                    client_id: "idle_client".into(),
                    tdata_path: tdata.clone(),
                    auto_restart: false,
                    force_close: false,
                    fallback_exe_path: None,
                    fallback_launch_args: Vec::new(),
                    appdata_dir: None,
                },
                CancellationToken::new(),
            )
            .await
            .expect("acquire when not running");
        assert!(!lease.was_client_closed());
        assert!(!lease.release().await.expect("release idle lease"));
        assert!(launcher.launched.lock().unwrap().is_empty());

        // Now test explicit release() when a matching process WAS closed.
        let running_inspector = Arc::new(MockInspector {
            processes: Mutex::new(vec![DiscoveryProcessInfo {
                pid: 777,
                name: "IdleClient.exe".into(),
                exe_path: Some(client_dir.join("IdleClient.exe")),
                cmd: vec!["IdleClient.exe".into()],
                cwd: None,
            }]),
        });
        let closer2 = Arc::new(MockWindowCloser::new(vec![777], true, true));
        let launcher2 = Arc::new(MockLauncher::default());
        let guard2 = ProcessGuard::with_deps(
            running_inspector,
            closer2,
            launcher2.clone(),
            fast_test_config(),
        );
        let lease2 = guard2
            .acquire(
                AcquireOptions {
                    client_id: "active_client".into(),
                    tdata_path: tdata,
                    auto_restart: true,
                    force_close: false,
                    fallback_exe_path: None,
                    fallback_launch_args: Vec::new(),
                    appdata_dir: None,
                },
                CancellationToken::new(),
            )
            .await
            .expect("acquire running");
        assert!(lease2.was_client_closed());
        assert!(lease2.release().await.expect("explicit release"));
        assert_eq!(launcher2.launched.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn pre_cancelled_token_returns_cancelled_immediately_without_inspecting() {
        struct PanicInspector;
        impl ProcessInspector for PanicInspector {
            fn list_running(&self) -> AppResult<Vec<DiscoveryProcessInfo>> {
                panic!("pre-cancelled acquire must not call ProcessInspector::list_running");
            }
        }

        let temp = TempDir::new().expect("temp dir");
        let tdata = temp.path().join("PreCancel").join("tdata");
        fs::create_dir_all(&tdata).unwrap();

        let guard = ProcessGuard::with_deps(
            Arc::new(PanicInspector),
            Arc::new(MockWindowCloser::new(Vec::new(), true, true)),
            Arc::new(MockLauncher::default()),
            fast_test_config(),
        );
        let cancel = CancellationToken::new();
        cancel.cancel();

        let res = guard
            .acquire(
                AcquireOptions {
                    client_id: "pre_cancel".into(),
                    tdata_path: tdata,
                    auto_restart: true,
                    force_close: true,
                    fallback_exe_path: None,
                    fallback_launch_args: Vec::new(),
                    appdata_dir: None,
                },
                cancel,
            )
            .await;
        assert!(matches!(res, Err(AppError::Cancelled)));
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn cancellation_during_multi_hwnd_end_session_stall_meets_sub_3s_sla() {
        let temp = TempDir::new().expect("temp dir");
        let client_dir = temp.path().join("HangMultiClient");
        let tdata = client_dir.join("tdata");
        fs::create_dir_all(&tdata).unwrap();
        fs::write(tdata.join("key_datas"), b"hm").unwrap();

        let ready = temp.path().join("ready_multi_stall.txt");
        let child = spawn_win32_window_child("hang_multi_stall", &ready);
        let pid = child.0.as_ref().unwrap().id();

        let inspector = Arc::new(MockInspector {
            processes: Mutex::new(vec![DiscoveryProcessInfo {
                pid,
                name: "HangMultiClient.exe".into(),
                exe_path: Some(client_dir.join("HangMultiClient.exe")),
                cmd: vec![
                    "HangMultiClient.exe".into(),
                    "-workdir".into(),
                    client_dir.to_string_lossy().into_owned(),
                ],
                cwd: Some(client_dir),
            }]),
        });
        struct NotifyingWin32Closer {
            inner: Win32WindowCloser,
            on_end_session: Arc<tokio::sync::Notify>,
        }

        impl WindowCloser for NotifyingWin32Closer {
            fn send_wm_close(&self, pids: &[u32]) -> AppResult<usize> {
                self.inner.send_wm_close(pids)
            }

            fn send_end_session(&self, pids: &[u32]) -> AppResult<usize> {
                self.on_end_session.notify_one();
                self.inner.send_end_session(pids)
            }

            fn is_pid_alive(&self, pid: u32) -> bool {
                self.inner.is_pid_alive(pid)
            }
        }

        let end_session_notify = Arc::new(tokio::sync::Notify::new());
        let launcher = Arc::new(MockLauncher::default());
        let mut cfg = fast_test_config();
        cfg.wm_close_timeout = Duration::from_millis(80);
        cfg.end_session_timeout = Duration::from_millis(120);
        let guard = ProcessGuard::with_deps(
            inspector,
            Arc::new(NotifyingWin32Closer {
                inner: Win32WindowCloser,
                on_end_session: Arc::clone(&end_session_notify),
            }),
            launcher.clone(),
            cfg,
        );

        let cancel = CancellationToken::new();
        let cancel_clone = cancel.clone();
        let end_session_waiter = Arc::clone(&end_session_notify);
        tokio::spawn(async move {
            end_session_waiter.notified().await;
            cancel_clone.cancel();
        });

        let started = Instant::now();
        let res = guard
            .acquire(
                AcquireOptions {
                    client_id: "hang_multi".into(),
                    tdata_path: tdata,
                    auto_restart: true,
                    force_close: false,
                    fallback_exe_path: None,
                    fallback_launch_args: Vec::new(),
                    appdata_dir: None,
                },
                cancel,
            )
            .await;
        let elapsed = started.elapsed();

        // Terminate the hung helper child immediately so blocking Win32 calls unblock.
        drop(child);

        assert!(
            matches!(res, Err(AppError::Cancelled)),
            "expected Cancelled, got {:?}",
            res.err()
        );
        assert!(
            elapsed < Duration::from_secs(1),
            "cancellation took {elapsed:?}, expected < 1s (and < 3s SLA)"
        );
        assert_eq!(launcher.launched.lock().unwrap().len(), 1);
    }

    #[cfg(windows)]
    #[test]
    fn thread_desktop_guard_restores_original_desktop_before_closing_without_error_busy() {
        use windows::Win32::System::StationsAndDesktops::GetThreadDesktop;
        use windows::Win32::System::Threading::GetCurrentThreadId;

        let names = list_accessible_desktop_names();
        assert!(
            !names.is_empty(),
            "expected at least one accessible desktop in process window station"
        );

        let handle = std::thread::spawn(move || {
            let orig_before = unsafe { GetThreadDesktop(GetCurrentThreadId()) }
                .expect("original thread desktop");

            let target_name = names
                .into_iter()
                .find(|name| {
                    if let Some(guard) = ThreadDesktopGuard::attach(name) {
                        guard
                            .detach_and_close()
                            .expect("initial probe CloseDesktop should succeed");
                        true
                    } else {
                        false
                    }
                })
                .expect("expected at least one attachable desktop");

            for iter in 0..20 {
                let guard = ThreadDesktopGuard::attach(&target_name)
                    .unwrap_or_else(|| panic!("attach failed on iteration {iter}"));
                guard.detach_and_close().unwrap_or_else(|err| {
                    panic!("CloseDesktop failed on iteration {iter} (expected 0 ERROR_BUSY): {err}")
                });
                let orig_after = unsafe { GetThreadDesktop(GetCurrentThreadId()) }
                    .expect("thread desktop after detach");
                assert_eq!(
                    orig_after, orig_before,
                    "thread desktop was not restored on iteration {iter}"
                );
            }

            for iter in 0..20 {
                {
                    let _guard = ThreadDesktopGuard::attach(&target_name)
                        .unwrap_or_else(|| panic!("drop-path attach failed on iteration {iter}"));
                }
                let orig_after = unsafe { GetThreadDesktop(GetCurrentThreadId()) }
                    .expect("thread desktop after drop");
                assert_eq!(
                    orig_after, orig_before,
                    "thread desktop was not restored after Drop on iteration {iter}"
                );
            }
        });

        handle.join().expect("desktop guard test thread panicked");
    }
}
