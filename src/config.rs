//! 配置文件定位、TOML 解析、完整校验与不可变快照。
//!
//! 任何校验失败都不发布部分配置。显式 `--config` 读取失败不回退默认位置。

use std::collections::BTreeMap;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use serde::Deserialize;

use crate::project;
use crate::rules::{self, Pattern};

pub const DATA_DIR_NAME: &str = "dustoff";
pub const CONFIG_FILE_NAME: &str = "config.toml";
pub const INSTANCE_LOCK_NAME: &str = "dustoff.lock";
pub const LOG_LOCK_NAME: &str = "dustoff-log.lock";
pub const HISTORY_FILE_NAME: &str = "history.jsonl";
pub const DEFAULT_IGNORE_MARKER: &str = ".noclean";
pub const MIN_COOLDOWN: Duration = Duration::from_secs(60);

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("无法确定默认位置: {0}")]
    NoLocation(&'static str),
    #[error("读取配置文件失败 {path}: {source}")]
    Read {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("配置文件语法错误 {path}: {message}")]
    Parse { path: PathBuf, message: String },
    #[error("配置无效 [{field}]: {reason}")]
    Invalid { field: String, reason: String },
}

fn invalid(field: impl Into<String>, reason: impl Into<String>) -> ConfigError {
    ConfigError::Invalid {
        field: field.into(),
        reason: reason.into(),
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawConfig {
    scan_roots: Option<Vec<String>>,
    exclude_paths: Option<Vec<String>>,
    check_interval: Option<String>,
    default_idle_time: Option<String>,
    safety_cooldown: Option<String>,
    ignore_marker: Option<String>,
    logging: Option<RawLogging>,
    type_overrides: Option<BTreeMap<String, String>>,
    custom_rules: Option<Vec<RawRule>>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawLogging {
    log_dir: Option<String>,
    history_file: Option<String>,
    max_log_size_mb: Option<u64>,
    max_log_files: Option<usize>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRule {
    name: Option<String>,
    anchors: Option<Vec<String>>,
    targets: Option<Vec<String>>,
    idle_time: Option<String>,
}

/// 通过校验的自定义规则。
#[derive(Debug, Clone)]
pub struct CustomRule {
    pub name: String,
    pub anchors: Vec<String>,
    pub targets: Vec<Pattern>,
    pub idle: Option<Duration>,
}

/// 本轮有效的不可变配置快照。所有业务路径均已展开为绝对路径并完成词法规范化。
#[derive(Debug, Clone)]
pub struct Snapshot {
    pub config_path: PathBuf,
    pub data_dir: PathBuf,
    pub log_dir: PathBuf,
    pub history_path: PathBuf,
    pub log_max_bytes: u64,
    pub log_max_files: usize,
    pub scan_roots: Vec<PathBuf>,
    pub exclude_paths: Vec<PathBuf>,
    pub default_idle: Duration,
    pub cooldown: Duration,
    pub ignore_marker: String,
    /// 键为内置类型规范键（小写，见 [`project::canonical_key`]）。
    pub type_overrides: BTreeMap<&'static str, Duration>,
    pub custom_rules: Vec<CustomRule>,
}

impl Snapshot {
    pub fn instance_lock_path(&self) -> PathBuf {
        self.data_dir.join(INSTANCE_LOCK_NAME)
    }

    pub fn log_lock_path(&self) -> PathBuf {
        self.log_dir.join(LOG_LOCK_NAME)
    }

    /// 本轮自动保护的运行文件：配置、两把锁、活动日志与轮转日志、历史文件。
    pub fn protected_run_files(&self) -> Vec<PathBuf> {
        let mut files = vec![
            self.config_path.clone(),
            self.instance_lock_path(),
            self.log_lock_path(),
            self.log_dir.join(crate::runlog::LOG_FILE_NAME),
            self.history_path.clone(),
        ];
        for index in 1..=self.log_max_files {
            files.push(
                self.log_dir
                    .join(format!("{}.{index}", crate::runlog::LOG_FILE_NAME)),
            );
        }
        files
    }
}

/// 按平台规则确定默认配置文件位置（不做任何回退）。
pub fn default_config_path(home: Option<&Path>) -> Result<PathBuf, ConfigError> {
    #[cfg(windows)]
    {
        let _ = home;
        match std::env::var_os("APPDATA") {
            Some(dir) if !dir.is_empty() => Ok(PathBuf::from(dir)
                .join(DATA_DIR_NAME)
                .join(CONFIG_FILE_NAME)),
            _ => Err(ConfigError::NoLocation("%APPDATA% 未设置")),
        }
    }
    #[cfg(not(windows))]
    {
        if let Some(dir) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
            let dir = PathBuf::from(dir);
            if !dir.is_absolute() {
                return Err(invalid("XDG_CONFIG_HOME", "必须是绝对路径"));
            }
            return Ok(dir.join(DATA_DIR_NAME).join(CONFIG_FILE_NAME));
        }
        let home = home.ok_or(ConfigError::NoLocation("无法确定当前用户主目录"))?;
        Ok(home
            .join(".config")
            .join(DATA_DIR_NAME)
            .join(CONFIG_FILE_NAME))
    }
}

/// 按平台规则确定默认数据目录（单实例锁所在位置）。
pub fn default_data_dir(home: Option<&Path>) -> Result<PathBuf, ConfigError> {
    #[cfg(windows)]
    {
        let _ = home;
        match std::env::var_os("LOCALAPPDATA") {
            Some(dir) if !dir.is_empty() => Ok(PathBuf::from(dir).join(DATA_DIR_NAME)),
            _ => Err(ConfigError::NoLocation("%LOCALAPPDATA% 未设置")),
        }
    }
    #[cfg(not(windows))]
    {
        let home = home.ok_or(ConfigError::NoLocation("无法确定当前用户主目录"))?;
        Ok(home.join(".local").join("share").join(DATA_DIR_NAME))
    }
}

/// 读取并校验配置。`explicit` 为命令行 `--config`，存在时不回退默认位置。
pub fn load(explicit: Option<&Path>) -> Result<Snapshot, ConfigError> {
    let home = std::env::home_dir();
    let config_path = match explicit {
        Some(path) => std::path::absolute(path).map_err(|source| ConfigError::Read {
            path: path.to_path_buf(),
            source,
        })?,
        None => default_config_path(home.as_deref())?,
    };
    let text = fs::read_to_string(&config_path).map_err(|source| ConfigError::Read {
        path: config_path.clone(),
        source,
    })?;
    let data_dir = default_data_dir(home.as_deref())?;
    parse_snapshot(&text, config_path, home.as_deref(), data_dir)
}

/// 解析并校验配置文本，不访问文件系统。
pub fn parse_snapshot(
    text: &str,
    config_path: PathBuf,
    home: Option<&Path>,
    data_dir: PathBuf,
) -> Result<Snapshot, ConfigError> {
    let raw: RawConfig = toml::from_str(text).map_err(|err| ConfigError::Parse {
        path: config_path.clone(),
        message: err.to_string(),
    })?;

    let scan_roots = validate_scan_roots(raw.scan_roots, home)?;
    let exclude_paths = validate_excludes(raw.exclude_paths.unwrap_or_default(), home)?;
    let check_interval = parse_duration_field(
        "check_interval",
        raw.check_interval.as_deref().unwrap_or("10m"),
    )?;
    if check_interval.is_zero() {
        return Err(invalid("check_interval", "必须为正时长"));
    }
    let default_idle = parse_duration_field(
        "default_idle_time",
        raw.default_idle_time.as_deref().unwrap_or("72h"),
    )?;
    let cooldown = parse_duration_field(
        "safety_cooldown",
        raw.safety_cooldown.as_deref().unwrap_or("10m"),
    )?;
    if cooldown < MIN_COOLDOWN {
        return Err(invalid("safety_cooldown", "不得低于 1m"));
    }
    let ignore_marker = raw
        .ignore_marker
        .unwrap_or_else(|| DEFAULT_IGNORE_MARKER.to_owned());
    rules::validate_file_name(&ignore_marker).map_err(|reason| invalid("ignore_marker", reason))?;

    let type_overrides = validate_overrides(raw.type_overrides.unwrap_or_default())?;
    let custom_rules = validate_rules(raw.custom_rules.unwrap_or_default())?;

    let logging = raw.logging.unwrap_or_default();
    let log_max_bytes_mb = logging.max_log_size_mb.unwrap_or(10);
    if log_max_bytes_mb < 1 {
        return Err(invalid("logging.max_log_size_mb", "必须不小于 1"));
    }
    let log_max_files = logging.max_log_files.unwrap_or(5);
    if log_max_files < 1 {
        return Err(invalid("logging.max_log_files", "必须不小于 1"));
    }
    let log_dir = match non_empty(logging.log_dir) {
        Some(raw_dir) => expand_path("logging.log_dir", &raw_dir, home)?,
        None => data_dir.clone(),
    };
    let history_path = match non_empty(logging.history_file) {
        Some(raw_file) => expand_path("logging.history_file", &raw_file, home)?,
        None => data_dir.join(HISTORY_FILE_NAME),
    };
    if history_path == config_path {
        return Err(invalid(
            "logging.history_file",
            "不得与配置文件指向同一路径",
        ));
    }
    let runtime_names = [
        data_dir.join(INSTANCE_LOCK_NAME),
        log_dir.join(LOG_LOCK_NAME),
    ];
    if runtime_names.contains(&history_path) {
        return Err(invalid(
            "logging.history_file",
            "不得与运行锁文件指向同一路径",
        ));
    }
    if history_path.parent() == Some(log_dir.as_path())
        && history_path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name == crate::runlog::LOG_FILE_NAME || is_rotated_name(name))
    {
        return Err(invalid(
            "logging.history_file",
            "不得与运行日志或其轮转文件冲突",
        ));
    }

    Ok(Snapshot {
        config_path,
        data_dir,
        log_dir,
        history_path,
        log_max_bytes: log_max_bytes_mb * 1024 * 1024,
        log_max_files,
        scan_roots,
        exclude_paths,
        default_idle,
        cooldown,
        ignore_marker,
        type_overrides,
        custom_rules,
    })
}

fn is_rotated_name(name: &str) -> bool {
    name.strip_prefix(crate::runlog::LOG_FILE_NAME)
        .and_then(|rest| rest.strip_prefix('.'))
        .is_some_and(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
}

fn non_empty(value: Option<String>) -> Option<String> {
    value.filter(|v| !v.is_empty())
}

fn parse_duration_field(field: &str, raw: &str) -> Result<Duration, ConfigError> {
    humantime::parse_duration(raw).map_err(|err| invalid(field, format!("时长无效 {raw:?}: {err}")))
}

/// 展开开头独立的 `~` 并要求结果为当前平台绝对路径；返回词法规范化后的路径。
fn expand_path(field: &str, raw: &str, home: Option<&Path>) -> Result<PathBuf, ConfigError> {
    let rest = if raw == "~" {
        Some("")
    } else {
        raw.strip_prefix("~/")
            .or_else(|| cfg!(windows).then(|| raw.strip_prefix("~\\")).flatten())
    };
    let path = match rest {
        Some(rest) => {
            let home = home.ok_or_else(|| invalid(field, "无法确定当前用户主目录"))?;
            if rest.is_empty() {
                home.to_path_buf()
            } else {
                home.join(rest)
            }
        }
        None => {
            if raw.starts_with('~') {
                return Err(invalid(
                    field,
                    "仅支持开头独立的 ~ 分量，不支持其他用户的主目录",
                ));
            }
            PathBuf::from(raw)
        }
    };
    if !path.is_absolute() {
        return Err(invalid(
            field,
            format!("必须是当前平台的绝对路径，或以独立的 ~ 开头: {raw:?}"),
        ));
    }
    Ok(normalize(&path))
}

/// 词法规范化：去掉 `.`，`..` 向上消解，去掉末尾分隔符。不访问文件系统。
pub fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn validate_scan_roots(
    raw: Option<Vec<String>>,
    home: Option<&Path>,
) -> Result<Vec<PathBuf>, ConfigError> {
    let raw = raw.unwrap_or_default();
    if raw.is_empty() {
        return Err(invalid("scan_roots", "必须为非空列表"));
    }
    let home_normal = home.map(normalize);
    let mut roots: Vec<PathBuf> = Vec::with_capacity(raw.len());
    for (index, item) in raw.iter().enumerate() {
        let field = format!("scan_roots[{index}]");
        if item.is_empty() {
            return Err(invalid(field, "不能为空字符串"));
        }
        let path = expand_path(&field, item, home)?;
        if path.parent().is_none() {
            return Err(invalid(field, "禁止将磁盘根目录作为扫描根"));
        }
        if home_normal.as_ref() == Some(&path) {
            return Err(invalid(
                field,
                "禁止将用户主目录本身作为扫描根，请改用具体开发目录",
            ));
        }
        roots.push(path);
    }
    Ok(roots)
}

fn validate_excludes(raw: Vec<String>, home: Option<&Path>) -> Result<Vec<PathBuf>, ConfigError> {
    raw.iter()
        .enumerate()
        .map(|(index, item)| {
            let field = format!("exclude_paths[{index}]");
            if item.is_empty() {
                return Err(invalid(field, "不能为空字符串"));
            }
            expand_path(&field, item, home)
        })
        .collect()
}

fn validate_overrides(
    raw: BTreeMap<String, String>,
) -> Result<BTreeMap<&'static str, Duration>, ConfigError> {
    let mut out = BTreeMap::new();
    for (key, value) in raw {
        let field = format!("type_overrides.{key}");
        let canonical =
            project::canonical_key(&key).ok_or_else(|| invalid(&field, "不是内置项目类型名"))?;
        if out.contains_key(canonical) {
            return Err(invalid(field, "与其他键忽略大小写后重复"));
        }
        let duration = parse_duration_field(&field, &value)?;
        out.insert(canonical, duration);
    }
    Ok(out)
}

fn validate_rules(raw: Vec<RawRule>) -> Result<Vec<CustomRule>, ConfigError> {
    raw.into_iter()
        .enumerate()
        .map(|(index, rule)| {
            let base = format!("custom_rules[{index}]");
            let name = rule
                .name
                .filter(|n| !n.trim().is_empty())
                .ok_or_else(|| invalid(format!("{base}.name"), "必须为非空名称"))?;
            let anchors = rule.anchors.unwrap_or_default();
            if anchors.is_empty() {
                return Err(invalid(format!("{base}.anchors"), "必须为非空列表"));
            }
            for (i, anchor) in anchors.iter().enumerate() {
                rules::validate_file_name(anchor)
                    .map_err(|reason| invalid(format!("{base}.anchors[{i}]"), reason))?;
            }
            let targets_raw = rule.targets.unwrap_or_default();
            if targets_raw.is_empty() {
                return Err(invalid(format!("{base}.targets"), "必须为非空列表"));
            }
            let targets = targets_raw
                .iter()
                .enumerate()
                .map(|(i, target)| {
                    Pattern::parse(target)
                        .map_err(|reason| invalid(format!("{base}.targets[{i}]"), reason))
                })
                .collect::<Result<Vec<_>, _>>()?;
            let idle = rule
                .idle_time
                .map(|raw_idle| parse_duration_field(&format!("{base}.idle_time"), &raw_idle))
                .transpose()?;
            Ok(CustomRule {
                name,
                anchors,
                targets,
                idle,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn home() -> PathBuf {
        PathBuf::from("/sandbox/home/alice")
    }

    fn parse(text: &str) -> Result<Snapshot, ConfigError> {
        parse_snapshot(
            text,
            PathBuf::from("/sandbox/conf/config.toml"),
            Some(&home()),
            PathBuf::from("/sandbox/home/alice/.local/share/dustoff"),
        )
    }

    #[test]
    fn minimal_config_uses_documented_defaults() -> Result<(), ConfigError> {
        let snap = parse("scan_roots = [\"~/Projects\"]")?;
        assert_eq!(snap.scan_roots, vec![home().join("Projects")]);
        assert_eq!(snap.default_idle, Duration::from_secs(72 * 3600));
        assert_eq!(snap.cooldown, Duration::from_secs(600));
        assert_eq!(snap.ignore_marker, ".noclean");
        assert_eq!(snap.log_max_files, 5);
        assert_eq!(snap.log_max_bytes, 10 * 1024 * 1024);
        assert_eq!(
            snap.history_path,
            PathBuf::from("/sandbox/home/alice/.local/share/dustoff/history.jsonl")
        );
        Ok(())
    }

    #[test]
    fn empty_or_missing_scan_roots_are_rejected() {
        assert!(matches!(
            parse("scan_roots = []"),
            Err(ConfigError::Invalid { .. })
        ));
        assert!(matches!(parse(""), Err(ConfigError::Invalid { .. })));
        assert!(matches!(
            parse("scan_roots = [\"\"]"),
            Err(ConfigError::Invalid { .. })
        ));
    }

    #[test]
    fn relative_and_foreign_home_paths_are_rejected() {
        for raw in [
            "scan_roots = [\"Projects\"]",
            "scan_roots = [\"../Projects\"]",
            "scan_roots = [\"~bob/Projects\"]",
        ] {
            assert!(parse(raw).is_err(), "应拒绝 {raw}");
        }
    }

    #[test]
    fn root_and_home_are_forbidden_scan_roots() {
        assert!(parse("scan_roots = [\"/\"]").is_err());
        assert!(parse("scan_roots = [\"~\"]").is_err());
        assert!(parse("scan_roots = [\"/sandbox/home/alice/\"]").is_err());
        assert!(parse("scan_roots = [\"/sandbox/home/alice/./\"]").is_err());
        assert!(parse("scan_roots = [\"/sandbox/home/alice/x/..\"]").is_err());
    }

    #[test]
    fn cooldown_below_one_minute_is_rejected() {
        let text = "scan_roots = [\"/d\"]\nsafety_cooldown = \"59s\"";
        assert!(parse(text).is_err());
    }

    #[test]
    fn zero_check_interval_is_rejected() {
        assert!(parse("scan_roots = [\"/d\"]\ncheck_interval = \"0s\"").is_err());
    }

    #[test]
    fn unknown_fields_are_rejected() {
        assert!(parse("scan_roots = [\"/d\"]\nexclude_path = [\"/x\"]").is_err());
        assert!(parse("scan_roots = [\"/d\"]\n[logging]\nlog_dirr = \"/x\"").is_err());
    }

    #[test]
    fn type_override_keys_fold_case_and_reject_duplicates() -> Result<(), ConfigError> {
        let snap = parse("scan_roots = [\"/d\"]\n[type_overrides]\nCaRgO = \"72h\"")?;
        assert_eq!(
            snap.type_overrides.get("cargo"),
            Some(&Duration::from_secs(72 * 3600))
        );
        assert!(
            parse("scan_roots = [\"/d\"]\n[type_overrides]\nCargo = \"1h\"\ncargo = \"2h\"")
                .is_err()
        );
        assert!(parse("scan_roots = [\"/d\"]\n[type_overrides]\ncarog = \"1h\"").is_err());
        Ok(())
    }

    #[test]
    fn invalid_custom_rules_reject_whole_config() {
        let bad_targets = [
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
        ];
        for target in bad_targets {
            let text = format!(
                "scan_roots = [\"/d\"]\n[[custom_rules]]\nname = \"r\"\nanchors = [\"CMakeLists.txt\"]\ntargets = [\"{target}\"]"
            );
            assert!(parse(&text).is_err(), "应拒绝目标 {target}");
        }
    }

    #[test]
    fn custom_rule_anchor_rules() {
        for anchor in ["", ".", "..", "/abs", "a/b", "*.csproj"] {
            let text = format!(
                "scan_roots = [\"/d\"]\n[[custom_rules]]\nname = \"r\"\nanchors = [\"{anchor}\"]\ntargets = [\"out\"]"
            );
            assert!(parse(&text).is_err(), "应拒绝锚点 {anchor:?}");
        }
        assert!(parse("scan_roots = [\"/d\"]\n[[custom_rules]]\nname = \"r\"\nanchors = []\ntargets = [\"out\"]").is_err());
    }

    #[test]
    fn valid_custom_rule_is_kept_with_optional_idle() -> Result<(), ConfigError> {
        let snap = parse(
            "scan_roots = [\"/d\"]\n[[custom_rules]]\nname = \"cmake-clion\"\nanchors = [\"CMakeLists.txt\"]\ntargets = [\"cmake-build-*\", \"out\"]\nidle_time = \"48h\"",
        )?;
        assert_eq!(snap.custom_rules.len(), 1);
        assert_eq!(snap.custom_rules[0].targets.len(), 2);
        assert_eq!(
            snap.custom_rules[0].idle,
            Some(Duration::from_secs(48 * 3600))
        );
        Ok(())
    }

    #[test]
    fn history_path_conflicting_with_runtime_files_is_rejected() {
        let text = "scan_roots = [\"/d\"]\n[logging]\nhistory_file = \"/sandbox/home/alice/.local/share/dustoff/dustoff.lock\"";
        assert!(parse(text).is_err());
        let text = "scan_roots = [\"/d\"]\n[logging]\nlog_dir = \"/logs\"\nhistory_file = \"/logs/dustoff.log.2\"";
        assert!(parse(text).is_err());
        let text = "scan_roots = [\"/d\"]\n[logging]\nhistory_file = \"/sandbox/conf/config.toml\"";
        assert!(parse(text).is_err());
    }

    #[test]
    fn overflowing_duration_is_rejected() {
        assert!(
            parse("scan_roots = [\"/d\"]\ndefault_idle_time = \"99999999999999999999y\"").is_err()
        );
    }

    #[test]
    fn normalize_resolves_dots_and_trailing_separators() {
        assert_eq!(normalize(Path::new("/a/./b/../c/")), PathBuf::from("/a/c"));
    }
}
