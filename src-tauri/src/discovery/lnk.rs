use std::path::{Path, PathBuf};

use crate::error::{AppError, AppResult};

/// Windows `.lnk` 快捷方式解析结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedShortcut {
    pub target_path: Option<PathBuf>,
    pub working_dir: Option<PathBuf>,
    pub command_line_arguments: Option<String>,
}

/// 使用 `lnk` 库解析 Windows `.lnk` 快捷方式文件。
pub fn parse_lnk_file(path: &Path) -> AppResult<ParsedShortcut> {
    let link = lnk::ShellLink::open(path, lnk::encoding::WINDOWS_1252).map_err(|err| {
        AppError::InvalidInput(format!("解析快捷方式 {} 失败: {err}", path.display()))
    })?;

    let mut target_path = extract_target_from_link_info(&link);
    let working_dir = link
        .string_data()
        .working_dir()
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    let command_line_arguments = link
        .string_data()
        .command_line_arguments()
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    if target_path.is_none()
        && let Some(rel) = link
            .string_data()
            .relative_path()
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    {
        let rel_path = Path::new(rel);
        target_path = if rel_path.is_absolute() {
            Some(rel_path.to_path_buf())
        } else if let Some(parent) = path.parent() {
            Some(parent.join(rel_path))
        } else {
            Some(rel_path.to_path_buf())
        };
    }

    Ok(ParsedShortcut {
        target_path,
        working_dir,
        command_line_arguments,
    })
}

fn extract_target_from_link_info(link: &lnk::ShellLink) -> Option<PathBuf> {
    let info = link.link_info().as_ref()?;
    let local_base = info.local_base_path();
    let base = info
        .local_base_path_unicode()
        .as_deref()
        .or(local_base)
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let suffix = info
        .common_path_suffix_unicode()
        .as_deref()
        .unwrap_or(info.common_path_suffix())
        .trim();

    if suffix.is_empty() {
        Some(PathBuf::from(base))
    } else {
        let joined = format!(
            "{}\\{}",
            base.trim_end_matches(['\\', '/']),
            suffix.trim_start_matches(['\\', '/'])
        );
        Some(PathBuf::from(joined))
    }
}

/// 按 Windows `CommandLineToArgvW` 规则拆分命令行参数字符串。
pub fn split_windows_command_line(input: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut chars = input.chars().peekable();

    while let Some(&ch) = chars.peek() {
        if ch.is_whitespace() {
            chars.next();
            continue;
        }

        let mut arg = String::new();
        let mut in_quotes = false;

        while let Some(c) = chars.next() {
            match c {
                '\\' => {
                    let mut backslashes = 1usize;
                    while matches!(chars.peek(), Some('\\')) {
                        chars.next();
                        backslashes += 1;
                    }
                    if matches!(chars.peek(), Some('"')) {
                        for _ in 0..(backslashes / 2) {
                            arg.push('\\');
                        }
                        if backslashes % 2 == 1 {
                            chars.next();
                            arg.push('"');
                        }
                    } else {
                        for _ in 0..backslashes {
                            arg.push('\\');
                        }
                    }
                }
                '"' => {
                    if in_quotes && matches!(chars.peek(), Some('"')) {
                        chars.next();
                        arg.push('"');
                    } else {
                        in_quotes = !in_quotes;
                    }
                }
                c if c.is_whitespace() && !in_quotes => break,
                c => arg.push(c),
            }
        }

        args.push(arg);
    }

    args
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_windows_command_line_with_quotes_and_spaces() {
        let args = split_windows_command_line(r#"-workdir "D:\My Portable\Telegram Work" -autostart"#);
        assert_eq!(
            args,
            vec!["-workdir", r"D:\My Portable\Telegram Work", "-autostart"]
        );
    }

    #[cfg(windows)]
    #[test]
    fn parses_real_windows_shortcut_via_lnk_crate() {
        use std::process::Command;

        let dir = tempfile::tempdir().expect("创建临时目录");
        let target_exe = dir.path().join("Telegram.exe");
        std::fs::write(&target_exe, b"stub").expect("写入占位程序");
        let lnk_path = dir.path().join("TelegramPortable.lnk");

        let ps_script = format!(
            "$ws = New-Object -ComObject WScript.Shell; \
             $s = $ws.CreateShortcut('{}'); \
             $s.TargetPath = '{}'; \
             $s.WorkingDirectory = '{}'; \
             $s.Arguments = '-workdir \"{}\"'; \
             $s.Save()",
            lnk_path.display().to_string().replace('\'', "''"),
            target_exe.display().to_string().replace('\'', "''"),
            dir.path().display().to_string().replace('\'', "''"),
            dir.path().display().to_string().replace('\'', "''"),
        );
        let status = Command::new("powershell")
            .args(["-NoProfile", "-Command", &ps_script])
            .status()
            .expect("调用 powershell 生成快捷方式");
        assert!(status.success());

        let parsed = parse_lnk_file(&lnk_path).expect("解析真实 .lnk");
        assert_eq!(parsed.target_path.as_deref(), Some(target_exe.as_path()));
        assert_eq!(parsed.working_dir.as_deref(), Some(dir.path()));
        let args = split_windows_command_line(parsed.command_line_arguments.as_deref().unwrap_or(""));
        assert_eq!(args.first().map(String::as_str), Some("-workdir"));
    }
}
