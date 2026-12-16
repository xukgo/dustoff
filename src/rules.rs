//! 自定义规则的语法：精确单一文件名（锚点、豁免标记）与直接子目录名模式。
//!
//! 目标模式只允许精确名称，或一个位于开头/末尾的 `*`。`*` 必须紧邻命名分隔符
//! （`-`、`_`、`.`），固定部分至少含一个字母或数字，且 `*` 至少匹配一个字符。

use std::ffi::OsStr;

/// 直接子目录名模式。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pattern {
    /// 精确名称。
    Exact(String),
    /// 前缀通配，例如 `cmake-build-*`。
    Prefix(String),
    /// 后缀通配，例如 `*-build`。
    Suffix(String),
}

/// 模式匹配的精确程度，用于同一规则内精确名称与通配并存的判定。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum MatchKind {
    Wild,
    Exact,
}

impl Pattern {
    /// 解析并校验一个目标模式；非法语法返回原因。
    pub fn parse(raw: &str) -> Result<Self, String> {
        if raw.is_empty() {
            return Err("目标名称不能为空".into());
        }
        if raw == "." || raw == ".." {
            return Err("目标名称不能是 . 或 ..".into());
        }
        if raw.contains(['/', '\\']) {
            return Err("目标名称只能是直接子目录名，不能含路径分隔符".into());
        }
        let stars = raw.matches('*').count();
        let has_other_glob = raw.contains(['?', '[', ']']);
        if has_other_glob {
            return Err("仅支持精确名称或单个 * 通配".into());
        }
        if stars == 0 {
            return Ok(Self::Exact(raw.to_owned()));
        }
        if stars != 1 {
            return Err("仅允许一个 * 通配".into());
        }
        if let Some(fixed) = raw.strip_suffix('*') {
            // 前缀模式：与 * 相邻的是固定部分的最后一个字符。
            check_fixed(fixed, fixed.chars().next_back())?;
            return Ok(Self::Prefix(fixed.to_owned()));
        }
        if let Some(fixed) = raw.strip_prefix('*') {
            // 后缀模式：与 * 相邻的是固定部分的第一个字符。
            check_fixed(fixed, fixed.chars().next())?;
            return Ok(Self::Suffix(fixed.to_owned()));
        }
        Err("* 只能位于名称的开头或末尾".into())
    }

    /// 与目录项名称匹配；非 UTF-8 名称无法无损比较，直接视为不匹配。
    pub fn matches(&self, name: &OsStr) -> Option<MatchKind> {
        let name = name.to_str()?;
        match self {
            Self::Exact(text) => (name == text).then_some(MatchKind::Exact),
            Self::Prefix(fixed) => (name.len() > fixed.len() && name.starts_with(fixed.as_str()))
                .then_some(MatchKind::Wild),
            Self::Suffix(fixed) => (name.len() > fixed.len() && name.ends_with(fixed.as_str()))
                .then_some(MatchKind::Wild),
        }
    }
}

/// 固定部分的约束：与 `*` 相邻的字符必须是命名分隔符，且固定部分至少含字母或数字。
fn check_fixed(fixed: &str, adjacent: Option<char>) -> Result<(), String> {
    if fixed.is_empty() {
        return Err("通配模式缺少固定部分".into());
    }
    if !matches!(adjacent, Some('-' | '_' | '.')) {
        return Err("* 必须紧邻 -、_ 或 . 等命名分隔符".into());
    }
    if !fixed.chars().any(char::is_alphanumeric) {
        return Err("通配模式的固定部分至少需要一个字母或数字".into());
    }
    Ok(())
}

/// 校验单一精确文件名（锚点、豁免标记）：非空，不含路径分隔符、通配符，且不是 `.`/`..`。
pub fn validate_file_name(raw: &str) -> Result<(), String> {
    if raw.is_empty() {
        return Err("文件名不能为空".into());
    }
    if raw == "." || raw == ".." {
        return Err("文件名不能是 . 或 ..".into());
    }
    if raw.contains(['/', '\\', '*', '?', '[', ']']) {
        return Err("必须是单一精确文件名，不能含路径分隔符或通配表达式".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepted_patterns_match_the_confirmed_grammar() -> Result<(), String> {
        for accepted in ["out", "cmake-build-*", "*-build", "obj_*", "*.tmp"] {
            Pattern::parse(accepted)?;
        }
        assert_eq!(
            Pattern::parse("cmake-build-*")?.matches(OsStr::new("cmake-build-debug")),
            Some(MatchKind::Wild)
        );
        assert_eq!(
            Pattern::parse("*-build")?.matches(OsStr::new("debug-build")),
            Some(MatchKind::Wild)
        );
        assert_eq!(
            Pattern::parse("out")?.matches(OsStr::new("out")),
            Some(MatchKind::Exact)
        );
        assert_eq!(Pattern::parse("out")?.matches(OsStr::new("outer")), None);
        Ok(())
    }

    #[test]
    fn rejected_patterns_never_authorize_anything() {
        let rejected = [
            "*",
            "s*",
            "*build",
            ".*",
            "*-",
            "*build*",
            "a*b",
            "out-?",
            "obj-[ab]",
            "build/debug",
            "build\\debug",
            "packages/*/dist",
            "**/target",
            ".",
            "..",
            "",
        ];
        for pattern in rejected {
            assert!(Pattern::parse(pattern).is_err(), "应拒绝 {pattern:?}");
        }
    }

    #[test]
    fn wildcard_needs_at_least_one_character_and_skips_non_utf8_names() -> Result<(), String> {
        let wild = Pattern::parse("cache-*")?;
        assert_eq!(wild.matches(OsStr::new("cache-")), None);
        assert_eq!(wild.matches(OsStr::new("cache-x")), Some(MatchKind::Wild));
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            let raw = OsStr::from_bytes(b"cache-\xff");
            assert_eq!(wild.matches(raw), None, "非 UTF-8 名称不得匹配");
        }
        Ok(())
    }

    #[test]
    fn anchors_and_markers_must_be_single_exact_names() {
        assert!(validate_file_name("CMakeLists.txt").is_ok());
        assert!(validate_file_name(".noclean").is_ok());
        for bad in ["", ".", "..", "a/b", "a\\b", "*.csproj", "x?"] {
            assert!(validate_file_name(bad).is_err(), "应拒绝 {bad:?}");
        }
    }
}
