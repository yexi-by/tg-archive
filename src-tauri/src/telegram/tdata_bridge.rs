use std::collections::HashMap;
use std::fmt;
use std::fs;
use std::path::Path;
use std::sync::{Arc, RwLock};

use grammers_session::SessionData;
use grammers_session::storages::MemorySession;
use grammers_session::types::{PeerId, PeerInfo};
use hermes_tdata::{Account, Error as HermesError, TDesktop};
use zeroize::Zeroizing;

use crate::error::{AppError, AppResult};
use crate::models::AccountSlot;

/// Official Telegram Desktop `api_id` used for `tdata` session bridging.
pub const TELEGRAM_DESKTOP_API_ID: i32 = 2040;

const TDATA_MAGIC: [u8; 4] = *b"TDF$";

/// Thread-safe, in-memory store for user-supplied Local Passcodes.
///
/// Passcodes are wrapped in [`Zeroizing<String>`] so memory is scrubbed when an
/// entry is removed, overwritten, or dropped. Passcodes are never persisted to
/// disk or included in debug logs.
#[derive(Default)]
pub struct PasscodeVault {
    entries: RwLock<HashMap<String, Zeroizing<String>>>,
}

impl PasscodeVault {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_passcode(&self, client_id: &str, passcode: &str) {
        let mut guard = self
            .entries
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.insert(
            client_id.to_string(),
            Zeroizing::new(passcode.to_string()),
        );
    }

    pub fn get_passcode(&self, client_id: &str) -> Option<Zeroizing<String>> {
        let guard = self
            .entries
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.get(client_id).cloned()
    }

    pub fn remove_passcode(&self, client_id: &str) {
        let mut guard = self
            .entries
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.remove(client_id);
    }

    pub fn contains(&self, client_id: &str) -> bool {
        let guard = self
            .entries
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.contains_key(client_id)
    }

    pub fn clear(&self) {
        let mut guard = self
            .entries
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.clear();
    }
}

impl fmt::Debug for PasscodeVault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let count = self
            .entries
            .read()
            .map(|guard| guard.len())
            .unwrap_or(0);
        f.debug_struct("PasscodeVault")
            .field("unlocked_clients", &count)
            .finish()
    }
}

/// Result of inspecting a `tdata` directory for account metadata and lock state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TdataInspection {
    Unlocked {
        uses_passcode: bool,
        accounts: Vec<AccountSlot>,
    },
    PasscodeRequired,
}

/// Decrypted account slot paired with an in-memory `grammers-session` 0.12 session.
pub struct TdataAccountSession {
    pub slot: AccountSlot,
    pub session: Arc<MemorySession>,
}

impl fmt::Debug for TdataAccountSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TdataAccountSession")
            .field("slot", &self.slot)
            .field("session", &"<MemorySession>")
            .finish()
    }
}

/// Inspects a `tdata` directory without touching `%APPDATA%` or `%LOCALAPPDATA%` defaults.
pub fn inspect_tdata(
    client_id: &str,
    tdata_path: &Path,
    passcode: Option<&str>,
) -> AppResult<TdataInspection> {
    match TDesktop::with_options(tdata_path, passcode, None) {
        Ok(tdesktop) => {
            let mut accounts = Vec::with_capacity(tdesktop.accounts_count());
            for account in tdesktop.accounts() {
                let bridged = bridge_account_to_session(client_id, account)?;
                accounts.push(bridged.slot);
            }
            Ok(TdataInspection::Unlocked {
                uses_passcode: tdesktop.has_passcode(),
                accounts,
            })
        }
        Err(err) => {
            let mapped = map_hermes_error(err, client_id, tdata_path, passcode);
            if passcode.is_none() && matches!(mapped, AppError::PasscodeRequired { .. }) {
                Ok(TdataInspection::PasscodeRequired)
            } else {
                Err(mapped)
            }
        }
    }
}

/// Opens a `tdata` directory and bridges all valid account slots to `MemorySession`.
pub fn load_tdata_sessions(
    client_id: &str,
    tdata_path: &Path,
    passcode: Option<&str>,
) -> AppResult<Vec<TdataAccountSession>> {
    let tdesktop = TDesktop::with_options(tdata_path, passcode, None)
        .map_err(|err| map_hermes_error(err, client_id, tdata_path, passcode))?;

    let mut sessions = Vec::with_capacity(tdesktop.accounts_count());
    for account in tdesktop.accounts() {
        sessions.push(bridge_account_to_session(client_id, account)?);
    }
    Ok(sessions)
}

