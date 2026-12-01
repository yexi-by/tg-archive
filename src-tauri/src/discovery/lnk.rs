use std::fs;
use std::path::{Path, PathBuf};

use crate::error::{AppError, AppResult};

const SHELL_LINK_HEADER_SIZE: u32 = 0x0000_004C;
const LINK_CLSID: [u8; 16] = [
    0x01, 0x14, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46,
];

const HAS_LINK_TARGET_ID_LIST: u32 = 0x0000_0001;
const HAS_LINK_INFO: u32 = 0x0000_0002;
const HAS_NAME: u32 = 0x0000_0004;
const HAS_RELATIVE_PATH: u32 = 0x0000_0008;
const HAS_WORKING_DIR: u32 = 0x0000_0010;
const HAS_ARGUMENTS: u32 = 0x0000_0020;
const HAS_ICON_LOCATION: u32 = 0x0000_0040;
const IS_UNICODE: u32 = 0x0000_0080;

const LINK_INFO_VOLUME_ID_AND_LOCAL_BASE_PATH: u32 = 0x0000_0001;
const LINK_INFO_COMMON_NETWORK_RELATIVE_LINK: u32 = 0x0000_0002;

const ENV_VAR_DATA_BLOCK_SIG: u32 = 0xA000_0001;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedShortcut {
    pub target_path: Option<PathBuf>,
    pub working_dir: Option<PathBuf>,
    pub command_line_arguments: Option<String>,
    pub relative_path: Option<PathBuf>,
}

/// Parses a Windows `.lnk` file using the pure-Rust `[MS-SHLLINK]` parser.
pub fn parse_lnk_file(path: &Path) -> AppResult<ParsedShortcut> {
    let data = fs::read(path)?;
    parse_lnk_bytes(&data, path.parent())
}

/// Parses raw `[MS-SHLLINK]` bytes without panicking or invoking COM.
pub fn parse_lnk_bytes(data: &[u8], lnk_dir: Option<&Path>) -> AppResult<ParsedShortcut> {
    parse_lnk_bytes_with_env(data, lnk_dir, &|key| std::env::var(key).ok())
}

fn parse_lnk_bytes_with_env(
    data: &[u8],
    lnk_dir: Option<&Path>,
    env_lookup: &dyn Fn(&str) -> Option<String>,
) -> AppResult<ParsedShortcut> {
    if data.len() < 76 {
        return Err(AppError::InvalidInput(
            "shortcut file is shorter than 76-byte ShellLinkHeader".to_string(),
        ));
    }

    let header_size = read_u32_le(data, 0)?;
    if header_size != SHELL_LINK_HEADER_SIZE {
        return Err(AppError::InvalidInput(format!(
            "invalid ShellLinkHeader size: 0x{header_size:08x}"
        )));
    }

    if data[4..20] != LINK_CLSID {
        return Err(AppError::InvalidInput(
            "invalid ShellLinkHeader CLSID".to_string(),
        ));
    }

    let link_flags = read_u32_le(data, 20)?;
    let mut pos: usize = 76;

    if link_flags & HAS_LINK_TARGET_ID_LIST != 0 {
        let id_list_size = usize::from(read_u16_le(data, pos)?);
        pos += 2;
        pos = checked_advance(pos, id_list_size, data.len(), "LinkTargetIDList")?;
    }

    let mut link_info_path: Option<String> = None;
    if link_flags & HAS_LINK_INFO != 0 {
        let link_info_size = usize::try_from(read_u32_le(data, pos)?)
            .map_err(|_| AppError::InvalidInput("LinkInfo size overflow".to_string()))?;
        if link_info_size < 28 {
            return Err(AppError::InvalidInput(format!(
                "invalid LinkInfo size: {link_info_size}"
            )));
        }
        let end = checked_advance(pos, link_info_size, data.len(), "LinkInfo")?;
        link_info_path = parse_link_info(&data[pos..end])?;
        pos = end;
    }

    let is_unicode = (link_flags & IS_UNICODE) != 0;
    if link_flags & HAS_NAME != 0 {
        let (_, next) = read_string_data(data, pos, is_unicode, "NAME")?;
        pos = next;
    }

    let mut relative_path_str: Option<String> = None;
    if link_flags & HAS_RELATIVE_PATH != 0 {
        let (val, next) = read_string_data(data, pos, is_unicode, "RELATIVE_PATH")?;
        if !val.is_empty() {
            relative_path_str = Some(val);
        }
        pos = next;
    }

    let mut working_dir_str: Option<String> = None;
    if link_flags & HAS_WORKING_DIR != 0 {
        let (val, next) = read_string_data(data, pos, is_unicode, "WORKING_DIR")?;
        if !val.is_empty() {
            working_dir_str = Some(val);
        }
        pos = next;
    }

    let mut arguments_str: Option<String> = None;
    if link_flags & HAS_ARGUMENTS != 0 {
        let (val, next) = read_string_data(data, pos, is_unicode, "COMMAND_LINE_ARGUMENTS")?;
        if !val.is_empty() {
            arguments_str = Some(val);
        }
        pos = next;
    }

    if link_flags & HAS_ICON_LOCATION != 0 {
        let (_, next) = read_string_data(data, pos, is_unicode, "ICON_LOCATION")?;
        pos = next;
    }

    let env_target = parse_extra_data_env_target(data, pos);

    let working_dir = working_dir_str
        .as_deref()
        .map(|s| expand_env_vars(s, env_lookup))
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);

    let relative_path = relative_path_str
        .as_deref()
        .map(|s| expand_env_vars(s, env_lookup))
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);

    let target_path = if let Some(raw) = link_info_path.filter(|s| !s.is_empty()) {
        Some(PathBuf::from(expand_env_vars(&raw, env_lookup)))
    } else if let Some(raw) = env_target.filter(|s| !s.is_empty()) {
        Some(PathBuf::from(expand_env_vars(&raw, env_lookup)))
    } else if let Some(rel) = &relative_path {
        if let Some(base) = lnk_dir.or(working_dir.as_deref()) {
            Some(base.join(rel))
        } else {
            Some(rel.clone())
        }
    } else {
        None
    };

    Ok(ParsedShortcut {
        target_path,
        working_dir,
        command_line_arguments: arguments_str,
        relative_path,
    })
}

