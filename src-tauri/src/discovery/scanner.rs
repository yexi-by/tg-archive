use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};

use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

use crate::db::Store;
use crate::error::{AppError, AppResult};
use crate::models::{ClientWithAccounts, ProxyConfig, ScanRoot};
use crate::telegram::tdata_bridge::{PasscodeVault, TdataInspection, inspect_tdata};

use super::lnk::{parse_lnk_file, split_windows_command_line};
use super::{canonical_tdata_key, derive_client_id, merge_with_stored_clients, normalize_display_path};

const MAX_SCAN_DEPTH: usize = 3;
const MAX_SHORTCUT_DEPTH: usize = 2;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveryProcessInfo {
    pub pid: u32,
    pub name: String,
    pub exe_path: Option<PathBuf>,
    pub cmd: Vec<String>,
    pub cwd: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedProcessTarget {
    pub tdata_path: PathBuf,
    pub exe_path: Option<PathBuf>,
    pub launch_args: Vec<String>,
    pub working_dir: Option<PathBuf>,
}

#[derive(Debug, Clone)]
pub struct DiscoveryConfig {
    pub include_running_processes: bool,
    pub override_processes: Option<Vec<DiscoveryProcessInfo>>,
    pub appdata_dir: Option<PathBuf>,
    pub shortcut_dirs: Vec<PathBuf>,
    pub scan_roots: Vec<PathBuf>,
}

impl DiscoveryConfig {
    /// Builds a production discovery configuration from environment variables and
    /// stored user scan roots. Explicitly resolves `%APPDATA%` instead of using
    /// `hermes_tdata::TDesktop::from_default()`.
    pub fn from_system(store_roots: &[ScanRoot]) -> Self {
        let appdata_dir = resolve_roaming_appdata_dir();
        let mut shortcut_dirs = Vec::new();

        if let Some(user_profile) = std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()) {
            let desktop = PathBuf::from(&user_profile).join("Desktop");
            if desktop.is_dir() {
                shortcut_dirs.push(desktop);
            }
        }
        if let Some(appdata) = &appdata_dir {
            let start_menu = appdata.join(r"Microsoft\Windows\Start Menu\Programs");
            if start_menu.is_dir() {
                shortcut_dirs.push(start_menu);
            }
            let pinned = appdata.join(r"Microsoft\Internet Explorer\Quick Launch\User Pinned\TaskBar");
            if pinned.is_dir() {
                shortcut_dirs.push(pinned);
            }
        }
        if let Some(program_data) = std::env::var_os("ProgramData").filter(|v| !v.is_empty()) {
            let common_start = PathBuf::from(program_data).join(r"Microsoft\Windows\Start Menu\Programs");
            if common_start.is_dir() {
                shortcut_dirs.push(common_start);
            }
        }

        let scan_roots = store_roots.iter().map(|r| PathBuf::from(&r.path)).collect();

        Self {
            include_running_processes: true,
            override_processes: None,
            appdata_dir,
            shortcut_dirs,
            scan_roots,
        }
    }
}

pub fn resolve_roaming_appdata_dir() -> Option<PathBuf> {
    if let Some(appdata) = std::env::var_os("APPDATA").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(appdata));
    }
    std::env::var_os("USERPROFILE")
        .filter(|v| !v.is_empty())
        .map(|profile| PathBuf::from(profile).join("AppData").join("Roaming"))
}

/// Inspects running OS processes via `sysinfo 0.40`.
pub fn collect_running_processes() -> AppResult<Vec<DiscoveryProcessInfo>> {
    let mut sys = System::new()
        .map_err(|e| AppError::Internal(format!("failed to initialize sysinfo: {e}")))?;
    sys.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing()
            .with_exe(UpdateKind::Always)
            .with_cmd(UpdateKind::Always)
            .with_cwd(UpdateKind::OnlyIfNotSet),
    );

    let mut out = Vec::with_capacity(sys.processes().len());
    for process in sys.processes().values() {
        out.push(DiscoveryProcessInfo {
            pid: process.pid().as_u32(),
            name: process.name().to_string_lossy().into_owned(),
            exe_path: process.exe().map(Path::to_path_buf),
            cmd: process
                .cmd()
                .iter()
                .map(|s| s.to_string_lossy().into_owned())
                .collect(),
            cwd: process.cwd().map(Path::to_path_buf),
        });
    }
    Ok(out)
}