/// Opens a `tdata` directory and returns the `MemorySession` for a specific `target_user_id`.
pub fn load_account_session(
    client_id: &str,
    tdata_path: &Path,
    passcode: Option<&str>,
    target_user_id: i64,
) -> AppResult<TdataAccountSession> {
    let sessions = load_tdata_sessions(client_id, tdata_path, passcode)?;
    sessions
        .into_iter()
        .find(|s| s.slot.user_id == target_user_id)
        .ok_or_else(|| {
            AppError::NotFound(format!(
                "account user_id={target_user_id} not found in client {client_id}"
            ))
        })
}

/// Manually bridges a `hermes_tdata::Account` into `grammers_session::SessionData` (0.12).
///
/// Validates `dc_id` (`1..=5`), `user_id` (`> 0`), and non-zero `auth_key` bytes.
pub fn bridge_account_to_session(
    client_id: &str,
    account: &Account,
) -> AppResult<TdataAccountSession> {
    let slot_index = account.index();
    let dc_id = account.dc_id();
    let user_id = account.user_id();

    if !(1..=5).contains(&dc_id) {
        return Err(AppError::Telegram(format!(
            "invalid datacenter id {dc_id} for slot {slot_index}"
        )));
    }
    if user_id <= 0 {
        return Err(AppError::Telegram(format!(
            "invalid user id for slot {slot_index}"
        )));
    }

    let auth_key = Zeroizing::new(*account.auth_key_bytes());
    let is_all_zero = auth_key.iter().fold(0u8, |acc, &b| acc | b) == 0;
    if is_all_zero {
        return Err(AppError::Telegram(format!(
            "empty auth key for slot {slot_index}"
        )));
    }

    let mut session_data = SessionData {
        home_dc: dc_id,
        ..SessionData::default()
    };

    let dc_opt = session_data.dc_options.get_mut(&dc_id).ok_or_else(|| {
        AppError::Telegram(format!("missing dc option for datacenter {dc_id}"))
    })?;
    dc_opt.auth_key = Some(*auth_key);

    if PeerId::user(user_id).is_some() {
        let peer = PeerInfo::User {
            id: user_id,
            auth: None,
            bot: None,
            is_self: Some(true),
        };
        session_data.peer_infos.insert(peer.id(), peer);
    }

    let session = Arc::new(MemorySession::from(session_data));
    let slot = AccountSlot {
        id: format!("{client_id}:{user_id}"),
        client_id: client_id.to_string(),
        slot_index,
        user_id,
        dc_id,
        display_name: None,
        username: None,
        phone_masked: None,
        last_synced_at: None,
    };

    Ok(TdataAccountSession { slot, session })
}

fn map_hermes_error(
    err: HermesError,
    client_id: &str,
    tdata_path: &Path,
    supplied_passcode: Option<&str>,
) -> AppError {
    match err {
        HermesError::KeyFileNotFound => {
            AppError::KeyFileNotFound(tdata_path.display().to_string())
        }
        HermesError::FileNotFound { ref file, .. } if file.starts_with("key_") => {
            AppError::KeyFileNotFound(tdata_path.display().to_string())
        }
        HermesError::FolderNotFound { .. } | HermesError::FileNotFound { .. } => {
            AppError::NotFound(format!("tdata path not found: {}", tdata_path.display()))
        }
        HermesError::PasscodeRequired => AppError::PasscodeRequired {
            client_id: client_id.to_string(),
        },
        HermesError::InvalidPasscode => AppError::InvalidPasscode {
            client_id: client_id.to_string(),
        },
        HermesError::ChecksumMismatch => {
            if let Err(corrupt_msg) = verify_key_file_tdf_checksum(tdata_path) {
                return AppError::Telegram(corrupt_msg);
            }
            if supplied_passcode.is_some() {
                AppError::InvalidPasscode {
                    client_id: client_id.to_string(),
                }
            } else {
                AppError::PasscodeRequired {
                    client_id: client_id.to_string(),
                }
            }
        }
        HermesError::DecryptionFailed => {
            if supplied_passcode.is_some() {
                AppError::InvalidPasscode {
                    client_id: client_id.to_string(),
                }
            } else {
                AppError::PasscodeRequired {
                    client_id: client_id.to_string(),
                }
            }
        }
        HermesError::NoAccounts => AppError::NoAccounts(client_id.to_string()),
        HermesError::InvalidFormat { ref message } if message == "invalid account count: 0" => {
            AppError::NoAccounts(client_id.to_string())
        }
        HermesError::Io(io_err) => AppError::Io(io_err),
        other => AppError::Telegram(other.to_string()),
    }
}