/// Splits a Windows command-line argument string following `CommandLineToArgvW` quoting rules.
pub fn split_windows_command_line(raw: &str) -> Vec<String> {
    let chars: Vec<char> = raw.chars().collect();
    let mut args = Vec::new();
    let mut idx = 0;

    while idx < chars.len() {
        while idx < chars.len() && chars[idx].is_whitespace() {
            idx += 1;
        }
        if idx >= chars.len() {
            break;
        }

        let mut current = String::new();
        let mut in_quotes = false;

        while idx < chars.len() {
            let ch = chars[idx];
            if ch == '\\' {
                let mut slashes = 0usize;
                while idx + slashes < chars.len() && chars[idx + slashes] == '\\' {
                    slashes += 1;
                }
                if idx + slashes < chars.len() && chars[idx + slashes] == '"' {
                    for _ in 0..(slashes / 2) {
                        current.push('\\');
                    }
                    if slashes % 2 == 1 {
                        current.push('"');
                        idx += slashes + 1;
                    } else {
                        idx += slashes;
                        // Next char is '"'; let the quote handler toggle `in_quotes`.
                    }
                } else {
                    for _ in 0..slashes {
                        current.push('\\');
                    }
                    idx += slashes;
                }
            } else if ch == '"' {
                if in_quotes && idx + 1 < chars.len() && chars[idx + 1] == '"' {
                    current.push('"');
                    idx += 2;
                } else {
                    in_quotes = !in_quotes;
                    idx += 1;
                }
            } else if ch.is_whitespace() && !in_quotes {
                break;
            } else {
                current.push(ch);
                idx += 1;
            }
        }

        args.push(current);
    }

    args
}