/// Extracts `-workdir` / `--workdir` (including `=` form, quoted or unquoted) from CLI args.
/// Follows Telegram Desktop's CLI behavior: iterates all arguments and keeps the last valid value,
/// ignoring dangling flags whose following token starts with `-` (unless explicitly quoted).
pub fn parse_workdir_from_args(args: &[String]) -> Option<String> {
    let mut last_workdir: Option<String> = None;
    let mut i = 0usize;
    while i < args.len() {
        let arg = &args[i];
        let lower = arg.to_ascii_lowercase();
        if lower == "-workdir" || lower == "--workdir" {
            if let Some(next_val) = args.get(i + 1) {
                let trimmed = next_val.trim();
                let cleaned = strip_matching_quotes(trimmed);
                let is_quoted = cleaned.len() < trimmed.len();
                if !cleaned.is_empty() && (is_quoted || !cleaned.starts_with('-')) {
                    last_workdir = Some(cleaned.to_string());
                    i += 2;
                    continue;
                }
            }
            i += 1;
            continue;
        } else if let Some(val) = strip_prefix_ignore_ascii_case(arg, "-workdir=")
            .or_else(|| strip_prefix_ignore_ascii_case(arg, "--workdir="))
        {
            let cleaned = strip_matching_quotes(val.trim());
            if !cleaned.is_empty() {
                last_workdir = Some(cleaned.to_string());
            }
        }
        i += 1;
    }
    last_workdir
}

/// Resolves a running process to its target `tdata` directory if it represents
/// a Telegram Desktop client (including renamed executables and `-workdir`).
pub fn resolve_process_candidate(
    proc: &DiscoveryProcessInfo,
    appdata_dir: Option<&Path>,
) -> Option<ResolvedProcessTarget> {
    let args = if proc.cmd.len() > 1 {
        proc.cmd[1..].to_vec()
    } else {
        Vec::new()
    };

    if let Some(raw_workdir) = parse_workdir_from_args(&args) {
        let base_dir = proc
            .cwd
            .as_deref()
            .or_else(|| proc.exe_path.as_deref().and_then(Path::parent));
        let workdir = resolve_against_base(Path::new(&raw_workdir), base_dir);
        let nested_tdata = workdir.join("tdata");
        let resolved_tdata = if has_tdata_marker(&nested_tdata) {
            Some(nested_tdata)
        } else if has_tdata_marker(&workdir) {
            Some(workdir)
        } else if looks_like_telegram_exe(proc) || nested_tdata.is_dir() {
            Some(nested_tdata)
        } else {
            None
        };

        if let Some(tdata_path) = resolved_tdata {
            return Some(ResolvedProcessTarget {
                tdata_path: normalize_display_path(&tdata_path),
                exe_path: proc.exe_path.clone(),
                launch_args: args,
                working_dir: proc.cwd.clone(),
            });
        }
    }

    if let Some(exe_dir) = proc.exe_path.as_deref().and_then(Path::parent) {
        let sibling_tdata = exe_dir.join("tdata");
        if has_tdata_marker(&sibling_tdata) {
            return Some(ResolvedProcessTarget {
                tdata_path: normalize_display_path(&sibling_tdata),
                exe_path: proc.exe_path.clone(),
                launch_args: args,
                working_dir: proc.cwd.clone(),
            });
        }
    }

    if looks_like_telegram_exe(proc)
        && let Some(appdata) = appdata_dir
    {
        let default_tdata = appdata.join("Telegram Desktop").join("tdata");
        if has_tdata_marker(&default_tdata) {
            return Some(ResolvedProcessTarget {
                tdata_path: normalize_display_path(&default_tdata),
                exe_path: proc.exe_path.clone(),
                launch_args: args,
                working_dir: proc.cwd.clone(),
            });
        }
    }

    None
}

#[derive(Debug, Clone)]
struct CandidateRecord {
    tdata_path: PathBuf,
    exe_path: Option<PathBuf>,
    launch_args: Vec<String>,
    running_pid: Option<u32>,
    is_default_appdata: bool,
}