/// Checks the `TDF$` container header and trailing MD5 digest of `key_data` / `key_datas`.
///
/// This distinguishes corrupted container files from passcode-locked `tdata`, since
/// `hermes-tdata` returns `Error::ChecksumMismatch` for both cases.
fn verify_key_file_tdf_checksum(tdata_path: &Path) -> Result<(), String> {
    let primary = tdata_path.join("key_data");
    let backup = tdata_path.join("key_datas");
    let bytes = if primary.is_file() {
        fs::read(&primary).map_err(|e| format!("failed to read key file: {e}"))?
    } else if backup.is_file() {
        fs::read(&backup).map_err(|e| format!("failed to read key file: {e}"))?
    } else {
        return Ok(());
    };

    if bytes.len() < 24 || bytes[..4] != TDATA_MAGIC {
        return Err("corrupted tdata key file header".to_string());
    }

    let version_bytes: [u8; 4] = bytes[4..8]
        .try_into()
        .map_err(|_| "corrupted tdata key file version".to_string())?;
    let payload_end = bytes.len() - 16;
    let payload = &bytes[8..payload_end];
    let file_md5 = &bytes[payload_end..];
    let data_size = u32::try_from(payload.len())
        .map_err(|_| "tdata key file payload too large".to_string())?;

    let mut md5_input = Vec::with_capacity(payload.len() + 12);
    md5_input.extend_from_slice(payload);
    md5_input.extend_from_slice(&data_size.to_le_bytes());
    md5_input.extend_from_slice(&version_bytes);
    md5_input.extend_from_slice(&TDATA_MAGIC);

    let computed = md5_digest(&md5_input);
    if computed.as_slice() != file_md5 {
        return Err("corrupted tdata key file checksum".to_string());
    }
    Ok(())
}

