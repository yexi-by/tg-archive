pub mod lnk;
pub mod process_guard;
pub mod scanner;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Component, Path, PathBuf, Prefix};

use crate::models::ClientWithAccounts;

pub use lnk::{ParsedShortcut, parse_lnk_bytes, parse_lnk_file, split_windows_command_line};
pub use process_guard::{
    AcquireOptions, ClientSessionLease, ProcessGuard, ProcessGuardConfig, ProcessInspector,
    ProcessLauncher, RelaunchSpec, StdProcessLauncher, SysinfoProcessInspector, Win32WindowCloser,
    WindowCloser,
};
pub use scanner::{
    DiscoveryConfig, DiscoveryProcessInfo, ResolvedProcessTarget, parse_workdir_from_args,
    resolve_process_candidate, resolve_roaming_appdata_dir, scan_clients, scan_with_store,
};

/// Normalizes a filesystem path for display and storage:
/// canonicalizes if present on disk (falling back to lexical normalization),
/// strips Windows `\\?\` / `\\?\UNC\` extended-length prefixes, normalizes
/// path separators, and trims redundant trailing separators.
pub fn normalize_display_path(path: &Path) -> PathBuf {
    let resolved = fs::canonicalize(path).unwrap_or_else(|_| lexical_normalize(path));
    let raw = resolved.to_string_lossy();
    let stripped = strip_windows_verbatim_prefix(&raw);

    if cfg!(windows) {
        let mut unified = String::with_capacity(stripped.len());
        let is_unc = stripped.starts_with("\\\\") || stripped.starts_with("//");
        let mut prev_sep = false;

        for (idx, ch) in stripped.chars().enumerate() {
            let is_sep = ch == '/' || ch == '\\';
            if is_sep {
                if (is_unc && idx < 2) || !prev_sep {
                    unified.push('\\');
                }
                prev_sep = true;
            } else {
                unified.push(ch);
                prev_sep = false;
            }
        }

        let trimmed = trim_windows_trailing_sep(&unified);
        PathBuf::from(trimmed)
    } else {
        let trimmed = if stripped.len() > 1 {
            stripped.trim_end_matches('/')
        } else {
            &stripped
        };
        PathBuf::from(trimmed)
    }
}

/// Returns the canonical deduplication key for a `tdata` directory path.
///
/// On Windows, keys are lowercased for case-insensitive filesystem parity.
pub fn canonical_tdata_key(path: &Path) -> String {
    let display = normalize_display_path(path).to_string_lossy().into_owned();
    if cfg!(windows) {
        display.to_lowercase()
    } else {
        display
    }
}

/// Derives a deterministic `client_<16-hex>` identifier from a `tdata` path.
pub fn derive_client_id(tdata_path: &Path) -> String {
    let key = canonical_tdata_key(tdata_path);
    let digest = sha256_bytes(key.as_bytes());
    let mut hex = String::with_capacity(16);
    for byte in &digest[..8] {
        use std::fmt::Write as _;
        let _ = write!(hex, "{byte:02x}");
    }
    format!("client_{hex}")
}