/// Scans all configured sources, inspects `tdata` metadata with `vault`, and
/// merges with `stored_clients` to preserve user settings.
pub fn scan_clients(
    config: &DiscoveryConfig,
    vault: &PasscodeVault,
    stored_clients: &[ClientWithAccounts],
) -> AppResult<Vec<ClientWithAccounts>> {
    let mut candidates: BTreeMap<String, CandidateRecord> = BTreeMap::new();

    // 1. Running processes
    let processes = if let Some(overridden) = &config.override_processes {
        overridden.clone()
    } else if config.include_running_processes {
        collect_running_processes()?
    } else {
        Vec::new()
    };

    let default_appdata_tdata = config
        .appdata_dir
        .as_deref()
        .map(|a| normalize_display_path(&a.join("Telegram Desktop").join("tdata")));

    for proc in processes {
        if let Some(target) = resolve_process_candidate(&proc, config.appdata_dir.as_deref()) {
            let key = canonical_tdata_key(&target.tdata_path);
            let is_default = default_appdata_tdata
                .as_deref()
                .is_some_and(|d| canonical_tdata_key(d) == key);
            insert_or_update_candidate(
                &mut candidates,
                key,
                CandidateRecord {
                    tdata_path: target.tdata_path,
                    exe_path: target.exe_path,
                    launch_args: target.launch_args,
                    running_pid: Some(proc.pid),
                    is_default_appdata: is_default,
                },
            );
        }
    }

    // 2. Explicit %APPDATA%\Telegram Desktop\tdata (never TDesktop::from_default())
    if let Some(default_tdata) = &default_appdata_tdata
        && has_tdata_marker(default_tdata)
    {
        let sibling_exe = default_tdata
            .parent()
            .map(|p| p.join("Telegram.exe"))
            .filter(|p| p.is_file());
        let key = canonical_tdata_key(default_tdata);
        insert_or_update_candidate(
            &mut candidates,
            key,
            CandidateRecord {
                tdata_path: default_tdata.clone(),
                exe_path: sibling_exe,
                launch_args: Vec::new(),
                running_pid: None,
                is_default_appdata: true,
            },
        );
    }

    // 3. Windows .lnk shortcuts
    let mut visited_shortcut_dirs: HashMap<PathBuf, usize> = HashMap::new();
    for dir in &config.shortcut_dirs {
        scan_shortcut_dir(
            dir,
            0,
            &mut visited_shortcut_dirs,
            config.appdata_dir.as_deref(),
            default_appdata_tdata.as_deref(),
            &mut candidates,
        );
    }

    // 4. User-added scan_roots (depth <= 3, symlink/junction loop safe, per-root min-depth tracking)
    let mut visited_scan_dirs: HashMap<PathBuf, usize> = HashMap::new();
    for root in &config.scan_roots {
        scan_root_dir(root, 0, &mut visited_scan_dirs, &mut candidates);
    }

    let mut stored_id_by_key: HashMap<String, String> = HashMap::with_capacity(stored_clients.len());
    for stored in stored_clients {
        stored_id_by_key.insert(
            canonical_tdata_key(Path::new(&stored.tdata_path)),
            stored.id.clone(),
        );
    }

    let mut discovered = Vec::with_capacity(candidates.len());
    for (key, candidate) in candidates {
        let client_id = stored_id_by_key
            .get(&key)
            .cloned()
            .unwrap_or_else(|| derive_client_id(&candidate.tdata_path));
        let passcode = vault.get_passcode(&client_id);

        let (passcode_locked, passcode_unlocked, accounts) =
            match inspect_tdata(&client_id, &candidate.tdata_path, passcode.as_deref().map(String::as_str)) {
                Ok(TdataInspection::Unlocked {
                    uses_passcode,
                    accounts,
                }) => (uses_passcode, true, accounts),
                Ok(TdataInspection::PasscodeRequired) => (true, false, Vec::new()),
                Err(AppError::InvalidPasscode { .. }) => (true, false, Vec::new()),
                Err(err) => {
                    tracing::warn!(
                        "failed to inspect tdata for client {client_id}: {err}"
                    );
                    (false, false, Vec::new())
                }
            };

        let display_name = infer_display_name(&candidate.tdata_path, candidate.is_default_appdata);
        discovered.push(ClientWithAccounts {
            id: client_id,
            display_name,
            tdata_path: candidate.tdata_path.to_string_lossy().into_owned(),
            exe_path: candidate
                .exe_path
                .map(|p| normalize_display_path(&p).to_string_lossy().into_owned()),
            launch_args: candidate.launch_args,
            proxy: ProxyConfig::default(),
            auto_restart_client: false,
            running_pid: candidate.running_pid,
            passcode_locked,
            passcode_unlocked,
            accounts,
        });
    }

    Ok(merge_with_stored_clients(discovered, stored_clients.to_vec()))
}

/// Runs discovery against the system environment and persists discovered clients
/// and unlocked account metadata into `Store`.
pub fn scan_with_store(store: &Store, vault: &PasscodeVault) -> AppResult<Vec<ClientWithAccounts>> {
    let roots = store.list_scan_roots()?;
    let stored = store.list_clients()?;
    let config = DiscoveryConfig::from_system(&roots);
    let clients = scan_clients(&config, vault, &stored)?;
    store.upsert_clients(&clients)?;
    for client in &clients {
        if (!client.passcode_locked || client.passcode_unlocked) && !client.accounts.is_empty() {
            store.upsert_accounts(&client.id, &client.accounts)?;
        }
    }
    Ok(clients)
}