fn parse_link_info(info: &[u8]) -> AppResult<Option<String>> {
    if info.len() < 28 {
        return Err(AppError::InvalidInput("LinkInfo buffer too short".to_string()));
    }

    let header_size = usize::try_from(read_u32_le(info, 4)?)
        .map_err(|_| AppError::InvalidInput("LinkInfoHeaderSize overflow".to_string()))?;
    if header_size < 28 || header_size > info.len() {
        return Err(AppError::InvalidInput(format!(
            "invalid LinkInfoHeaderSize: {header_size}"
        )));
    }

    let flags = read_u32_le(info, 8)?;
    let local_base_off = usize::try_from(read_u32_le(info, 16)?).unwrap_or(usize::MAX);
    let common_net_off = usize::try_from(read_u32_le(info, 20)?).unwrap_or(usize::MAX);
    let common_suffix_off = usize::try_from(read_u32_le(info, 24)?).unwrap_or(usize::MAX);

    let (local_base_unicode_off, common_suffix_unicode_off) = if header_size >= 0x24 {
        (
            usize::try_from(read_u32_le(info, 28)?).unwrap_or(usize::MAX),
            usize::try_from(read_u32_le(info, 32)?).unwrap_or(usize::MAX),
        )
    } else {
        (0, 0)
    };

    if flags & LINK_INFO_VOLUME_ID_AND_LOCAL_BASE_PATH != 0 {
        if header_size >= 0x24
            && local_base_unicode_off >= header_size
            && local_base_unicode_off < info.len()
        {
            let base = read_c_utf16_le(info, local_base_unicode_off);
            let suffix = if common_suffix_unicode_off >= header_size
                && common_suffix_unicode_off < info.len()
            {
                read_c_utf16_le(info, common_suffix_unicode_off)
            } else {
                String::new()
            };
            if !base.is_empty() {
                return Ok(Some(join_windows_suffix(&base, &suffix)));
            }
        }

        if local_base_off >= 28 && local_base_off < info.len() {
            let base = read_c_ansi(info, local_base_off);
            let suffix = if common_suffix_off >= 28 && common_suffix_off < info.len() {
                read_c_ansi(info, common_suffix_off)
            } else {
                String::new()
            };
            if !base.is_empty() {
                return Ok(Some(join_windows_suffix(&base, &suffix)));
            }
        }
    }

    if flags & LINK_INFO_COMMON_NETWORK_RELATIVE_LINK != 0
        && common_net_off >= 28
        && common_net_off + 20 <= info.len()
    {
        let cnrl = &info[common_net_off..];
        let cnrl_size = usize::try_from(read_u32_le(cnrl, 0)?).unwrap_or(0);
        if cnrl_size >= 20 && cnrl_size <= cnrl.len() {
            let cnrl_slice = &cnrl[..cnrl_size];
            let net_name_off = usize::try_from(read_u32_le(cnrl_slice, 8)?).unwrap_or(usize::MAX);
            let net_name_unicode_off = if net_name_off > 20 && cnrl_slice.len() >= 28 {
                usize::try_from(read_u32_le(cnrl_slice, 20)?).unwrap_or(0)
            } else {
                0
            };

            let net_name = if net_name_unicode_off >= 24 && net_name_unicode_off < cnrl_slice.len()
            {
                read_c_utf16_le(cnrl_slice, net_name_unicode_off)
            } else if net_name_off >= 20 && net_name_off < cnrl_slice.len() {
                read_c_ansi(cnrl_slice, net_name_off)
            } else {
                String::new()
            };

            let suffix = if header_size >= 0x24
                && common_suffix_unicode_off >= header_size
                && common_suffix_unicode_off < info.len()
            {
                read_c_utf16_le(info, common_suffix_unicode_off)
            } else if common_suffix_off >= 28 && common_suffix_off < info.len() {
                read_c_ansi(info, common_suffix_off)
            } else {
                String::new()
            };

            if !net_name.is_empty() {
                return Ok(Some(join_windows_suffix(&net_name, &suffix)));
            }
        }
    }

    Ok(None)
}

fn parse_extra_data_env_target(data: &[u8], mut pos: usize) -> Option<String> {
    while pos + 4 <= data.len() {
        let Ok(block_size_u32) = read_u32_le(data, pos) else {
            break;
        };
        if block_size_u32 < 4 {
            break;
        }
        let Ok(block_size) = usize::try_from(block_size_u32) else {
            break;
        };
        let Some(next) = pos.checked_add(block_size) else {
            break;
        };
        if next > data.len() {
            break;
        }

        if block_size >= 8
            && let Ok(sig) = read_u32_le(data, pos + 4)
            && sig == ENV_VAR_DATA_BLOCK_SIG
            && block_size >= 788
        {
            let target_unicode = decode_utf16_le_until_nul(&data[pos + 268..pos + 788]);
            if !target_unicode.is_empty() {
                return Some(target_unicode);
            }
            let target_ansi = decode_ansi_until_nul(&data[pos + 8..pos + 268]);
            if !target_ansi.is_empty() {
                return Some(target_ansi);
            }
        }

        pos = next;
    }
    None
}