/// Merges freshly discovered clients with stored database records, preserving
/// user-configured settings (`display_name`, `proxy`, `auto_restart_client`),
/// existing `id`s, fallback launch metadata, and cached accounts when locked.
pub fn merge_with_stored_clients(
    discovered: Vec<ClientWithAccounts>,
    stored: Vec<ClientWithAccounts>,
) -> Vec<ClientWithAccounts> {
    let mut by_canonical_key: HashMap<String, usize> = HashMap::with_capacity(stored.len());
    let mut by_id: HashMap<String, usize> = HashMap::with_capacity(stored.len());
    for (idx, client) in stored.iter().enumerate() {
        let key = canonical_tdata_key(Path::new(&client.tdata_path));
        by_canonical_key.entry(key).or_insert(idx);
        by_id.entry(client.id.clone()).or_insert(idx);
    }

    let mut deduped_discovered: BTreeMap<String, ClientWithAccounts> = BTreeMap::new();
    for client in discovered {
        let key = canonical_tdata_key(Path::new(&client.tdata_path));
        deduped_discovered
            .entry(key)
            .and_modify(|existing| merge_discovered_pair(existing, &client))
            .or_insert(client);
    }

    let mut matched_stored = HashSet::new();
    let mut merged = Vec::with_capacity(deduped_discovered.len() + stored.len());

    for (key, mut fresh) in deduped_discovered {
        let matched_idx = by_canonical_key
            .get(&key)
            .copied()
            .or_else(|| by_id.get(&fresh.id).copied());

        if let Some(idx) = matched_idx {
            matched_stored.insert(idx);
            let stored_client = &stored[idx];

            if fresh.id != stored_client.id {
                fresh.id = stored_client.id.clone();
                for acc in &mut fresh.accounts {
                    acc.client_id = stored_client.id.clone();
                    acc.id = format!("{}:{}", stored_client.id, acc.user_id);
                }
            }

            if !stored_client.display_name.trim().is_empty() {
                fresh.display_name = stored_client.display_name.clone();
            }
            fresh.proxy = stored_client.proxy.clone();
            fresh.auto_restart_client = stored_client.auto_restart_client;

            if fresh.exe_path.is_none() {
                fresh.exe_path = stored_client.exe_path.clone();
            }
            if fresh.launch_args.is_empty() {
                fresh.launch_args = stored_client.launch_args.clone();
            }
            if fresh.passcode_locked && !fresh.passcode_unlocked && fresh.accounts.is_empty() {
                fresh.accounts = stored_client.accounts.clone();
            } else {
                for fresh_acc in &mut fresh.accounts {
                    if let Some(stored_acc) = stored_client
                        .accounts
                        .iter()
                        .find(|a| a.id == fresh_acc.id || a.user_id == fresh_acc.user_id)
                    {
                        if fresh_acc.display_name.is_none() {
                            fresh_acc.display_name = stored_acc.display_name.clone();
                        }
                        if fresh_acc.username.is_none() {
                            fresh_acc.username = stored_acc.username.clone();
                        }
                        if fresh_acc.phone_masked.is_none() {
                            fresh_acc.phone_masked = stored_acc.phone_masked.clone();
                        }
                        if fresh_acc.last_synced_at.is_none() {
                            fresh_acc.last_synced_at = stored_acc.last_synced_at;
                        }
                    }
                }
            }
        }

        merged.push(fresh);
    }

    for (idx, mut stored_client) in stored.into_iter().enumerate() {
        if !matched_stored.contains(&idx) {
            stored_client.running_pid = None;
            merged.push(stored_client);
        }
    }

    merged.sort_by(|a, b| {
        a.display_name
            .to_lowercase()
            .cmp(&b.display_name.to_lowercase())
            .then_with(|| a.id.cmp(&b.id))
    });
    merged
}

fn merge_discovered_pair(existing: &mut ClientWithAccounts, incoming: &ClientWithAccounts) {
    if existing.running_pid.is_none() {
        existing.running_pid = incoming.running_pid;
    }
    if existing.exe_path.is_none() {
        existing.exe_path = incoming.exe_path.clone();
    }
    if existing.launch_args.is_empty() && !incoming.launch_args.is_empty() {
        existing.launch_args = incoming.launch_args.clone();
    }
    if existing.accounts.is_empty() && !incoming.accounts.is_empty() {
        existing.accounts = incoming.accounts.clone();
        existing.passcode_locked = incoming.passcode_locked;
        existing.passcode_unlocked = incoming.passcode_unlocked;
    }
}

fn strip_windows_verbatim_prefix(raw: &str) -> String {
    if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = raw.strip_prefix(r"\\?\unc\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = raw.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        raw.to_string()
    }
}

fn trim_windows_trailing_sep(path: &str) -> &str {
    let bytes = path.as_bytes();
    if bytes.len() == 3 && bytes[1] == b':' && bytes[2] == b'\\' {
        return path;
    }
    if path == r"\\" || path == r"\" {
        return path;
    }
    path.trim_end_matches('\\')
}

fn lexical_normalize(path: &Path) -> PathBuf {
    let mut prefix_part: Option<PathBuf> = None;
    let mut has_root = false;
    let mut stack: Vec<std::ffi::OsString> = Vec::new();

    for component in path.components() {
        match component {
            Component::Prefix(prefix) => {
                let normalized_prefix = match prefix.kind() {
                    Prefix::VerbatimDisk(drive) | Prefix::Disk(drive) => {
                        let ch = char::from(drive).to_ascii_uppercase();
                        PathBuf::from(format!("{ch}:"))
                    }
                    Prefix::VerbatimUNC(server, share) | Prefix::UNC(server, share) => {
                        let s = server.to_string_lossy();
                        let sh = share.to_string_lossy();
                        PathBuf::from(format!(r"\\{s}\{sh}"))
                    }
                    _ => PathBuf::from(prefix.as_os_str()),
                };
                prefix_part = Some(normalized_prefix);
            }
            Component::RootDir => {
                has_root = true;
            }
            Component::CurDir => {}
            Component::ParentDir => {
                if let Some(last) = stack.last() {
                    if last != ".." {
                        stack.pop();
                    } else if !has_root {
                        stack.push(std::ffi::OsString::from(".."));
                    }
                } else if !has_root {
                    stack.push(std::ffi::OsString::from(".."));
                }
            }
            Component::Normal(part) => stack.push(part.to_os_string()),
        }
    }

    let mut out = PathBuf::new();
    if let Some(prefix) = prefix_part {
        out.push(prefix);
    }
    if has_root {
        out.push(std::path::MAIN_SEPARATOR_STR);
    }
    for part in stack {
        out.push(part);
    }
    out
}