fn insert_or_update_candidate(
    map: &mut BTreeMap<String, CandidateRecord>,
    key: String,
    incoming: CandidateRecord,
) {
    map.entry(key)
        .and_modify(|existing| {
            if existing.running_pid.is_none() {
                existing.running_pid = incoming.running_pid;
            }
            if existing.exe_path.is_none() {
                existing.exe_path = incoming.exe_path.clone();
            }
            if existing.launch_args.is_empty() && !incoming.launch_args.is_empty() {
                existing.launch_args = incoming.launch_args.clone();
            }
            existing.is_default_appdata |= incoming.is_default_appdata;
        })
        .or_insert(incoming);
}

fn scan_shortcut_dir(
    dir: &Path,
    depth: usize,
    visited: &mut HashMap<PathBuf, usize>,
    appdata_dir: Option<&Path>,
    default_appdata_tdata: Option<&Path>,
    candidates: &mut BTreeMap<String, CandidateRecord>,
) {
    if !enter_safe_dir(dir, depth, visited) {
        return;
    }

    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };

    for entry in entries.flatten() {
        let path = entry.path();
        if is_symlink_or_reparse(&path) {
            continue;
        }
        if path.is_dir() {
            if depth < MAX_SHORTCUT_DEPTH {
                scan_shortcut_dir(
                    &path,
                    depth + 1,
                    visited,
                    appdata_dir,
                    default_appdata_tdata,
                    candidates,
                );
            }
            continue;
        }
        let is_lnk = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("lnk"));
        if !is_lnk {
            continue;
        }

        let Ok(parsed) = parse_lnk_file(&path) else {
            continue;
        };

        let args = parsed
            .command_line_arguments
            .as_deref()
            .map(split_windows_command_line)
            .unwrap_or_default();

        let exe_path = parsed.target_path.filter(|p| {
            p.extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("exe"))
        });

        let base_dir = parsed
            .working_dir
            .as_deref()
            .or_else(|| exe_path.as_deref().and_then(Path::parent))
            .or_else(|| path.parent());

        let mut resolved_tdata: Option<PathBuf> = None;
        if let Some(raw_workdir) = parse_workdir_from_args(&args) {
            let wd = resolve_against_base(Path::new(&raw_workdir), base_dir);
            let nested = wd.join("tdata");
            if has_tdata_marker(&nested) {
                resolved_tdata = Some(nested);
            } else if has_tdata_marker(&wd) {
                resolved_tdata = Some(wd);
            }
        }

        if resolved_tdata.is_none()
            && let Some(exe_dir) = exe_path.as_deref().and_then(Path::parent)
        {
            let sibling = exe_dir.join("tdata");
            if has_tdata_marker(&sibling) {
                resolved_tdata = Some(sibling);
            }
        }

        if resolved_tdata.is_none()
            && exe_path.as_deref().is_some_and(path_looks_like_telegram)
            && let Some(appdata) = appdata_dir
        {
            let def = appdata.join("Telegram Desktop").join("tdata");
            if has_tdata_marker(&def) {
                resolved_tdata = Some(def);
            }
        }

        if let Some(tdata) = resolved_tdata {
            let normalized = normalize_display_path(&tdata);
            let key = canonical_tdata_key(&normalized);
            let is_default = default_appdata_tdata
                .is_some_and(|d| canonical_tdata_key(d) == key);
            insert_or_update_candidate(
                candidates,
                key,
                CandidateRecord {
                    tdata_path: normalized,
                    exe_path,
                    launch_args: args,
                    running_pid: None,
                    is_default_appdata: is_default,
                },
            );
        }
    }
}

fn scan_root_dir(
    dir: &Path,
    depth: usize,
    visited: &mut HashMap<PathBuf, usize>,
    candidates: &mut BTreeMap<String, CandidateRecord>,
) {
    if !enter_safe_dir(dir, depth, visited) {
        return;
    }

    if has_tdata_marker(dir) {
        let normalized = normalize_display_path(dir);
        let key = canonical_tdata_key(&normalized);
        let exe_path = normalized.parent().and_then(infer_sibling_exe);
        insert_or_update_candidate(
            candidates,
            key,
            CandidateRecord {
                tdata_path: normalized,
                exe_path,
                launch_args: Vec::new(),
                running_pid: None,
                is_default_appdata: false,
            },
        );
        return;
    }

    if depth >= MAX_SCAN_DEPTH {
        return;
    }

    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };

    for entry in entries.flatten() {
        let child = entry.path();
        if is_symlink_or_reparse(&child) {
            continue;
        }
        if child.is_dir() {
            scan_root_dir(&child, depth + 1, visited, candidates);
        }
    }
}