fn read_string_data(
    data: &[u8],
    pos: usize,
    is_unicode: bool,
    label: &str,
) -> AppResult<(String, usize)> {
    let char_count = usize::from(read_u16_le(data, pos)?);
    let str_start = pos + 2;
    let byte_len = if is_unicode {
        char_count
            .checked_mul(2)
            .ok_or_else(|| AppError::InvalidInput(format!("{label} length overflow")))?
    } else {
        char_count
    };
    let end = checked_advance(str_start, byte_len, data.len(), label)?;
    let raw = &data[str_start..end];
    let text = if is_unicode {
        decode_utf16_le_exact(raw)
    } else {
        decode_ansi_until_nul(raw)
    };
    Ok((text, end))
}

fn checked_advance(pos: usize, len: usize, total: usize, label: &str) -> AppResult<usize> {
    let next = pos
        .checked_add(len)
        .ok_or_else(|| AppError::InvalidInput(format!("{label} offset overflow")))?;
    if next > total {
        return Err(AppError::InvalidInput(format!(
            "truncated {label} section in shortcut file"
        )));
    }
    Ok(next)
}

fn read_u16_le(data: &[u8], offset: usize) -> AppResult<u16> {
    let slice = data
        .get(offset..offset + 2)
        .ok_or_else(|| AppError::InvalidInput("unexpected EOF reading u16".to_string()))?;
    Ok(u16::from_le_bytes([slice[0], slice[1]]))
}