/// Pure-Rust RFC 1321 MD5 digest used solely for verifying `TDF$` file-container trailers.
fn md5_digest(input: &[u8]) -> [u8; 16] {
    const SHIFTS: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5,
        9, 14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10,
        15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    const K: [u32; 64] = [
        0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613,
        0xfd469501, 0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193,
        0xa679438e, 0x49b40821, 0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d,
        0x02441453, 0xd8a1e681, 0xe7d3fbc8, 0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed,
        0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a, 0xfffa3942, 0x8771f681, 0x6d9d6122,
        0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70, 0x289b7ec6, 0xeaa127fa,
        0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665, 0xf4292244,
        0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
        0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb,
        0xeb86d391,
    ];

    let bit_len = (input.len() as u64).wrapping_mul(8);
    let mut padded = input.to_vec();
    padded.push(0x80);
    while padded.len() % 64 != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_le_bytes());

    let mut a0: u32 = 0x67452301;
    let mut b0: u32 = 0xefcdab89;
    let mut c0: u32 = 0x98badcfe;
    let mut d0: u32 = 0x10325476;

    for chunk in padded.as_chunks::<64>().0 {
        let mut m = [0u32; 16];
        for (idx, word) in m.iter_mut().enumerate() {
            let start = idx * 4;
            *word = u32::from_le_bytes([
                chunk[start],
                chunk[start + 1],
                chunk[start + 2],
                chunk[start + 3],
            ]);
        }

        let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);
        for (i, (&s, &k)) in SHIFTS.iter().zip(K.iter()).enumerate() {
            let (f, g) = match i {
                0..=15 => ((b & c) | ((!b) & d), i),
                16..=31 => ((d & b) | ((!d) & c), (5 * i + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | (!d)), (7 * i) % 16),
            };
            let temp = d;
            d = c;
            c = b;
            let sum = a.wrapping_add(f).wrapping_add(k).wrapping_add(m[g]);
            b = b.wrapping_add(sum.rotate_left(s));
            a = temp;
        }

        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }

    let mut out = [0u8; 16];
    out[0..4].copy_from_slice(&a0.to_le_bytes());
    out[4..8].copy_from_slice(&b0.to_le_bytes());
    out[8..12].copy_from_slice(&c0.to_le_bytes());
    out[12..16].copy_from_slice(&d0.to_le_bytes());
    out
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::path::PathBuf;

    use grammers_crypto::aes::ige_encrypt;
    use grammers_session::Session;
    use md5::{Digest as Md5Digest, Md5};
    use pbkdf2::pbkdf2_hmac;
    use sha1::Sha1;
    use sha2::Sha512;
    use tempfile::TempDir;

    pub(crate) struct SyntheticAccountSpec {
        pub(crate) slot_index: i32,
        pub(crate) dc_id: i32,
        pub(crate) user_id: i64,
        pub(crate) auth_key: [u8; 256],
    }

    pub(crate) struct SyntheticTdataBuilder {
        dir: TempDir,
        passcode: String,
        accounts: Vec<SyntheticAccountSpec>,
    }

    impl SyntheticTdataBuilder {
        pub(crate) fn new() -> Self {
            Self {
                dir: TempDir::new().expect("create temp tdata dir"),
                passcode: String::new(),
                accounts: Vec::new(),
            }
        }

        pub(crate) fn passcode(mut self, passcode: &str) -> Self {
            self.passcode = passcode.to_string();
            self
        }

        pub(crate) fn add_account(
            mut self,
            slot_index: i32,
            dc_id: i32,
            user_id: i64,
            auth_key: [u8; 256],
        ) -> Self {
            self.accounts.push(SyntheticAccountSpec {
                slot_index,
                dc_id,
                user_id,
                auth_key,
            });
            self
        }

        pub(crate) fn build(self) -> TempDir {
            let salt: [u8; 32] = std::array::from_fn(|i| (i as u8).wrapping_mul(7).wrapping_add(3));
            let local_key: [u8; 256] =
                std::array::from_fn(|i| (i as u8).wrapping_mul(13).wrapping_add(5));

            let passcode_key = derive_local_key(&salt, self.passcode.as_bytes());
            let key_encrypted = encrypt_local(&local_key, &passcode_key);

            let mut info_plain = Vec::new();
            info_plain.extend_from_slice(&(self.accounts.len() as i32).to_be_bytes());
            for acc in &self.accounts {
                info_plain.extend_from_slice(&acc.slot_index.to_be_bytes());
            }
            let info_encrypted = encrypt_local(&info_plain, &local_key);

            let mut key_payload = Vec::new();
            write_qbytearray(&mut key_payload, &salt);
            write_qbytearray(&mut key_payload, &key_encrypted);
            write_qbytearray(&mut key_payload, &info_encrypted);

            let key_tdf = wrap_tdf(6_004_001, &key_payload);
            fs::write(self.dir.path().join("key_datas"), key_tdf).expect("write key_datas");

            for acc in &self.accounts {
                let mut auth_serialized = Vec::new();
                auth_serialized.extend_from_slice(&(-1i32).to_be_bytes());
                auth_serialized.extend_from_slice(&(-1i32).to_be_bytes());
                auth_serialized.extend_from_slice(&acc.user_id.to_be_bytes());
                auth_serialized.extend_from_slice(&acc.dc_id.to_be_bytes());
                auth_serialized.extend_from_slice(&1i32.to_be_bytes()); // keys_count
                auth_serialized.extend_from_slice(&acc.dc_id.to_be_bytes());
                auth_serialized.extend_from_slice(&acc.auth_key);

                let mut mtp_plain = Vec::new();
                mtp_plain.extend_from_slice(&0x4Bi32.to_be_bytes());
                write_qbytearray(&mut mtp_plain, &auth_serialized);

                let encrypted_mtp = encrypt_local(&mtp_plain, &local_key);
                let mut mtp_payload = Vec::new();
                write_qbytearray(&mut mtp_payload, &encrypted_mtp);
                let mtp_tdf = wrap_tdf(6_004_001, &mtp_payload);

                let data_name = if acc.slot_index > 0 {
                    format!("data#{}", acc.slot_index + 1)
                } else {
                    "data".to_string()
                };
                let file_part = mtp_file_part(&data_name);
                fs::write(self.dir.path().join(format!("{file_part}s")), mtp_tdf)
                    .expect("write mtp slot file");
            }

            self.dir
        }
    }

    fn write_qbytearray(out: &mut Vec<u8>, bytes: &[u8]) {
        out.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
        out.extend_from_slice(bytes);
    }

    fn wrap_tdf(version: u32, payload: &[u8]) -> Vec<u8> {
        let data_size = payload.len() as u32;
        let mut hasher = Md5::new();
        hasher.update(payload);
        hasher.update(data_size.to_le_bytes());
        hasher.update(version.to_le_bytes());
        hasher.update(TDATA_MAGIC);
        let digest: [u8; 16] = hasher.finalize().into();

        let mut out = Vec::with_capacity(8 + payload.len() + 16);
        out.extend_from_slice(&TDATA_MAGIC);
        out.extend_from_slice(&version.to_le_bytes());
        out.extend_from_slice(payload);
        out.extend_from_slice(&digest);
        out
    }

    fn derive_local_key(salt: &[u8], passcode: &[u8]) -> [u8; 256] {
        let mut hasher = Sha512::new();
        hasher.update(salt);
        hasher.update(passcode);
        hasher.update(salt);
        let hash_key = hasher.finalize();

        let iterations = if passcode.is_empty() { 1 } else { 100_000 };
        let mut out = [0u8; 256];
        pbkdf2_hmac::<Sha512>(&hash_key, salt, iterations, &mut out);
        out
    }

    fn encrypt_local(plaintext: &[u8], key: &[u8; 256]) -> Vec<u8> {
        let original_len = (4 + plaintext.len()) as u32;
        let mut buf = Vec::with_capacity(4 + plaintext.len() + 16);
        buf.extend_from_slice(&original_len.to_le_bytes());
        buf.extend_from_slice(plaintext);
        while buf.len() % 16 != 0 {
            buf.push(0xAA);
        }

        let mut sha1 = Sha1::new();
        sha1.update(&buf);
        let digest: [u8; 20] = sha1.finalize().into();
        let mut msg_key = [0u8; 16];
        msg_key.copy_from_slice(&digest[..16]);

        let (aes_key, aes_iv) = prepare_aes_oldmtp(key, &msg_key);
        ige_encrypt(&mut buf, &aes_key, &aes_iv);

        let mut out = Vec::with_capacity(16 + buf.len());
        out.extend_from_slice(&msg_key);
        out.extend_from_slice(&buf);
        out
    }

    fn prepare_aes_oldmtp(auth_key: &[u8; 256], msg_key: &[u8; 16]) -> ([u8; 32], [u8; 32]) {
        let sha1_a = sha1_slices(&[msg_key, &auth_key[8..40]]);
        let sha1_b = sha1_slices(&[&auth_key[40..56], msg_key, &auth_key[56..72]]);
        let sha1_c = sha1_slices(&[&auth_key[72..104], msg_key]);
        let sha1_d = sha1_slices(&[msg_key, &auth_key[104..136]]);

        let mut aes_key = [0u8; 32];
        aes_key[0..8].copy_from_slice(&sha1_a[0..8]);
        aes_key[8..20].copy_from_slice(&sha1_b[8..20]);
        aes_key[20..32].copy_from_slice(&sha1_c[4..16]);

        let mut aes_iv = [0u8; 32];
        aes_iv[0..12].copy_from_slice(&sha1_a[8..20]);
        aes_iv[12..20].copy_from_slice(&sha1_b[0..8]);
        aes_iv[20..24].copy_from_slice(&sha1_c[16..20]);
        aes_iv[24..32].copy_from_slice(&sha1_d[0..8]);

        (aes_key, aes_iv)
    }

    fn sha1_slices(parts: &[&[u8]]) -> [u8; 20] {
        let mut hasher = Sha1::new();
        for part in parts {
            hasher.update(part);
        }
        hasher.finalize().into()
    }

    fn mtp_file_part(data_name: &str) -> String {
        let mut hasher = Md5::new();
        hasher.update(data_name.as_bytes());
        let digest: [u8; 16] = hasher.finalize().into();
        let mut val = u64::from_le_bytes(digest[..8].try_into().expect("8 bytes"));
        let mut out = String::with_capacity(16);
        for _ in 0..16 {
            let nibble = (val & 0x0F) as u32;
            out.push(
                char::from_digit(nibble, 16)
                    .unwrap_or('0')
                    .to_ascii_uppercase(),
            );
            val >>= 4;
        }
        out
    }

    #[test]
    fn md5_helper_matches_rfc1321_vectors() {
        assert_eq!(
            md5_digest(b""),
            [
                0xd4, 0x1d, 0x8c, 0xd9, 0x8f, 0x00, 0xb2, 0x04, 0xe9, 0x80, 0x09, 0x98, 0xec, 0xf8,
                0x42, 0x7e
            ]
        );
        assert_eq!(
            md5_digest(b"abc"),
            [
                0x90, 0x01, 0x50, 0x98, 0x3c, 0xd2, 0x4f, 0xb0, 0xd6, 0x96, 0x3f, 0x7d, 0x28, 0xe1,
                0x7f, 0x72
            ]
        );
    }

    #[test]
    fn unlocked_single_and_multi_account_bridge_works() {
        let key0 = [0x42u8; 256];
        let key1 = [0x7Bu8; 256];
        let dir = SyntheticTdataBuilder::new()
            .add_account(0, 2, 100_001, key0)
            .add_account(1, 5, 200_002, key1)
            .build();

        assert_eq!(TELEGRAM_DESKTOP_API_ID, 2040);

        let inspected = inspect_tdata("client_a", dir.path(), None).expect("inspect unlocked tdata");
        match inspected {
            TdataInspection::Unlocked {
                uses_passcode,
                accounts,
            } => {
                assert!(!uses_passcode);
                assert_eq!(accounts.len(), 2);
                assert_eq!(accounts[0].id, "client_a:100001");
                assert_eq!(accounts[0].slot_index, 0);
                assert_eq!(accounts[0].dc_id, 2);
                assert_eq!(accounts[0].user_id, 100_001);
                assert_eq!(accounts[1].id, "client_a:200002");
                assert_eq!(accounts[1].slot_index, 1);
                assert_eq!(accounts[1].dc_id, 5);
                assert_eq!(accounts[1].user_id, 200_002);
            }
            TdataInspection::PasscodeRequired => panic!("expected unlocked tdata"),
        }

        let sessions =
            load_tdata_sessions("client_a", dir.path(), None).expect("load multi-account sessions");
        assert_eq!(sessions.len(), 2);
        assert_eq!(sessions[0].session.home_dc_id().expect("home dc"), 2);
        assert_eq!(
            sessions[0]
                .session
                .dc_option(2)
                .expect("dc option 2")
                .and_then(|d| d.auth_key),
            Some(key0)
        );
        assert_eq!(sessions[1].session.home_dc_id().expect("home dc"), 5);
        assert_eq!(
            sessions[1]
                .session
                .dc_option(5)
                .expect("dc option 5")
                .and_then(|d| d.auth_key),
            Some(key1)
        );

        let single =
            load_account_session("client_a", dir.path(), None, 200_002).expect("load slot 1");
        assert_eq!(single.slot.id, "client_a:200002");
        assert_eq!(
            single
                .session
                .dc_option(5)
                .expect("dc option 5")
                .and_then(|d| d.auth_key),
            Some(key1)
        );
    }

    #[test]
    fn passcode_locked_wrong_valid_and_vault_relock() {
        let key = [0xA5u8; 256];
        let dir = SyntheticTdataBuilder::new()
            .passcode("sample-passcode-123")
            .add_account(0, 4, 300_003, key)
            .build();

        let vault = PasscodeVault::new();
        assert!(!vault.contains("client_locked"));

        let inspected =
            inspect_tdata("client_locked", dir.path(), None).expect("inspect locked tdata");
        assert_eq!(inspected, TdataInspection::PasscodeRequired);

        let err_no_pass = load_tdata_sessions("client_locked", dir.path(), None).unwrap_err();
        assert!(matches!(err_no_pass, AppError::PasscodeRequired { .. }));

        let err_wrong =
            inspect_tdata("client_locked", dir.path(), Some("wrong-pass")).unwrap_err();
        assert!(matches!(err_wrong, AppError::InvalidPasscode { .. }));

        let unlocked = inspect_tdata("client_locked", dir.path(), Some("sample-passcode-123"))
            .expect("unlock with valid passcode");
        match unlocked {
            TdataInspection::Unlocked {
                uses_passcode,
                accounts,
            } => {
                assert!(uses_passcode);
                assert_eq!(accounts.len(), 1);
                assert_eq!(accounts[0].id, "client_locked:300003");
            }
            TdataInspection::PasscodeRequired => panic!("expected unlocked"),
        }

        vault.set_passcode("client_locked", "sample-passcode-123");
        assert!(vault.contains("client_locked"));
        assert!(!format!("{vault:?}").contains("sample-passcode-123"));

        let cached_pass = vault.get_passcode("client_locked").expect("passcode in vault");
        let session = load_account_session("client_locked", dir.path(), Some(&cached_pass), 300_003)
            .expect("load unlocked session");
        assert!(!format!("{session:?}").contains("165, 165"));

        vault.remove_passcode("client_locked");
        assert!(!vault.contains("client_locked"));
        let relocked = inspect_tdata(
            "client_locked",
            dir.path(),
            vault.get_passcode("client_locked").as_deref().map(String::as_str),
        )
        .expect("re-inspect after relock");
        assert_eq!(relocked, TdataInspection::PasscodeRequired);
    }

    #[test]
    fn rejects_zero_auth_key_invalid_dc_and_invalid_user_id() {
        let zero_dir = SyntheticTdataBuilder::new()
            .add_account(0, 2, 100_001, [0u8; 256])
            .build();
        let zero_err = inspect_tdata("client_zero", zero_dir.path(), None).unwrap_err();
        assert!(matches!(zero_err, AppError::Telegram(_)));

        for bad_dc in [0, -1, 99] {
            let bad_dc_dir = SyntheticTdataBuilder::new()
                .add_account(0, bad_dc, 100_001, [0x55u8; 256])
                .build();
            let err = inspect_tdata("client_dc", bad_dc_dir.path(), None).unwrap_err();
            assert!(matches!(err, AppError::Telegram(_)), "dc {bad_dc} must fail");
        }

        for bad_uid in [0, -5] {
            let bad_uid_dir = SyntheticTdataBuilder::new()
                .add_account(0, 2, bad_uid, [0x55u8; 256])
                .build();
            let err = inspect_tdata("client_uid", bad_uid_dir.path(), None).unwrap_err();
            assert!(matches!(err, AppError::Telegram(_)), "uid {bad_uid} must fail");
        }
    }

    #[test]
    fn handles_missing_and_corrupted_key_datas() {
        let empty_dir = TempDir::new().expect("temp empty dir");
        let missing_err = inspect_tdata("client_missing", empty_dir.path(), None).unwrap_err();
        assert!(matches!(missing_err, AppError::KeyFileNotFound(_)));

        let missing_dir_err =
            inspect_tdata("client_absent", &PathBuf::from("nonexistent_tdata_dir_xyz"), None)
                .unwrap_err();
        assert!(matches!(missing_dir_err, AppError::NotFound(_)));

        let corrupt_dir = SyntheticTdataBuilder::new()
            .add_account(0, 2, 100_001, [0x33u8; 256])
            .build();
        let key_path = corrupt_dir.path().join("key_datas");
        let mut raw = fs::read(&key_path).expect("read key_datas");
        let last = raw.len() - 1;
        raw[last] ^= 0xFF; // corrupt trailing TDF$ MD5 checksum
        fs::write(&key_path, raw).expect("write corrupted key_datas");

        let corrupt_err = inspect_tdata("client_corrupt", corrupt_dir.path(), None).unwrap_err();
        assert!(matches!(corrupt_err, AppError::Telegram(_)));
    }

    #[test]
    fn zero_account_tdata_maps_to_no_accounts() {
        let zero_dir = SyntheticTdataBuilder::new().build();
        let err_inspect = inspect_tdata("client_zero", zero_dir.path(), None).unwrap_err();
        assert!(
            matches!(err_inspect, AppError::NoAccounts(ref cid) if cid == "client_zero"),
            "0-account key_datas must map to NoAccounts, got {err_inspect:?}"
        );
        let err_load = load_tdata_sessions("client_zero", zero_dir.path(), None).unwrap_err();
        assert!(matches!(err_load, AppError::NoAccounts(ref cid) if cid == "client_zero"));

        // 1-account key_datas with missing MTP slot file must also map to NoAccounts.
        let missing_slot_dir = SyntheticTdataBuilder::new()
            .add_account(0, 2, 100_001, [0x42u8; 256])
            .build();
        let slot_file = missing_slot_dir
            .path()
            .join(format!("{}s", mtp_file_part("data")));
        fs::remove_file(&slot_file).expect("remove mtp slot file");
        let err_missing_slot =
            inspect_tdata("client_missing_slot", missing_slot_dir.path(), None).unwrap_err();
        assert!(
            matches!(err_missing_slot, AppError::NoAccounts(ref cid) if cid == "client_missing_slot"),
            "1-account with missing slot file must map to NoAccounts, got {err_missing_slot:?}"
        );
    }
}
