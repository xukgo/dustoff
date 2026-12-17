//! 运行日志归属头与令牌（归属清单格式版本 2，ADR-SAFE-048 修订）。
//!
//! 每个由 Dustoff 创建的活动日志首行是固定长度、可严格解析的归属头：
//! `#dustoff-log-owner v1 <32 位小写十六进制令牌>\n`。令牌取自操作系统随机源（128 bit），
//! 并登记在归属清单中。令牌是在对象身份、普通文件、单链接、路径一致与封存属性核验之外新增的归属证据，
//! 不替代其中任何一项。它不是不可伪造的所有权证明：能读取日志的本地用户可以复制归属头，
//! 该残留风险遵守既有可信本地文件系统边界，记录于 docs/design/observability.md#归属证据。

use std::fmt::Write as _;
use std::fs::File;
use std::io;

/// 令牌的随机字节数（128 bit）。
const TOKEN_BYTES: usize = 16;
const TOKEN_HEX_LEN: usize = TOKEN_BYTES * 2;
const HEADER_PREFIX: &str = "#dustoff-log-owner v1 ";
/// 归属头的字节长度（含结尾换行），计入单文件大小上限。
pub const HEADER_LEN: usize = HEADER_PREFIX.len() + TOKEN_HEX_LEN + 1;
/// [`HEADER_LEN`] 的 `u64` 形式，用于与文件长度、单文件上限比较。
pub const HEADER_BYTES: u64 = HEADER_LEN as u64;

/// 随机源。生产实现为 [`crate::platform::random_bytes`]；测试以此注入失败。
pub type RandomSource = fn(&mut [u8]) -> io::Result<()>;

/// 生成新令牌。随机源失败或返回全零缓冲时返回错误，绝不产生默认令牌。
pub fn new_token(source: RandomSource) -> io::Result<String> {
    let mut bytes = [0u8; TOKEN_BYTES];
    source(&mut bytes)?;
    if bytes.iter().all(|byte| *byte == 0) {
        return Err(io::Error::other("随机源返回全零缓冲，拒绝使用"));
    }
    let mut token = String::with_capacity(TOKEN_HEX_LEN);
    for byte in bytes {
        write!(token, "{byte:02x}").map_err(io::Error::other)?;
    }
    Ok(token)
}

/// 令牌是否为 32 位小写十六进制。
pub fn is_valid_token(token: &str) -> bool {
    token.len() == TOKEN_HEX_LEN
        && token
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// 归属头文本（含结尾换行）。
pub fn header_line(token: &str) -> String {
    format!("{HEADER_PREFIX}{token}\n")
}

/// 读取并严格解析文件开头的归属头，返回其中的令牌。
///
/// 从偏移 0 定位读取，不依赖也不改变句柄的当前位置，因此可在已打开的追加句柄上反复调用而不影响追加。
/// 缺失、截断、格式或版本不符一律返回原因。
pub fn read_token(file: &File) -> Result<String, String> {
    let mut buf = [0u8; HEADER_LEN];
    crate::platform::read_exact_at(file, &mut buf, 0).map_err(|err| {
        if err.kind() == io::ErrorKind::UnexpectedEof {
            "归属头缺失或截断".to_owned()
        } else {
            format!("无法读取归属头: {err}")
        }
    })?;
    let text = std::str::from_utf8(&buf).map_err(|_| "归属头不是有效文本".to_owned())?;
    let token = text
        .strip_prefix(HEADER_PREFIX)
        .and_then(|rest| rest.strip_suffix('\n'))
        .ok_or_else(|| "归属头格式或版本不受支持".to_owned())?;
    if is_valid_token(token) {
        Ok(token.to_owned())
    } else {
        Err("归属头令牌格式非法".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn fixed(buf: &mut [u8]) -> io::Result<()> {
        for (index, byte) in buf.iter_mut().enumerate() {
            *byte = u8::try_from(index + 1).unwrap_or(0xff);
        }
        Ok(())
    }

    fn failing(_: &mut [u8]) -> io::Result<()> {
        Err(io::Error::other("注入的随机源故障"))
    }

    fn zeros(buf: &mut [u8]) -> io::Result<()> {
        buf.fill(0);
        Ok(())
    }

    #[test]
    fn os_random_source_yields_distinct_128_bit_tokens() -> io::Result<()> {
        let first = new_token(crate::platform::random_bytes)?;
        let second = new_token(crate::platform::random_bytes)?;
        assert_eq!(first.len(), 32);
        assert!(is_valid_token(&first));
        assert_ne!(first, second, "两个令牌必须不同");
        Ok(())
    }

    #[test]
    fn failing_or_degenerate_random_source_never_yields_a_token() {
        assert!(new_token(failing).is_err());
        assert!(new_token(zeros).is_err(), "全零缓冲不是可信的随机输出");
    }

    #[test]
    fn header_is_fixed_length_and_round_trips() -> Result<(), Box<dyn std::error::Error>> {
        let token = new_token(fixed)?;
        let line = header_line(&token);
        assert_eq!(line.len(), HEADER_LEN);
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("h");
        File::create(&path)?.write_all(line.as_bytes())?;
        assert_eq!(read_token(&File::open(&path)?)?, token);
        Ok(())
    }

    #[test]
    fn malformed_headers_are_rejected_with_a_reason() -> Result<(), Box<dyn std::error::Error>> {
        let good = header_line(&new_token(fixed)?);
        let cases: [(&str, Vec<u8>); 6] = [
            ("空文件", Vec::new()),
            ("截断", good.as_bytes()[..HEADER_LEN - 1].to_vec()),
            ("未知版本", good.replace("v1", "v2").into_bytes()),
            (
                "大写十六进制",
                good.to_uppercase()
                    .replace("#DUSTOFF-LOG-OWNER V1", "#dustoff-log-owner v1")
                    .into_bytes(),
            ),
            ("缺少换行", {
                let mut bytes = good.clone().into_bytes();
                bytes[HEADER_LEN - 1] = b' ';
                bytes
            }),
            ("非文本", vec![0xff; HEADER_LEN]),
        ];
        let dir = tempfile::tempdir()?;
        for (label, bytes) in cases {
            let path = dir.path().join("h");
            fs_write(&path, &bytes)?;
            assert!(
                read_token(&File::open(&path)?).is_err(),
                "{label} 必须被拒绝"
            );
        }
        Ok(())
    }

    fn fs_write(path: &std::path::Path, bytes: &[u8]) -> io::Result<()> {
        std::fs::write(path, bytes)
    }
}