fn enter_safe_dir(dir: &Path, depth: usize, visited: &mut HashMap<PathBuf, usize>) -> bool {
    if !dir.is_dir() || is_symlink_or_reparse(dir) {
        return false;
    }
    let Ok(canonical) = fs::canonicalize(dir) else {
        return false;
    };
    match visited.get_mut(&canonical) {
        Some(prev_min_depth) if depth >= *prev_min_depth => false,
        Some(prev_min_depth) => {
            *prev_min_depth = depth;
            true
        }
        None => {
            visited.insert(canonical, depth);
            true
        }
    }
}

fn is_symlink_or_reparse(path: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        if (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            return true;
        }
    }
    false
}

fn infer_sibling_exe(parent: &Path) -> Option<PathBuf> {
    let standard = parent.join("Telegram.exe");
    if standard.is_file() {
        return Some(standard);
    }

    let Ok(entries) = fs::read_dir(parent) else {
        return None;
    };

    let mut exes = Vec::new();
    for entry in entries.flatten() {
        let p = entry.path();
        if !p.is_file() {
            continue;
        }
        let is_exe = p
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("exe"));
        if !is_exe {
            continue;
        }
        let stem = p
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if stem == "updater" || stem.starts_with("unins") {
            continue;
        }
        exes.push(p);
    }

    if exes.len() == 1 {
        exes.into_iter().next()
    } else {
        None
    }
}

pub(crate) fn has_tdata_marker(dir: &Path) -> bool {
    dir.join("key_datas").is_file() || dir.join("key_data").is_file()
}

fn looks_like_telegram_exe(proc: &DiscoveryProcessInfo) -> bool {
    if proc
        .exe_path
        .as_deref()
        .is_some_and(path_looks_like_telegram)
    {
        return true;
    }
    proc.name.to_ascii_lowercase().contains("telegram")
}

fn path_looks_like_telegram(path: &Path) -> bool {
    path.file_stem()
        .and_then(|s| s.to_str())
        .is_some_and(|s| s.to_ascii_lowercase().contains("telegram"))
}

fn resolve_against_base(target: &Path, base: Option<&Path>) -> PathBuf {
    if target.is_absolute() {
        target.to_path_buf()
    } else if let Some(b) = base {
        b.join(target)
    } else {
        target.to_path_buf()
    }
}

fn infer_display_name(tdata_path: &Path, is_default_appdata: bool) -> String {
    if is_default_appdata {
        return "Telegram Desktop".to_string();
    }
    if let Some(parent_name) = tdata_path
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
        .filter(|s| !s.trim().is_empty())
    {
        return parent_name.to_string();
    }
    "Telegram Client".to_string()
}

fn strip_matching_quotes(s: &str) -> &str {
    if s.len() >= 2
        && ((s.starts_with('"') && s.ends_with('"')) || (s.starts_with('\'') && s.ends_with('\'')))
    {
        &s[1..s.len() - 1]
    } else {
        s
    }
}