/// Pure-Rust FIPS 180-4 SHA-256 digest used for deterministic IDs and bundle hashes.
pub(crate) fn sha256_bytes(input: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];

    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];

    let bit_len = (input.len() as u64).wrapping_mul(8);
    let mut padded = input.to_vec();
    padded.push(0x80);
    while padded.len() % 64 != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in padded.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for (i, word) in w[..16].iter_mut().enumerate() {
            let start = i * 4;
            *word = u32::from_be_bytes([
                chunk[start],
                chunk[start + 1],
                chunk[start + 2],
                chunk[start + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = [0u8; 32];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Store;
    use crate::models::{AccountSlot, ProxyConfig, ProxyMode};

    #[test]
    fn sha256_matches_standard_vector() {
        let digest = sha256_bytes(b"abc");
        let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(
            hex,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn path_normalization_and_client_id_are_deterministic() {
        let p1 = Path::new(r"\\?\C:\Sample\Clients\ProfileA\tdata\");
        let p2 = Path::new(r"c:/Sample/Clients/ProfileA/tdata");
        let p3 = Path::new(r"C:\Sample\Clients\.\ProfileA\tdata");

        assert_eq!(normalize_display_path(p1), PathBuf::from(r"C:\Sample\Clients\ProfileA\tdata"));
        assert_eq!(canonical_tdata_key(p1), canonical_tdata_key(p2));
        assert_eq!(canonical_tdata_key(p1), canonical_tdata_key(p3));
        assert_eq!(derive_client_id(p1), derive_client_id(p2));
        assert!(derive_client_id(p1).starts_with("client_"));
        assert_eq!(derive_client_id(p1).len(), "client_".len() + 16);
    }

    #[test]
    fn merge_with_stored_clients_preserves_settings_and_avoids_unique_conflict() {
        let store = Store::open_in_memory().expect("open store");
        let tdata_dir = r"C:\Sample\PortableA\tdata";
        let stored_client = ClientWithAccounts {
            id: "legacy_client_id".to_string(),
            display_name: "My Custom Name".to_string(),
            tdata_path: tdata_dir.to_string(),
            exe_path: Some(r"C:\Sample\PortableA\Telegram.exe".to_string()),
            launch_args: vec!["-workdir".into(), r"C:\Sample\PortableA".into()],
            proxy: ProxyConfig {
                mode: ProxyMode::Custom,
                custom_url: Some("socks5://127.0.0.1:1080".into()),
            },
            auto_restart_client: true,
            running_pid: None,
            passcode_locked: false,
            passcode_unlocked: false,
            accounts: vec![AccountSlot {
                id: "legacy_client_id:100001".to_string(),
                client_id: "legacy_client_id".to_string(),
                slot_index: 0,
                user_id: 100_001,
                dc_id: 2,
                display_name: Some("Alice".into()),
                username: Some("alice".into()),
                phone_masked: None,
                last_synced_at: Some(1_700_000_000),
            }],
        };
        store
            .upsert_clients(std::slice::from_ref(&stored_client))
            .expect("seed client");
        store
            .upsert_accounts(&stored_client.id, &stored_client.accounts)
            .expect("seed accounts");

        let fresh_discovered = vec![ClientWithAccounts {
            id: derive_client_id(Path::new(r"\\?\c:\Sample\PortableA\tdata\")),
            display_name: "PortableA".to_string(),
            tdata_path: r"c:\Sample\PortableA\tdata\".to_string(),
            exe_path: None,
            launch_args: Vec::new(),
            proxy: ProxyConfig::default(),
            auto_restart_client: false,
            running_pid: Some(4242),
            passcode_locked: true,
            passcode_unlocked: false,
            accounts: Vec::new(),
        }];

        let stored = store.list_clients().expect("list stored");
        let merged = merge_with_stored_clients(fresh_discovered, stored);
        assert_eq!(merged.len(), 1);
        let c = &merged[0];
        assert_eq!(c.id, "legacy_client_id");
        assert_eq!(c.display_name, "My Custom Name");
        assert_eq!(c.proxy.mode, ProxyMode::Custom);
        assert!(c.auto_restart_client);
        assert_eq!(c.running_pid, Some(4242));
        assert_eq!(c.exe_path.as_deref(), Some(r"C:\Sample\PortableA\Telegram.exe"));
        assert_eq!(c.accounts.len(), 1);

        // Must upsert cleanly without UNIQUE(tdata_path) constraint error.
        store.upsert_clients(&merged).expect("upsert merged clients");
    }

    #[test]
    fn merge_and_store_preserve_cached_account_profile_fields_on_unlocked_rescan() {
        let store = Store::open_in_memory().expect("open store");
        let tdata_dir = r"C:\Sample\UnlockedProfile\tdata";
        let client_id = derive_client_id(Path::new(tdata_dir));
        let stored_client = ClientWithAccounts {
            id: client_id.clone(),
            display_name: "UnlockedProfile".to_string(),
            tdata_path: tdata_dir.to_string(),
            exe_path: None,
            launch_args: Vec::new(),
            proxy: ProxyConfig::default(),
            auto_restart_client: false,
            running_pid: None,
            passcode_locked: false,
            passcode_unlocked: true,
            accounts: vec![AccountSlot {
                id: format!("{client_id}:100001"),
                client_id: client_id.clone(),
                slot_index: 0,
                user_id: 100_001,
                dc_id: 2,
                display_name: Some("Alice".into()),
                username: Some("alice_dev".into()),
                phone_masked: Some("+1000***0001".into()),
                last_synced_at: Some(1_700_000_000),
            }],
        };
        store
            .upsert_clients(std::slice::from_ref(&stored_client))
            .expect("seed client");
        store
            .upsert_accounts(&client_id, &stored_client.accounts)
            .expect("seed accounts");

        // Fresh unlocked scan from tdata_bridge yields None for profile fields.
        let fresh_unlocked = vec![ClientWithAccounts {
            id: client_id.clone(),
            display_name: "UnlockedProfile".to_string(),
            tdata_path: tdata_dir.to_string(),
            exe_path: None,
            launch_args: Vec::new(),
            proxy: ProxyConfig::default(),
            auto_restart_client: false,
            running_pid: None,
            passcode_locked: false,
            passcode_unlocked: true,
            accounts: vec![AccountSlot {
                id: format!("{client_id}:100001"),
                client_id: client_id.clone(),
                slot_index: 0,
                user_id: 100_001,
                dc_id: 2,
                display_name: None,
                username: None,
                phone_masked: None,
                last_synced_at: None,
            }],
        }];

        let stored = store.list_clients().expect("list stored");
        let merged = merge_with_stored_clients(fresh_unlocked, stored);
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].accounts.len(), 1);
        assert_eq!(merged[0].accounts[0].display_name.as_deref(), Some("Alice"));
        assert_eq!(merged[0].accounts[0].username.as_deref(), Some("alice_dev"));
        assert_eq!(
            merged[0].accounts[0].phone_masked.as_deref(),
            Some("+1000***0001")
        );
        assert_eq!(merged[0].accounts[0].last_synced_at, Some(1_700_000_000));

        // Even if raw None-profile accounts are upserted directly, Store preserves cached metadata.
        let raw_none_accounts = vec![AccountSlot {
            id: format!("{client_id}:100001"),
            client_id: client_id.clone(),
            slot_index: 0,
            user_id: 100_001,
            dc_id: 2,
            display_name: None,
            username: None,
            phone_masked: None,
            last_synced_at: None,
        }];
        store
            .upsert_accounts(&client_id, &raw_none_accounts)
            .expect("upsert raw accounts");
        let after = store.list_clients().expect("list after upsert");
        assert_eq!(after[0].accounts[0].display_name.as_deref(), Some("Alice"));
        assert_eq!(after[0].accounts[0].username.as_deref(), Some("alice_dev"));
        assert_eq!(
            after[0].accounts[0].phone_masked.as_deref(),
            Some("+1000***0001")
        );
        assert_eq!(after[0].accounts[0].last_synced_at, Some(1_700_000_000));
    }
}
