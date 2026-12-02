use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use zeroize::Zeroize;

use crate::error::{AppError, AppResult};

pub const DPAPI_PROXY_PREFIX: &str = "dpapi:v1:";
const DPAPI_ENTROPY: &[u8] = b"tg-archive-proxy-credentials-v1";
const REDACTED_USERINFO: &str = "***";

/// 判断代理 URL 是否包含内嵌认证凭据（`scheme://user[:pass]@host`）。
pub fn proxy_url_has_credentials(raw: &str) -> bool {
    let trimmed = raw.trim();
    let Some((_, rest)) = trimmed.split_once("://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    authority.contains('@')
}

/// 对写入本地 SQLite 的代理 URL 进行持久化保护。
///
/// 不含认证信息的 URL 按原样存储以便排查诊断；
/// 含有认证凭据（`scheme://user:pass@host`）的 URL 会经 Windows DPAPI
/// （`CryptProtectData`、`CRYPTPROTECT_UI_FORBIDDEN`）加密并附加 `dpapi:v1:` 前缀，
/// 避免明文代理凭据落盘。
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

/// 还原从 SQLite 读取的代理 URL 供后端内存使用。
///
/// 遇到 `dpapi:v1:` 密文封装时透明解密，同时向后兼容无凭据 URL 与历史记录。
pub fn unprotect_proxy_url_from_storage(stored: Option<&str>) -> AppResult<Option<String>> {
    let Some(trimmed) = stored.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };

    let Some(encoded) = trimmed.strip_prefix(DPAPI_PROXY_PREFIX) else {
        return Ok(Some(trimmed.to_string()));
    };

    let ciphertext = BASE64_STANDARD.decode(encoded).map_err(|_| {
        AppError::ProxyConfig("已保存的代理凭据密文格式损坏".to_string())
    })?;
    let mut plaintext = dpapi_unprotect(&ciphertext)?;
    let result = String::from_utf8(plaintext.clone()).map_err(|_| {
        AppError::ProxyConfig("已保存的代理凭据不是有效的 UTF-8 文本".to_string())
    });
    plaintext.zeroize();
    result.map(Some)
}

/// 生成供界面与 IPC 安全展示的脱敏代理 URL，将内嵌凭据替换为 `***@`。
///
/// 不含凭据的代理地址（如 `socks5://127.0.0.1:1080`）保持原样返回。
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

/// 判断用户提交的地址 `submitted` 是否与既有凭据 `existing_plain` 的脱敏占位串一致，
/// 以便更新客户端设置时无感保留既有 DPAPI 加密凭据。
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
            .map_err(|_| AppError::ProxyConfig("代理凭据长度超出限制".to_string()))?,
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
    .map_err(|e| AppError::ProxyConfig(format!("Windows DPAPI 加密代理凭据失败: {e}")))?;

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
            .map_err(|_| AppError::ProxyConfig("加密后的代理凭据长度超出限制".to_string()))?,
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
        AppError::ProxyConfig("无法通过 Windows DPAPI 解密已保存的代理凭据".to_string())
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

        // 对已经加密封装的密文重复调用应保持幂等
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