fn read_u32_le(data: &[u8], offset: usize) -> AppResult<u32> {
    let slice = data
        .get(offset..offset + 4)
        .ok_or_else(|| AppError::InvalidInput("unexpected EOF reading u32".to_string()))?;
    Ok(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn read_c_ansi(data: &[u8], offset: usize) -> String {
    data.get(offset..)
        .map(decode_ansi_until_nul)
        .unwrap_or_default()
}

fn read_c_utf16_le(data: &[u8], offset: usize) -> String {
    data.get(offset..)
        .map(decode_utf16_le_until_nul)
        .unwrap_or_default()
}

fn decode_utf16_le_exact(bytes: &[u8]) -> String {
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&pair| u16::from_le_bytes(pair))
        .collect();
    String::from_utf16_lossy(&units)
}

fn decode_utf16_le_until_nul(bytes: &[u8]) -> String {
    let mut units = Vec::new();
    for &pair in bytes.as_chunks::<2>().0 {
        let code = u16::from_le_bytes(pair);
        if code == 0 {
            break;
        }
        units.push(code);
    }
    String::from_utf16_lossy(&units)
}

fn decode_ansi_until_nul(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    let slice = &bytes[..end];
    if let Ok(utf8) = std::str::from_utf8(slice) {
        return utf8.to_string();
    }
    decode_windows_1252(slice)
}

fn decode_windows_1252(bytes: &[u8]) -> String {
    const CP1252_HIGH: [char; 32] = [
        '\u{20AC}', '\u{FFFD}', '\u{201A}', '\u{0192}', '\u{201E}', '\u{2026}', '\u{2020}',
        '\u{2021}', '\u{02C6}', '\u{2030}', '\u{0160}', '\u{2039}', '\u{0152}', '\u{FFFD}',
        '\u{017D}', '\u{FFFD}', '\u{FFFD}', '\u{2018}', '\u{2019}', '\u{201C}', '\u{201D}',
        '\u{2022}', '\u{2013}', '\u{2014}', '\u{02DC}', '\u{2122}', '\u{0161}', '\u{203A}',
        '\u{0153}', '\u{FFFD}', '\u{017E}', '\u{0178}',
    ];

    let mut out = String::with_capacity(bytes.len());
    for &b in bytes {
        match b {
            0x80..=0x9F => out.push(CP1252_HIGH[usize::from(b - 0x80)]),
            other => out.push(char::from(other)),
        }
    }
    out
}

fn join_windows_suffix(base: &str, suffix: &str) -> String {
    if suffix.is_empty() {
        return base.to_string();
    }
    let base_trimmed = base.trim_end_matches(['\\', '/']);
    let suffix_trimmed = suffix.trim_start_matches(['\\', '/']);
    if suffix_trimmed.is_empty() {
        base_trimmed.to_string()
    } else {
        format!(r"{base_trimmed}\{suffix_trimmed}")
    }
}

fn expand_env_vars(input: &str, env_lookup: &dyn Fn(&str) -> Option<String>) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after_start = &rest[start + 1..];
        if let Some(end) = after_start.find('%') {
            let var_name = &after_start[..end];
            if !var_name.is_empty()
                && let Some(val) = env_lookup(var_name)
            {
                out.push_str(&val);
            } else {
                out.push('%');
                out.push_str(var_name);
                out.push('%');
            }
            rest = &after_start[end + 1..];
        } else {
            out.push('%');
            out.push_str(after_start);
            return out;
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct SyntheticLnkBuilder {
        flags: u32,
        id_list: Vec<u8>,
        link_info: Vec<u8>,
        name: Option<String>,
        relative_path: Option<String>,
        working_dir: Option<String>,
        arguments: Option<String>,
        extra_blocks: Vec<Vec<u8>>,
    }

    impl SyntheticLnkBuilder {
        fn new(unicode: bool) -> Self {
            Self {
                flags: if unicode { IS_UNICODE } else { 0 },
                ..Default::default()
            }
        }

        fn with_id_list(mut self, payload: &[u8]) -> Self {
            self.flags |= HAS_LINK_TARGET_ID_LIST;
            self.id_list = payload.to_vec();
            self
        }

        fn with_local_link_info_unicode(mut self, base: &str, suffix: &str) -> Self {
            self.flags |= HAS_LINK_INFO;
            let header_size: u32 = 36;
            let vol_offset: u32 = header_size;
            let vol_table = [16u32.to_le_bytes(), 3u32.to_le_bytes(), 0u32.to_le_bytes(), 0x10u32.to_le_bytes()]
                .concat();
            let base_ansi = encode_c_ansi(base);
            let suffix_ansi = encode_c_ansi(suffix);
            let base_utf16 = encode_c_utf16_le(base);
            let suffix_utf16 = encode_c_utf16_le(suffix);

            let local_base_off = vol_offset + vol_table.len() as u32;
            let common_suffix_off = local_base_off + base_ansi.len() as u32;
            let local_base_uni_off = common_suffix_off + suffix_ansi.len() as u32;
            let common_suffix_uni_off = local_base_uni_off + base_utf16.len() as u32;
            let total_size = common_suffix_uni_off + suffix_utf16.len() as u32;

            let mut info = Vec::new();
            info.extend_from_slice(&total_size.to_le_bytes());
            info.extend_from_slice(&header_size.to_le_bytes());
            info.extend_from_slice(&LINK_INFO_VOLUME_ID_AND_LOCAL_BASE_PATH.to_le_bytes());
            info.extend_from_slice(&vol_offset.to_le_bytes());
            info.extend_from_slice(&local_base_off.to_le_bytes());
            info.extend_from_slice(&0u32.to_le_bytes());
            info.extend_from_slice(&common_suffix_off.to_le_bytes());
            info.extend_from_slice(&local_base_uni_off.to_le_bytes());
            info.extend_from_slice(&common_suffix_uni_off.to_le_bytes());
            info.extend_from_slice(&vol_table);
            info.extend_from_slice(&base_ansi);
            info.extend_from_slice(&suffix_ansi);
            info.extend_from_slice(&base_utf16);
            info.extend_from_slice(&suffix_utf16);

            self.link_info = info;
            self
        }

        fn with_local_link_info_ansi(mut self, base: &str, suffix: &str) -> Self {
            self.flags |= HAS_LINK_INFO;
            let header_size: u32 = 28;
            let vol_offset: u32 = header_size;
            let vol_table = [16u32.to_le_bytes(), 3u32.to_le_bytes(), 0u32.to_le_bytes(), 0x10u32.to_le_bytes()]
                .concat();
            let base_ansi = encode_c_ansi(base);
            let suffix_ansi = encode_c_ansi(suffix);

            let local_base_off = vol_offset + vol_table.len() as u32;
            let common_suffix_off = local_base_off + base_ansi.len() as u32;
            let total_size = common_suffix_off + suffix_ansi.len() as u32;

            let mut info = Vec::new();
            info.extend_from_slice(&total_size.to_le_bytes());
            info.extend_from_slice(&header_size.to_le_bytes());
            info.extend_from_slice(&LINK_INFO_VOLUME_ID_AND_LOCAL_BASE_PATH.to_le_bytes());
            info.extend_from_slice(&vol_offset.to_le_bytes());
            info.extend_from_slice(&local_base_off.to_le_bytes());
            info.extend_from_slice(&0u32.to_le_bytes());
            info.extend_from_slice(&common_suffix_off.to_le_bytes());
            info.extend_from_slice(&vol_table);
            info.extend_from_slice(&base_ansi);
            info.extend_from_slice(&suffix_ansi);

            self.link_info = info;
            self
        }

        fn with_relative_path(mut self, val: &str) -> Self {
            self.flags |= HAS_RELATIVE_PATH;
            self.relative_path = Some(val.to_string());
            self
        }

        fn with_working_dir(mut self, val: &str) -> Self {
            self.flags |= HAS_WORKING_DIR;
            self.working_dir = Some(val.to_string());
            self
        }

        fn with_arguments(mut self, val: &str) -> Self {
            self.flags |= HAS_ARGUMENTS;
            self.arguments = Some(val.to_string());
            self
        }

        fn with_unknown_extra_block(mut self, sig: u32, payload_len: usize) -> Self {
            let block_size = (8 + payload_len) as u32;
            let mut block = Vec::with_capacity(block_size as usize);
            block.extend_from_slice(&block_size.to_le_bytes());
            block.extend_from_slice(&sig.to_le_bytes());
            block.resize(block_size as usize, 0xCC);
            self.extra_blocks.push(block);
            self
        }

        fn with_env_var_block(mut self, target: &str) -> Self {
            let mut block = vec![0u8; 788];
            block[0..4].copy_from_slice(&788u32.to_le_bytes());
            block[4..8].copy_from_slice(&ENV_VAR_DATA_BLOCK_SIG.to_le_bytes());

            let ansi = encode_c_ansi(target);
            let ansi_len = ansi.len().min(260);
            block[8..8 + ansi_len].copy_from_slice(&ansi[..ansi_len]);

            let utf16 = encode_c_utf16_le(target);
            let utf16_len = utf16.len().min(520);
            block[268..268 + utf16_len].copy_from_slice(&utf16[..utf16_len]);

            self.extra_blocks.push(block);
            self
        }

        fn build(self) -> Vec<u8> {
            let mut out = vec![0u8; 76];
            out[0..4].copy_from_slice(&SHELL_LINK_HEADER_SIZE.to_le_bytes());
            out[4..20].copy_from_slice(&LINK_CLSID);
            out[20..24].copy_from_slice(&self.flags.to_le_bytes());

            if self.flags & HAS_LINK_TARGET_ID_LIST != 0 {
                out.extend_from_slice(&(self.id_list.len() as u16).to_le_bytes());
                out.extend_from_slice(&self.id_list);
            }
            if self.flags & HAS_LINK_INFO != 0 {
                out.extend_from_slice(&self.link_info);
            }

            let unicode = (self.flags & IS_UNICODE) != 0;
            for s in [
                self.name.as_deref(),
                self.relative_path.as_deref(),
                self.working_dir.as_deref(),
                self.arguments.as_deref(),
            ]
            .into_iter()
            .flatten()
            {
                write_string_data(&mut out, s, unicode);
            }

            for block in self.extra_blocks {
                out.extend_from_slice(&block);
            }
            out.extend_from_slice(&0u32.to_le_bytes()); // TerminalBlock
            out
        }
    }

    fn write_string_data(out: &mut Vec<u8>, s: &str, unicode: bool) {
        if unicode {
            let units: Vec<u16> = s.encode_utf16().collect();
            out.extend_from_slice(&(units.len() as u16).to_le_bytes());
            for u in units {
                out.extend_from_slice(&u.to_le_bytes());
            }
        } else {
            let bytes = s.as_bytes();
            out.extend_from_slice(&(bytes.len() as u16).to_le_bytes());
            out.extend_from_slice(bytes);
        }
    }

    fn encode_c_ansi(s: &str) -> Vec<u8> {
        let mut out = s.as_bytes().to_vec();
        out.push(0);
        out
    }

    fn encode_c_utf16_le(s: &str) -> Vec<u8> {
        let mut out = Vec::new();
        for u in s.encode_utf16() {
            out.extend_from_slice(&u.to_le_bytes());
        }
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }

    #[test]
    fn parses_unicode_lnk_with_arguments_and_working_dir() {
        let bytes = SyntheticLnkBuilder::new(true)
            .with_id_list(&[0x12, 0x34, 0x00, 0x00])
            .with_local_link_info_unicode(r"D:\Apps\ClientA", "Messenger.exe")
            .with_working_dir(r"D:\Apps\ClientA")
            .with_arguments(r#"-workdir "D:\Portables\Profile A""#)
            .build();

        let parsed = parse_lnk_bytes(&bytes, None).expect("parse unicode lnk");
        assert_eq!(
            parsed.target_path,
            Some(PathBuf::from(r"D:\Apps\ClientA\Messenger.exe"))
        );
        assert_eq!(parsed.working_dir, Some(PathBuf::from(r"D:\Apps\ClientA")));
        assert_eq!(
            parsed.command_line_arguments.as_deref(),
            Some(r#"-workdir "D:\Portables\Profile A""#)
        );

        let split = split_windows_command_line(parsed.command_line_arguments.as_deref().unwrap());
        assert_eq!(split, vec!["-workdir", r"D:\Portables\Profile A"]);
    }

    #[test]
    fn parses_ansi_lnk_and_cp1252_fallback() {
        let bytes = SyntheticLnkBuilder::new(false)
            .with_local_link_info_ansi(r"C:\Tools\TG", "app.exe")
            .with_arguments(r#"--workdir="C:\Profiles\My Profile" -tray"#)
            .build();

        let parsed = parse_lnk_bytes(&bytes, None).expect("parse ansi lnk");
        assert_eq!(
            parsed.target_path,
            Some(PathBuf::from(r"C:\Tools\TG\app.exe"))
        );
        let split = split_windows_command_line(parsed.command_line_arguments.as_deref().unwrap());
        assert_eq!(
            split,
            vec![r"--workdir=C:\Profiles\My Profile", "-tray"]
        );

        // Non-UTF8 byte 0x80 (Euro sign in Windows-1252) must decode cleanly without panic.
        assert_eq!(decode_ansi_until_nul(&[0x41, 0x80, 0x42, 0x00]), "A\u{20AC}B");
    }

    #[test]
    fn resolves_relative_path_and_env_var_extra_data_skipping_unknown_blocks() {
        let rel_bytes = SyntheticLnkBuilder::new(true)
            .with_relative_path(r"sub\client.exe")
            .build();
        let parsed_rel =
            parse_lnk_bytes(&rel_bytes, Some(Path::new(r"D:\Shortcuts"))).expect("relative path");
        assert_eq!(
            parsed_rel.target_path,
            Some(PathBuf::from(r"D:\Shortcuts\sub\client.exe"))
        );

        let env_bytes = SyntheticLnkBuilder::new(true)
            .with_unknown_extra_block(0xA000_0009, 24)
            .with_env_var_block(r"%TEST_CLIENT_DIR%\Telegram.exe")
            .build();
        let parsed_env = parse_lnk_bytes_with_env(&env_bytes, None, &|k| {
            (k == "TEST_CLIENT_DIR").then(|| r"D:\EnvClient".to_string())
        })
        .expect("env var block");
        assert_eq!(
            parsed_env.target_path,
            Some(PathBuf::from(r"D:\EnvClient\Telegram.exe"))
        );
    }

    #[test]
    fn rejects_malformed_and_truncated_inputs_without_panicking() {
        assert!(parse_lnk_bytes(&[], None).is_err());
        assert!(parse_lnk_bytes(&[0u8; 75], None).is_err());

        let mut bad_clsid = vec![0u8; 76];
        bad_clsid[0..4].copy_from_slice(&SHELL_LINK_HEADER_SIZE.to_le_bytes());
        assert!(parse_lnk_bytes(&bad_clsid, None).is_err());

        // Truncated StringData
        let mut trunc = vec![0u8; 76];
        trunc[0..4].copy_from_slice(&SHELL_LINK_HEADER_SIZE.to_le_bytes());
        trunc[4..20].copy_from_slice(&LINK_CLSID);
        trunc[20..24].copy_from_slice(&(HAS_ARGUMENTS | IS_UNICODE).to_le_bytes());
        trunc.extend_from_slice(&100u16.to_le_bytes()); // claims 100 chars, 0 bytes follow
        assert!(parse_lnk_bytes(&trunc, None).is_err());
    }

    #[test]
    fn parses_network_relative_link_info_safely() {
        let net_name = encode_c_ansi(r"\\fileserver\share");
        let suffix = encode_c_ansi(r"Apps\Telegram.exe");
        let header_size: u32 = 28;
        let cnrl_off = header_size;
        let cnrl_size = (20 + net_name.len()) as u32;
        let suffix_off = cnrl_off + cnrl_size;
        let total_info_size = suffix_off + suffix.len() as u32;

        let mut info = Vec::new();
        info.extend_from_slice(&total_info_size.to_le_bytes());
        info.extend_from_slice(&header_size.to_le_bytes());
        info.extend_from_slice(&LINK_INFO_COMMON_NETWORK_RELATIVE_LINK.to_le_bytes());
        info.extend_from_slice(&0u32.to_le_bytes());
        info.extend_from_slice(&0u32.to_le_bytes());
        info.extend_from_slice(&cnrl_off.to_le_bytes());
        info.extend_from_slice(&suffix_off.to_le_bytes());

        // CommonNetworkRelativeLink
        info.extend_from_slice(&cnrl_size.to_le_bytes());
        info.extend_from_slice(&0x0002u32.to_le_bytes()); // ValidNetType
        info.extend_from_slice(&20u32.to_le_bytes()); // NetNameOffset
        info.extend_from_slice(&0u32.to_le_bytes()); // DeviceNameOffset
        info.extend_from_slice(&0x0002_0000u32.to_le_bytes()); // WNNC_NET_LANMAN
        info.extend_from_slice(&net_name);
        info.extend_from_slice(&suffix);

        let mut out = vec![0u8; 76];
        out[0..4].copy_from_slice(&SHELL_LINK_HEADER_SIZE.to_le_bytes());
        out[4..20].copy_from_slice(&LINK_CLSID);
        out[20..24].copy_from_slice(&HAS_LINK_INFO.to_le_bytes());
        out.extend_from_slice(&info);
        out.extend_from_slice(&0u32.to_le_bytes());

        let parsed = parse_lnk_bytes(&out, None).expect("network link info");
        assert_eq!(
            parsed.target_path,
            Some(PathBuf::from(r"\\fileserver\share\Apps\Telegram.exe"))
        );
    }

    #[cfg(windows)]
    #[test]
    fn parses_real_windows_shell_created_lnk_in_tempdir() {
        use std::process::{Command, Stdio};
        use tempfile::TempDir;

        let temp = TempDir::new().expect("temp dir");
        let client_dir = temp.path().join("PortableClient");
        let workdir = temp.path().join("WorkProfile");
        fs::create_dir_all(&client_dir).expect("create client dir");
        fs::create_dir_all(&workdir).expect("create workdir");

        let exe_path = client_dir.join("CustomClient.exe");
        fs::write(&exe_path, b"").expect("create dummy target exe");

        let lnk_path = temp.path().join("CustomClient.lnk");
        let args = format!(r#"-workdir "{}" -tray"#, workdir.display());

        let ps_script = concat!(
            "$shell = New-Object -ComObject WScript.Shell; ",
            "$sc = $shell.CreateShortcut($env:TG_LNK_PATH); ",
            "$sc.TargetPath = $env:TG_LNK_TARGET; ",
            "$sc.WorkingDirectory = $env:TG_LNK_WORKDIR; ",
            "$sc.Arguments = $env:TG_LNK_ARGS; ",
            "$sc.Save()"
        );

        let output = Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-WindowStyle",
                "Hidden",
                "-Command",
                ps_script,
            ])
            .env("TG_LNK_PATH", &lnk_path)
            .env("TG_LNK_TARGET", &exe_path)
            .env("TG_LNK_WORKDIR", &client_dir)
            .env("TG_LNK_ARGS", &args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .expect("run powershell WScript.Shell");

        assert!(
            output.status.success(),
            "powershell CreateShortcut failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(lnk_path.is_file(), "expected real .lnk file to exist");

        let parsed = parse_lnk_file(&lnk_path).expect("parse real Windows .lnk");
        assert_eq!(
            parsed
                .target_path
                .as_deref()
                .map(|p| p.to_string_lossy().to_ascii_lowercase()),
            Some(exe_path.to_string_lossy().to_ascii_lowercase())
        );
        assert_eq!(
            parsed
                .working_dir
                .as_deref()
                .map(|p| p.to_string_lossy().to_ascii_lowercase()),
            Some(client_dir.to_string_lossy().to_ascii_lowercase())
        );
        let parsed_args = parsed
            .command_line_arguments
            .as_deref()
            .expect("parsed arguments");
        let tokens = split_windows_command_line(parsed_args);
        assert_eq!(
            tokens,
            vec![
                "-workdir".to_string(),
                workdir.to_string_lossy().into_owned(),
                "-tray".to_string(),
            ]
        );
    }
}
