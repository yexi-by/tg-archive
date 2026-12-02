use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use zeroize::Zeroize;

use crate::error::{AppError, AppResult};

pub const DPAPI_PROXY_PREFIX: &str = "dpapi:v1:";
const DPAPI_ENTROPY: &[u8] = b"tg-archive-proxy-credentials-v1";
const REDACTED_USERINFO: &str = "***";

/// Returns `true` if a proxy URL embeds userinfo credentials (`scheme://user[:pass]@host`).
pub fn proxy_url_has_credentials(raw: &str) -> bool {
    let trimmed = raw.trim();
    let Some((_, rest)) = trimmed.split_once("://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    authority.contains('@')
}

/// Protects a proxy URL for persistent SQLite storage.
///
/// URLs without embedded credentials are stored verbatim for transparent diagnostics.
/// URLs with embedded credentials (`scheme://user:pass@host`) are encrypted with
/// Windows DPAPI (`CryptProtectData`, `CRYPTPROTECT_UI_FORBIDDEN`) and prefixed
/// with `dpapi:v1:` so plaintext proxy credentials never touch disk.
pub fn protect_proxy_url_for_storage(raw: Option<&str>) -> AppResult<Option<String>> {
    let Some(trimmed) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };

    if trimmed.starts_with(DPAPI_PROXY_PREFIX) {
        return Ok(Some(trimmed.to_string()));
    }

    if !proxy_url_has_credentials(trimmed) {
        return Ok(Some(trimmed.to_string()));
    }

    let ciphertext = dpapi_protect(trimmed.as_bytes())?;
    Ok(Some(format!(
        "{DPAPI_PROXY_PREFIX}{}",
        BASE64_STANDARD.encode(ciphertext)
    )))
}

/// Restores a proxy URL loaded from SQLite storage for in-memory backend use.
///
/// Transparently decrypts `dpapi:v1:` blobs while remaining backwards-compatible
/// with credential-free URLs and legacy records.
pub fn unprotect_proxy_url_from_storage(stored: Option<&str>) -> AppResult<Option<String>> {
    let Some(trimmed) = stored.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };

    let Some(encoded) = trimmed.strip_prefix(DPAPI_PROXY_PREFIX) else {
        return Ok(Some(trimmed.to_string()));
    };

    let ciphertext = BASE64_STANDARD.decode(encoded).map_err(|_| {
        AppError::ProxyConfig("stored proxy credential envelope is malformed".to_string())
    })?;
    let mut plaintext = dpapi_unprotect(&ciphertext)?;
    let result = String::from_utf8(plaintext.clone()).map_err(|_| {
        AppError::ProxyConfig("stored proxy credential is not valid UTF-8".to_string())
    });
    plaintext.zeroize();
    result.map(Some)
}

/// Returns a UI/IPC-safe proxy URL where embedded credentials are replaced with `***@`.
///
/// Credential-free URLs (e.g. `socks5://127.0.0.1:1080`) are preserved intact.
pub fn redact_proxy_url_for_ui(raw: Option<&str>) -> Option<String> {
    let trimmed = raw.map(str::trim).filter(|s| !s.is_empty())?;
    if trimmed.starts_with(DPAPI_PROXY_PREFIX) {
        let plain = unprotect_proxy_url_from_storage(Some(trimmed)).ok().flatten()?;
        return redact_plain_proxy_url(&plain);
    }
    redact_plain_proxy_url(trimmed)
}

fn redact_plain_proxy_url(trimmed: &str) -> Option<String> {
    if !proxy_url_has_credentials(trimmed) {
        return Some(trimmed.to_string());
    }
    let (scheme, rest) = trimmed.split_once("://")?;
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    let suffix = &rest[authority_end..];
    let (_, host_port) = authority.rsplit_once('@')?;
    Some(format!("{scheme}://{REDACTED_USERINFO}@{host_port}{suffix}"))
}

/// Returns `true` when `submitted` matches the UI-redacted placeholder of `existing_plain`,
/// allowing settings updates to preserve existing DPAPI-protected credentials untouched.
pub fn is_redacted_proxy_placeholder(submitted: &str, existing_plain: Option<&str>) -> bool {
    let Some(existing) = existing_plain.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    if !proxy_url_has_credentials(existing) {
        return false;
    }
    redact_proxy_url_for_ui(Some(existing)).as_deref() == Some(submitted.trim())
}