fn strip_prefix_ignore_ascii_case<'a>(input: &'a str, prefix: &str) -> Option<&'a str> {
    if input.len() < prefix.len() {
        return None;
    }
    let head = input.get(..prefix.len())?;
    if head.eq_ignore_ascii_case(prefix) {
        Some(&input[prefix.len()..])
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn touch_key_datas(tdata_dir: &Path) {
        fs::create_dir_all(tdata_dir).expect("create tdata dir");
        fs::write(tdata_dir.join("key_datas"), b"placeholder").expect("write marker");
    }

    fn write_synthetic_unicode_lnk(
        lnk_path: &Path,
        target_exe: &Path,
        working_dir: &Path,
        args: &str,
    ) {
        let mut flags: u32 = 0x0000_0080 | 0x0000_0002 | 0x0000_0010 | 0x0000_0020; // IS_UNICODE | HAS_LINK_INFO | HAS_WORKING_DIR | HAS_ARGUMENTS
        if args.is_empty() {
            flags &= !0x0000_0020;
        }
        let clsid: [u8; 16] = [
            0x01, 0x14, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0xC0, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x46,
        ];

        let target_str = target_exe.to_string_lossy().into_owned();
        let mut ansi_bytes = target_str.as_bytes().to_vec();
        ansi_bytes.push(0);
        let mut utf16_bytes = Vec::new();
        for u in target_str.encode_utf16() {
            utf16_bytes.extend_from_slice(&u.to_le_bytes());
        }
        utf16_bytes.extend_from_slice(&0u16.to_le_bytes());

        let header_size: u32 = 36;
        let vol_table = [16u32.to_le_bytes(), 3u32.to_le_bytes(), 0u32.to_le_bytes(), 16u32.to_le_bytes()]
            .concat();
        let local_base_off = header_size + vol_table.len() as u32;
        let suffix_off = local_base_off + ansi_bytes.len() as u32;
        let local_base_uni_off = suffix_off + 1;
        let suffix_uni_off = local_base_uni_off + utf16_bytes.len() as u32;
        let total_info_size = suffix_uni_off + 2;

        let mut out = vec![0u8; 76];
        out[0..4].copy_from_slice(&0x4Cu32.to_le_bytes());
        out[4..20].copy_from_slice(&clsid);
        out[20..24].copy_from_slice(&flags.to_le_bytes());

        out.extend_from_slice(&total_info_size.to_le_bytes());
        out.extend_from_slice(&header_size.to_le_bytes());
        out.extend_from_slice(&1u32.to_le_bytes());
        out.extend_from_slice(&header_size.to_le_bytes());
        out.extend_from_slice(&local_base_off.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&suffix_off.to_le_bytes());
        out.extend_from_slice(&local_base_uni_off.to_le_bytes());
        out.extend_from_slice(&suffix_uni_off.to_le_bytes());
        out.extend_from_slice(&vol_table);
        out.extend_from_slice(&ansi_bytes);
        out.push(0); // empty suffix ansi
        out.extend_from_slice(&utf16_bytes);
        out.extend_from_slice(&0u16.to_le_bytes()); // empty suffix utf16

        let wd_str = working_dir.to_string_lossy().into_owned();
        let wd_units: Vec<u16> = wd_str.encode_utf16().collect();
        out.extend_from_slice(&(wd_units.len() as u16).to_le_bytes());
        for u in wd_units {
            out.extend_from_slice(&u.to_le_bytes());
        }

        if !args.is_empty() {
            let arg_units: Vec<u16> = args.encode_utf16().collect();
            out.extend_from_slice(&(arg_units.len() as u16).to_le_bytes());
            for u in arg_units {
                out.extend_from_slice(&u.to_le_bytes());
            }
        }
        out.extend_from_slice(&0u32.to_le_bytes());
        fs::write(lnk_path, out).expect("write test lnk");
    }

    #[test]
    fn parses_workdir_variants_and_resolves_renamed_and_workdir_processes() {
        assert_eq!(
            parse_workdir_from_args(&["-workdir".into(), r#""D:\Clients\A""#.into()]).as_deref(),
            Some(r"D:\Clients\A")
        );
        assert_eq!(
            parse_workdir_from_args(&[r#"--workdir="D:\Clients\B""#.into()]).as_deref(),
            Some(r"D:\Clients\B")
        );

        let root = TempDir::new().expect("temp root");
        let portable_dir = root.path().join("RenamedPortable");
        let portable_tdata = portable_dir.join("tdata");
        touch_key_datas(&portable_tdata);
        let portable_exe = portable_dir.join("CustomMessenger.exe");
        fs::write(&portable_exe, b"").expect("dummy exe");

        let workdir_profile = root.path().join("Profile B");
        let workdir_tdata = workdir_profile.join("tdata");
        touch_key_datas(&workdir_tdata);

        let appdata = root.path().join("Roaming");
        let default_tdata = appdata.join("Telegram Desktop").join("tdata");
        touch_key_datas(&default_tdata);

        let proc_portable = DiscoveryProcessInfo {
            pid: 101,
            name: "CustomMessenger.exe".into(),
            exe_path: Some(portable_exe.clone()),
            cmd: vec![portable_exe.to_string_lossy().into_owned()],
            cwd: None,
        };
        let resolved_portable =
            resolve_process_candidate(&proc_portable, Some(&appdata)).expect("match portable");
        assert_eq!(
            canonical_tdata_key(&resolved_portable.tdata_path),
            canonical_tdata_key(&portable_tdata)
        );

        let proc_workdir = DiscoveryProcessInfo {
            pid: 202,
            name: "CustomMessenger.exe".into(),
            exe_path: Some(portable_exe),
            cmd: vec![
                "CustomMessenger.exe".into(),
                "-workdir".into(),
                workdir_profile.to_string_lossy().into_owned(),
            ],
            cwd: None,
        };
        let resolved_workdir =
            resolve_process_candidate(&proc_workdir, Some(&appdata)).expect("match workdir");
        assert_eq!(
            canonical_tdata_key(&resolved_workdir.tdata_path),
            canonical_tdata_key(&workdir_tdata)
        );

        let proc_default = DiscoveryProcessInfo {
            pid: 303,
            name: "Telegram.exe".into(),
            exe_path: Some(PathBuf::from(r"D:\Program\Telegram.exe")),
            cmd: vec!["Telegram.exe".into()],
            cwd: None,
        };
        let resolved_default =
            resolve_process_candidate(&proc_default, Some(&appdata)).expect("match appdata");
        assert_eq!(
            canonical_tdata_key(&resolved_default.tdata_path),
            canonical_tdata_key(&default_tdata)
        );
    }

    #[test]
    fn scans_appdata_lnk_and_depth_limited_roots_with_dedup() {
        let root = TempDir::new().expect("temp root");
        let appdata = root.path().join("AppDataRoaming");
        let default_tdata = appdata.join("Telegram Desktop").join("tdata");
        touch_key_datas(&default_tdata);

        let scan_root = root.path().join("ScanRoot");
        // Depth 3: ScanRoot / Group / ClientA / tdata -> MUST be found
        let depth3_client = scan_root.join("Group").join("ClientA");
        let depth3_tdata = depth3_client.join("tdata");
        touch_key_datas(&depth3_tdata);
        let depth3_exe = depth3_client.join("CustomClient.exe");
        fs::write(&depth3_exe, b"").expect("write exe");

        // Depth 4: ScanRoot / A / B / C / tdata -> MUST be skipped
        let depth4_tdata = scan_root.join("A").join("B").join("C").join("tdata");
        touch_key_datas(&depth4_tdata);

        // Shortcut pointing to depth3_client via -workdir AND overlapping with scan_root
        let shortcut_dir = root.path().join("Shortcuts");
        fs::create_dir_all(&shortcut_dir).expect("shortcut dir");
        write_synthetic_unicode_lnk(
            &shortcut_dir.join("ClientA.lnk"),
            &depth3_exe,
            &depth3_client,
            &format!(r#"-workdir "{}""#, depth3_client.display()),
        );

        // Process also running on depth3_tdata -> tests 3-source deduplication
        let proc = DiscoveryProcessInfo {
            pid: 9001,
            name: "CustomClient.exe".into(),
            exe_path: Some(depth3_exe.clone()),
            cmd: vec![
                depth3_exe.to_string_lossy().into_owned(),
                format!("-workdir={}", depth3_client.display()),
            ],
            cwd: Some(depth3_client),
        };

        let config = DiscoveryConfig {
            include_running_processes: false,
            override_processes: Some(vec![proc]),
            appdata_dir: Some(appdata),
            shortcut_dirs: vec![shortcut_dir],
            scan_roots: vec![scan_root],
        };

        let vault = PasscodeVault::new();
        let clients = scan_clients(&config, &vault, &[]).expect("scan clients");

        // Only default_tdata and depth3_tdata should be present (depth4 skipped, depth3 deduped).
        assert_eq!(clients.len(), 2);
        let depth3_key = canonical_tdata_key(&depth3_tdata);
        let found_depth3 = clients
            .iter()
            .find(|c| canonical_tdata_key(Path::new(&c.tdata_path)) == depth3_key)
            .expect("depth3 client found");
        assert_eq!(found_depth3.running_pid, Some(9001));
        assert!(
            !clients
                .iter()
                .any(|c| canonical_tdata_key(Path::new(&c.tdata_path)) == canonical_tdata_key(&depth4_tdata))
        );
    }

    #[cfg(windows)]
    #[test]
    fn skips_ntfs_junction_loops_in_scan_roots() {
        let root = TempDir::new().expect("temp root");
        let sub = root.path().join("Sub");
        let tdata = sub.join("tdata");
        touch_key_datas(&tdata);

        let junction = sub.join("LoopBack");
        // Create NTFS directory junction `sub\LoopBack -> root`; ignore failure on restricted FS.
        let status = std::process::Command::new("cmd")
            .args([
                "/C",
                "mklink",
                "/J",
                &junction.to_string_lossy(),
                &root.path().to_string_lossy(),
            ])
            .output();

        let config = DiscoveryConfig {
            include_running_processes: false,
            override_processes: Some(Vec::new()),
            appdata_dir: None,
            shortcut_dirs: Vec::new(),
            scan_roots: vec![root.path().to_path_buf()],
        };
        let vault = PasscodeVault::new();
        let clients = scan_clients(&config, &vault, &[]).expect("scan with junction loop");
        assert_eq!(clients.len(), 1);

        if status.is_ok() && junction.exists() {
            let _ = fs::remove_dir(&junction);
        }
    }

    #[test]
    fn scan_clients_integrates_with_tdata_bridge_passcode_vault_and_store() {
        use crate::telegram::tdata_bridge::tests::SyntheticTdataBuilder;

        let unlocked_dir = SyntheticTdataBuilder::new()
            .add_account(0, 2, 111_001, [0x11u8; 256])
            .build();
        let locked_dir = SyntheticTdataBuilder::new()
            .passcode("vault-pass-99")
            .add_account(0, 4, 222_002, [0x22u8; 256])
            .build();

        let store = Store::open_in_memory().expect("open store");
        let vault = PasscodeVault::new();

        let config = DiscoveryConfig {
            include_running_processes: false,
            override_processes: Some(Vec::new()),
            appdata_dir: None,
            shortcut_dirs: Vec::new(),
            scan_roots: vec![
                unlocked_dir.path().to_path_buf(),
                locked_dir.path().to_path_buf(),
            ],
        };

        let first_scan = scan_clients(&config, &vault, &[]).expect("first scan");
        assert_eq!(first_scan.len(), 2);
        store.upsert_clients(&first_scan).expect("upsert clients");

        let unlocked_key = canonical_tdata_key(unlocked_dir.path());
        let locked_key = canonical_tdata_key(locked_dir.path());

        let unlocked_client = first_scan
            .iter()
            .find(|c| canonical_tdata_key(Path::new(&c.tdata_path)) == unlocked_key)
            .expect("unlocked client");
        assert!(!unlocked_client.passcode_locked);
        assert!(unlocked_client.passcode_unlocked);
        assert_eq!(unlocked_client.accounts.len(), 1);
        store
            .upsert_accounts(&unlocked_client.id, &unlocked_client.accounts)
            .expect("upsert unlocked accounts");

        let locked_client = first_scan
            .iter()
            .find(|c| canonical_tdata_key(Path::new(&c.tdata_path)) == locked_key)
            .expect("locked client");
        assert!(locked_client.passcode_locked);
        assert!(!locked_client.passcode_unlocked);
        assert!(locked_client.accounts.is_empty());

        // Unlock via PasscodeVault and re-scan against stored records.
        vault.set_passcode(&locked_client.id, "vault-pass-99");
        let stored = store.list_clients().expect("list stored");
        let second_scan = scan_clients(&config, &vault, &stored).expect("second scan");
        let unlocked_now = second_scan
            .iter()
            .find(|c| c.id == locked_client.id)
            .expect("locked client now unlocked");
        assert!(unlocked_now.passcode_locked);
        assert!(unlocked_now.passcode_unlocked);
        assert_eq!(unlocked_now.accounts.len(), 1);
        assert_eq!(unlocked_now.accounts[0].user_id, 222_002);
    }

    #[test]
    fn parse_workdir_from_args_uses_last_flag_wins_and_ignores_dangling_flags() {
        assert_eq!(
            parse_workdir_from_args(&[
                "-workdir".into(),
                r"D:\Clients\First".into(),
                "-workdir".into(),
                r"D:\Clients\Second".into(),
            ])
            .as_deref(),
            Some(r"D:\Clients\Second")
        );
        assert_eq!(
            parse_workdir_from_args(&[
                "--workdir=D:\\Clients\\First".into(),
                "-tray".into(),
                r#"--workdir="D:\Clients\Final""#.into(),
            ])
            .as_deref(),
            Some(r"D:\Clients\Final")
        );
        assert_eq!(
            parse_workdir_from_args(&["-workdir".into(), "-tray".into()]),
            None
        );
        assert_eq!(parse_workdir_from_args(&["-workdir".into()]), None);
    }

    #[test]
    fn overlapping_scan_roots_discovers_depth3_target_under_child_root() {
        let temp = TempDir::new().expect("temp dir");
        let root = temp.path().join("Root");
        let sub_a = root.join("A");
        // Depth 4 from `root` (exceeds MAX_SCAN_DEPTH=3), but depth 3 from `root/A`!
        let target_tdata = sub_a.join("B2").join("C").join("tdata");
        touch_key_datas(&target_tdata);

        let config = DiscoveryConfig {
            include_running_processes: false,
            override_processes: Some(Vec::new()),
            appdata_dir: None,
            shortcut_dirs: Vec::new(),
            scan_roots: vec![root, sub_a],
        };

        let vault = PasscodeVault::new();
        let clients = scan_clients(&config, &vault, &[]).expect("scan overlapping roots");
        let target_key = canonical_tdata_key(&target_tdata);
        assert!(
            clients
                .iter()
                .any(|c| canonical_tdata_key(Path::new(&c.tdata_path)) == target_key),
            "depth-3 tdata under overlapping child root must be discovered"
        );
    }
}
