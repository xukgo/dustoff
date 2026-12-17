//! 面向用户可见输出的文本转义：标准输出、标准错误与运行日志。
//!
//! 仅用于展示。展示文本不得用于身份判定、文件访问或授权；原始路径始终以 `Path` 形式传递。

use std::ffi::OsStr;
use std::path::Path;

/// 把控制字符转义为可见形式，防止路径或诊断中的换行伪造行（修复 R10，复审 L-07）。
/// 合法 Unicode 字符（包括字面替换字符 U+FFFD）原样保留。
pub fn escape_control(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => out.push_str(&format!("\\u{{{:x}}}", u32::from(c))),
            c => out.push(c),
        }
    }
    out
}

/// 路径的展示形式。合法 UTF-8 部分经 `escape_control`；无法表示的原生单元以可见转义显示：
/// Unix 为 `\xHH` 字节，Windows 为未配对代理项的 `\u{XXXX}`。与字面替换字符可以区分。
pub fn show_path(path: &Path) -> String {
    os_text(path.as_os_str())
}

#[cfg(unix)]
fn os_text(text: &OsStr) -> String {
    use std::os::unix::ffi::OsStrExt;
    let mut out = String::new();
    let mut rest = text.as_bytes();
    while !rest.is_empty() {
        match std::str::from_utf8(rest) {
            Ok(valid) => {
                out.push_str(&escape_control(valid));
                break;
            }
            Err(err) => {
                let (valid, after) = rest.split_at(err.valid_up_to());
                if let Ok(valid) = std::str::from_utf8(valid) {
                    out.push_str(&escape_control(valid));
                }
                let bad = err.error_len().unwrap_or(after.len());
                for byte in &after[..bad] {
                    out.push_str(&format!("\\x{byte:02x}"));
                }
                rest = &after[bad..];
            }
        }
    }
    out
}

#[cfg(windows)]
fn os_text(text: &OsStr) -> String {
    use std::os::windows::ffi::OsStrExt;
    char::decode_utf16(text.encode_wide())
        .map(|unit| match unit {
            Ok(ch) => escape_control(ch.encode_utf8(&mut [0; 4])),
            Err(err) => format!("\\u{{{:x}}}", err.unpaired_surrogate()),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_characters_are_escaped_visibly() {
        assert_eq!(escape_control("a\nb\tc"), "a\\nb\\tc");
        assert_eq!(escape_control("x\u{7}y"), "x\\u{7}y");
        assert_eq!(escape_control("普通"), "普通");
    }

    #[test]
    fn literal_replacement_character_is_not_confused_with_invalid_bytes() {
        let literal = Path::new("a\u{fffd}b");
        assert_eq!(show_path(literal), "a\u{fffd}b");
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            let raw = Path::new(OsStr::from_bytes(b"a\xffb"));
            assert_eq!(show_path(raw), "a\\xffb");
            assert_ne!(show_path(raw), show_path(literal));
        }
    }

    #[test]
    fn forged_line_breaks_in_paths_stay_on_one_line() {
        let forged = Path::new("bad\nFAKE reason=x");
        assert!(!show_path(forged).contains('\n'));
    }
}