#[cfg(windows)]
fn dpapi_protect(plaintext: &[u8]) -> AppResult<Vec<u8>> {
    use windows::Win32::Foundation::{HLOCAL, LocalFree};
    use windows::Win32::Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData,
    };

    let input_blob = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(plaintext.len())
            .map_err(|_| AppError::ProxyConfig("proxy credential too large".to_string()))?,
        pbData: plaintext.as_ptr().cast_mut(),
    };
    let entropy_blob = CRYPT_INTEGER_BLOB {
        cbData: DPAPI_ENTROPY.len() as u32,
        pbData: DPAPI_ENTROPY.as_ptr().cast_mut(),
    };
    let mut output_blob = CRYPT_INTEGER_BLOB::default();

    unsafe {
        CryptProtectData(
            &input_blob,
            windows::core::PCWSTR::null(),
            Some(&entropy_blob),
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output_blob,
        )
    }
    .map_err(|e| AppError::ProxyConfig(format!("Windows DPAPI encryption failed: {e}")))?;

    let bytes = if output_blob.pbData.is_null() || output_blob.cbData == 0 {
        Vec::new()
    } else {
        unsafe {
            let slice = std::slice::from_raw_parts(output_blob.pbData, output_blob.cbData as usize);
            let out = slice.to_vec();
            let _ = LocalFree(Some(HLOCAL(output_blob.pbData.cast())));
            out
        }
    };
    Ok(bytes)
}

#[cfg(windows)]
fn dpapi_unprotect(ciphertext: &[u8]) -> AppResult<Vec<u8>> {
    use windows::Win32::Foundation::{HLOCAL, LocalFree};
    use windows::Win32::Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptUnprotectData,
    };

    let input_blob = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(ciphertext.len())
            .map_err(|_| AppError::ProxyConfig("encrypted proxy credential too large".to_string()))?,
        pbData: ciphertext.as_ptr().cast_mut(),
    };
    let entropy_blob = CRYPT_INTEGER_BLOB {
        cbData: DPAPI_ENTROPY.len() as u32,
        pbData: DPAPI_ENTROPY.as_ptr().cast_mut(),
    };
    let mut output_blob = CRYPT_INTEGER_BLOB::default();

    unsafe {
        CryptUnprotectData(
            &input_blob,
            None,
            Some(&entropy_blob),
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output_blob,
        )
    }
    .map_err(|_| {
        AppError::ProxyConfig("Windows DPAPI decryption failed for stored proxy credentials".to_string())
    })?;

    if output_blob.pbData.is_null() || output_blob.cbData == 0 {
        return Ok(Vec::new());
    }

    let bytes = unsafe {
        let slice = std::slice::from_raw_parts_mut(output_blob.pbData, output_blob.cbData as usize);
        let out = slice.to_vec();
        slice.zeroize();
        let _ = LocalFree(Some(HLOCAL(output_blob.pbData.cast())));
        out
    };
    Ok(bytes)
}

#[cfg(not(windows))]
fn dpapi_protect(plaintext: &[u8]) -> AppResult<Vec<u8>> {
    Ok(plaintext.to_vec())
}

#[cfg(not(windows))]
fn dpapi_unprotect(ciphertext: &[u8]) -> AppResult<Vec<u8>> {
    Ok(ciphertext.to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dpapi_round_trip_protects_credentials_and_preserves_plain_urls() {
        let plain_no_auth = "socks5://127.0.0.1:7890";
        assert!(!proxy_url_has_credentials(plain_no_auth));
        assert_eq!(
            protect_proxy_url_for_storage(Some(plain_no_auth)).expect("protect plain"),
            Some(plain_no_auth.to_string())
        );
        assert_eq!(
            redact_proxy_url_for_ui(Some(plain_no_auth)),
            Some(plain_no_auth.to_string())
        );

        let with_auth = "socks5://alice:super_secret_pw@127.0.0.1:1080";
        assert!(proxy_url_has_credentials(with_auth));

        let protected = protect_proxy_url_for_storage(Some(with_auth))
            .expect("protect with auth")
            .expect("protected string");
        assert!(protected.starts_with(DPAPI_PROXY_PREFIX));
        #[cfg(windows)]
        {
            assert!(!protected.contains("alice"));
            assert!(!protected.contains("super_secret_pw"));
        }

        // Idempotent when already protected
        assert_eq!(
            protect_proxy_url_for_storage(Some(&protected)).expect("idempotent protect"),
            Some(protected.clone())
        );

        let restored = unprotect_proxy_url_from_storage(Some(&protected))
            .expect("unprotect")
            .expect("restored string");
        assert_eq!(restored, with_auth);

        let ui_redacted = redact_proxy_url_for_ui(Some(with_auth)).expect("redacted");
        assert_eq!(ui_redacted, "socks5://***@127.0.0.1:1080");
        assert!(!ui_redacted.contains("alice"));
        assert!(!ui_redacted.contains("super_secret_pw"));
        assert!(is_redacted_proxy_placeholder(&ui_redacted, Some(with_auth)));
        assert!(!is_redacted_proxy_placeholder(
            "socks5://127.0.0.1:1080",
            Some(with_auth)
        ));
    }

    #[test]
    fn malformed_dpapi_envelope_fails_cleanly_without_panicking() {
        let bad_b64 = unprotect_proxy_url_from_storage(Some("dpapi:v1:!!!not-base64!!!"));
        assert!(matches!(bad_b64, Err(AppError::ProxyConfig(_))));

        #[cfg(windows)]
        {
            let bad_cipher = unprotect_proxy_url_from_storage(Some("dpapi:v1:AAAA"));
            assert!(matches!(bad_cipher, Err(AppError::ProxyConfig(_))));
        }
    }
}
