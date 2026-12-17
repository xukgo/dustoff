//! 配置文件定位、TOML 解析、完整校验与不可变快照。
//!
//! 任何校验失败都不发布部分配置。显式 `--config` 读取失败不回退默认位置。

use std::collections::BTreeMap;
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
    #[error("初始化配置失败 {path}: {source}")]
    Write {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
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
    output: Option<String>,
    log_dir: Option<String>,
    history_file: Option<String>,
    max_log_size_mb: Option<u64>,
    max_log_files: Option<usize>,
}

/// 预演诊断日志的输出位置。真实清理始终要求 file，以保留同步审计日志。
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum LogOutput {
    #[default]
    File,
    Stdout,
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
    pub log_output: LogOutput,
    pub history_path: PathBuf,
    pub log_max_bytes: u64,
    /// 保留的已登记轮转文件数量（至少为 1）。
    pub log_max_files: usize,
    pub scan_roots: Vec<PathBuf>,
    pub exclude_paths: Vec<PathBuf>,
    pub check_interval: Duration,
    pub default_idle: Duration,
    pub cooldown: Duration,
    /// 生效的豁免标记名称：默认 `.noclean` 始终有效，自定义名称仅增加一个。
    pub ignore_markers: Vec<String>,
    /// 键为内置类型规范键（小写，见 [`project::canonical_key`]）。
    pub type_overrides: BTreeMap<&'static str, Duration>,
    pub custom_rules: Vec<CustomRule>,
    /// 通过本轮校验的配置原文完整字节，供 daemon 首次修改前逐字节复核。
    pub raw_bytes: Vec<u8>,
}

impl Snapshot {
    pub fn instance_lock_path(&self) -> PathBuf {
        self.data_dir.join(INSTANCE_LOCK_NAME)
    }

    pub fn log_lock_path(&self) -> PathBuf {
        self.log_dir.join(LOG_LOCK_NAME)
    }

    /// 本轮自动保护的运行文件（固定清单）。轮转文件由调用方按目录内容补充，不在此枚举。
    pub fn protected_run_files(&self) -> Vec<PathBuf> {
        vec![
            self.config_path.clone(),
            self.instance_lock_path(),
            self.log_lock_path(),
            self.log_dir.join(crate::runlog::LOG_FILE_NAME),
            self.log_dir.join(crate::manifest::FILE_NAME),
            self.log_dir.join(crate::manifest::TMP_NAME),
            self.history_path.clone(),
        ]
    }

    /// 活动日志不得与之共享对象的既有运行文件（配置、历史、两把锁）。
    pub fn reserved_non_log_files(&self) -> Vec<PathBuf> {
        vec![
            self.config_path.clone(),
            self.history_path.clone(),
            self.instance_lock_path(),
            self.log_lock_path(),
        ]
    }

    /// 名称是否为生效的豁免标记。
    /// 核验运行文件之间没有相互冲突（修复 L-02）。须在创建任何锁或日志文件之前调用。
    ///
    /// 每个路径同时取两类键：「父目录位置 + 末端名称」与「已存在对象身份（跟随链接后）」，
    /// 因此经别名到达的日志目录与其中的运行文件仍能与历史路径等对照。
    /// 配置、历史文件与单实例锁位于日志目录内且使用运行日志文件名（含未来轮转编号）时同样冲突。
    /// 无法核实的位置（悬空链接、无法读取）视为冲突，拒绝预演。
    pub fn check_run_file_conflicts(&self) -> Result<(), String> {
        let log_dir_loc = dir_location(&self.log_dir)?;
        let files: [(&str, PathBuf, bool); 8] = [
            ("配置文件", self.config_path.clone(), false),
            ("历史文件", self.history_path.clone(), false),
            ("单实例锁", self.instance_lock_path(), false),
            ("日志目录", self.log_dir.clone(), true),
            ("日志目录锁", self.log_lock_path(), true),
            (
                "活动日志",
                self.log_dir.join(crate::runlog::LOG_FILE_NAME),
                true,
            ),
            (
                "日志清单",
                self.log_dir.join(crate::manifest::FILE_NAME),
                true,
            ),
            (
                "日志清单临时文件",
                self.log_dir.join(crate::manifest::TMP_NAME),
                true,
            ),
        ];
        let mut seen: Vec<(&str, std::collections::HashSet<RunKey>)> = Vec::new();
        for (label, path, managed) in files {
            let keys = run_keys(&path)?;
            // 非日志文件（含其末端链接逐跳指向的位置）落在日志目录内且使用运行日志文件名，
            // 无论该编号是否已登记、是否已存在，都与现有或未来的轮转文件冲突。
            let in_log_dir_with_run_name = |key: &RunKey| match key {
                RunKey::Entry(loc, name) => {
                    *loc == log_dir_loc
                        && name.to_str().is_some_and(crate::runlog::is_run_file_name)
                }
                RunKey::Object(_) => false,
            };
            if !managed && keys.iter().any(in_log_dir_with_run_name) {
                return Err(format!(
                    "{label} {} 与运行日志或其轮转文件冲突",
                    crate::display::show_path(&path)
                ));
            }
            for (other, other_keys) in &seen {
                if keys.intersection(other_keys).next().is_some() {
                    return Err(format!(
                        "{label} {} 与{other}指向同一对象或位置",
                        crate::display::show_path(&path)
                    ));
                }
            }
            seen.push((label, keys));
        }
        Ok(())
    }

    pub fn is_marker_name(&self, name: &std::ffi::OsStr) -> bool {
        self.ignore_markers
            .iter()
            .any(|marker| name == std::ffi::OsStr::new(marker))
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

/// 解析并固定配置路径（`explicit` 相对路径以启动工作目录解析，不回退默认位置）。
pub fn resolve_config_path(explicit: Option<&Path>) -> Result<PathBuf, ConfigError> {
    let home = std::env::home_dir();
    config_path(explicit, home.as_deref())
}

/// 读取并校验已固定路径的配置（供 daemon 首次与唤醒重载使用）。
pub fn load_fixed(config_path: &Path) -> Result<Snapshot, ConfigError> {
    let home = std::env::home_dir();
    let bytes = read_raw_bytes(config_path).map_err(|source| ConfigError::Read {
        path: config_path.to_path_buf(),
        source,
    })?;
    let text = String::from_utf8(bytes).map_err(|err| ConfigError::Read {
        path: config_path.to_path_buf(),
        source: std::io::Error::new(std::io::ErrorKind::InvalidData, err),
    })?;
    let data_dir = default_data_dir(home.as_deref())?;
    parse_snapshot(&text, config_path.to_path_buf(), home.as_deref(), data_dir)
}

/// 读取并校验配置。`explicit` 为命令行 `--config`，存在时不回退默认位置。
pub fn load(explicit: Option<&Path>) -> Result<Snapshot, ConfigError> {
    let config_path = resolve_config_path(explicit)?;
    load_fixed(&config_path)
}

fn config_path(explicit: Option<&Path>, home: Option<&Path>) -> Result<PathBuf, ConfigError> {
    Ok(match explicit {
        Some(path) if path.as_os_str().is_empty() => {
            return Err(invalid("config", "配置路径不能为空"));
        }
        Some(path) => std::path::absolute(path).map_err(|source| ConfigError::Read {
            path: path.to_path_buf(),
            source,
        })?,
        None => default_config_path(home)?,
    })
}

/// 初始化不读取旧配置，也不查找用户项目。
pub fn init(explicit: Option<&Path>, force: bool) -> Result<PathBuf, ConfigError> {
    use crate::platform::checked_file;
    use std::io::Write;
    let path = config_path(explicit, std::env::home_dir().as_deref())?;
    let example = if cfg!(windows) {
        "D:/Code"
    } else {
        "~/Projects"
    };
    let template = include_str!("config-template.toml").replace("@PROJECTS@", example);
    let write = || -> std::io::Result<()> {
        let mut file = checked_file::writer(&path, force, false)?;
        checked_file::verify(&path, &file, true)?;
        file.set_len(0)?;
        file.write_all(template.as_bytes())?;
        file.flush()
    };
    write().map_err(|source| ConfigError::Write {
        path: path.clone(),
        source,
    })?;
    Ok(path)
}

/// 读取配置完整原始字节。非普通文件（如 FIFO）直接拒绝，不阻塞。
pub fn read_raw_bytes(path: &Path) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    let mut file = crate::platform::open_regular_read(path)?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok(bytes)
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
    let mut ignore_markers = vec![DEFAULT_IGNORE_MARKER.to_owned()];
    if let Some(custom) = raw.ignore_marker {
        rules::validate_file_name(&custom).map_err(|reason| invalid("ignore_marker", reason))?;
        if custom != DEFAULT_IGNORE_MARKER {
            ignore_markers.push(custom);
        }
    }

    let type_overrides = validate_overrides(raw.type_overrides.unwrap_or_default())?;
    let custom_rules = validate_rules(raw.custom_rules.unwrap_or_default())?;

    let logging = raw.logging.unwrap_or_default();
    let log_output = match logging.output.as_deref().unwrap_or("file") {
        "file" => LogOutput::File,
        "stdout" => LogOutput::Stdout,
        value => {
            return Err(invalid(
                "logging.output",
                format!("必须是 file 或 stdout，当前为 {value:?}"),
            ));
        }
    };
    let log_max_bytes_mb = logging.max_log_size_mb.unwrap_or(10);
    if log_max_bytes_mb < 1 {
        return Err(invalid("logging.max_log_size_mb", "必须不小于 1"));
    }
    let log_max_bytes = log_max_bytes_mb
        .checked_mul(1024 * 1024)
        .ok_or_else(|| invalid("logging.max_log_size_mb", "换算为字节后超出可表示范围"))?;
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
    if history_path.parent() == Some(log_dir.as_path()) && is_log_file_name(&history_path) {
        return Err(invalid(
            "logging.history_file",
            "不得与运行日志或其轮转文件冲突",
        ));
    }
    if config_path.parent() == Some(log_dir.as_path()) && is_log_file_name(&config_path) {
        return Err(invalid(
            "config",
            "配置文件不得位于运行日志目录并使用运行日志文件名，仅管理已确认的 Dustoff 日志文件",
        ));
    }

    Ok(Snapshot {
        config_path,
        data_dir,
        log_dir,
        log_output,
        history_path,
        log_max_bytes,
        log_max_files,
        scan_roots,
        exclude_paths,
        check_interval,
        default_idle,
        cooldown,
        ignore_markers,
        type_overrides,
        custom_rules,
        raw_bytes: text.as_bytes().to_vec(),
    })
}

/// 运行文件的位置：已存在目录按对象身份；缺失时为最深已存在祖先的身份加剩余分量。
#[derive(PartialEq, Eq, Hash)]
enum RunLoc {
    Object(crate::platform::FileIdentity),
    Pending(crate::platform::FileIdentity, Vec<std::ffi::OsString>),
}

/// 运行文件的冲突键：所在位置与末端名称，或已存在对象本身的身份。
#[derive(PartialEq, Eq, Hash)]
enum RunKey {
    Object(crate::platform::FileIdentity),
    Entry(RunLoc, std::ffi::OsString),
}

fn dir_location(dir: &Path) -> Result<RunLoc, String> {
    let mut missing = Vec::new();
    let mut current = dir;
    loop {
        match crate::platform::identity_resolved(current) {
            Ok(id) => {
                missing.reverse();
                return Ok(if missing.is_empty() {
                    RunLoc::Object(id)
                } else {
                    RunLoc::Pending(id, missing)
                });
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                let dangling = crate::platform::symlink_meta_opt(current)
                    .map_err(|err| {
                        format!("无法核验 {}: {err}", crate::display::show_path(current))
                    })?
                    .is_some();
                if dangling {
                    return Err(format!(
                        "{} 为悬空符号链接，无法核实位置",
                        crate::display::show_path(current)
                    ));
                }
                let (Some(name), Some(parent)) = (current.file_name(), current.parent()) else {
                    return Err(format!(
                        "{} 无法核验位置",
                        crate::display::show_path(current)
                    ));
                };
                missing.push(fold_name(name));
                current = parent;
            }
            Err(err) => {
                return Err(format!(
                    "无法核验 {}: {err}",
                    crate::display::show_path(current)
                ));
            }
        }
    }
}

fn location_of(path: &Path) -> Result<(RunLoc, std::ffi::OsString), String> {
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
        return Err(format!(
            "{} 没有可核验的末端名称",
            crate::display::show_path(path)
        ));
    };
    Ok((dir_location(parent)?, fold_name(name)))
}

/// 末端符号链接最多解析的跳数，超过即无法核实（fail-closed）。
const MAX_LEAF_HOPS: usize = 40;

/// 路径的冲突键：路径本身及其末端符号链接逐跳所指位置的「父目录位置 + 名称」，
/// 以及最终所指已存在对象的身份。末端链接不增加目标的链接数，因此必须按链接所指位置比较。
/// 不枚举轮转编号：运行日志文件名模式在 [`Snapshot::check_run_file_conflicts`] 中按位置整体判定。
fn run_keys(path: &Path) -> Result<std::collections::HashSet<RunKey>, String> {
    let shown = |path: &Path| crate::display::show_path(path);
    let mut keys = std::collections::HashSet::new();
    let mut current = path.to_path_buf();
    for _ in 0..MAX_LEAF_HOPS {
        let (parent, name) = location_of(&current)?;
        keys.insert(RunKey::Entry(parent, name));
        let is_link = crate::platform::symlink_meta_opt(&current)
            .map_err(|err| format!("无法核验 {}: {err}", shown(&current)))?
            .is_some_and(|meta| meta.file_type().is_symlink());
        if !is_link {
            return finish_keys(path, keys);
        }
        let target = std::fs::read_link(&current)
            .map_err(|err| format!("无法读取链接 {}: {err}", shown(&current)))?;
        current = match (target.is_absolute(), current.parent()) {
            (true, _) => target,
            (false, Some(parent)) => parent.join(target),
            (false, None) => return Err(format!("{} 无法解析链接位置", shown(&current))),
        };
    }
    Err(format!("{} 的符号链接层级过深，无法核实位置", shown(path)))
}

/// 补充最终所指已存在对象的身份；悬空链接无法核实，按冲突处理。
fn finish_keys(
    path: &Path,
    mut keys: std::collections::HashSet<RunKey>,
) -> Result<std::collections::HashSet<RunKey>, String> {
    match crate::platform::identity_resolved(path) {
        Ok(id) => {
            keys.insert(RunKey::Object(id));
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            let dangling = crate::platform::symlink_meta_opt(path)
                .map_err(|err| format!("无法核验 {}: {err}", crate::display::show_path(path)))?
                .is_some();
            if dangling {
                return Err(format!(
                    "{} 为悬空符号链接，无法核实位置",
                    crate::display::show_path(path)
                ));
            }
        }
        Err(err) => {
            return Err(format!(
                "无法核验 {}: {err}",
                crate::display::show_path(path)
            ));
        }
    }
    Ok(keys)
}

/// 名称比较键：Windows 文件名不区分大小写，折叠为小写后比较；其他平台精确比较。
fn fold_name(name: &std::ffi::OsStr) -> std::ffi::OsString {
    fold_name_with(name, cfg!(windows))
}

fn fold_name_with(name: &std::ffi::OsStr, case_insensitive: bool) -> std::ffi::OsString {
    if case_insensitive {
        std::ffi::OsString::from(name.to_string_lossy().to_lowercase())
    } else {
        name.to_os_string()
    }
}

/// 路径名是否为运行日志文件名（`dustoff.log` 或 `dustoff.log.<N>`）。
fn is_log_file_name(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(crate::runlog::is_run_file_name)
}

fn non_empty(value: Option<String>) -> Option<String> {
    value.filter(|v| !v.is_empty())
}

fn parse_duration_field(field: &str, raw: &str) -> Result<Duration, ConfigError> {
    humantime::parse_duration(raw).map_err(|err| invalid(field, format!("时长无效 {raw:?}: {err}")))
}

/// 展开开头独立的 `~` 并要求结果为当前平台绝对路径；返回词法规范化后的路径。
fn expand_path(field: &str, raw: &str, home: Option<&Path>) -> Result<PathBuf, ConfigError> {
    // `..` 与符号链接组合时词法消解会改变内核语义，因此业务路径直接拒绝。
    if raw.split(['/', '\\']).any(|segment| segment == "..") {
        return Err(invalid(field, "不支持 .. 分量，请写出规范的绝对路径"));
    }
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
        PathBuf::from(if cfg!(windows) {
            "C:/sandbox/home/alice"
        } else {
            "/sandbox/home/alice"
        })
    }

    fn parse(text: &str) -> Result<Snapshot, ConfigError> {
        parse_snapshot(
            text,
            home().join("conf/config.toml"),
            Some(&home()),
            home().join(".local/share/dustoff"),
        )
    }

    #[test]
    fn minimal_config_uses_documented_defaults() -> Result<(), ConfigError> {
        let snap = parse("scan_roots = [\"~/Projects\"]")?;
        assert_eq!(snap.scan_roots, vec![home().join("Projects")]);
        assert_eq!(snap.default_idle, Duration::from_secs(72 * 3600));
        assert_eq!(snap.cooldown, Duration::from_secs(600));
        assert_eq!(snap.ignore_markers, vec![".noclean".to_owned()]);
        assert_eq!(snap.log_max_bytes, 10 * 1024 * 1024);
        assert_eq!(snap.log_output, LogOutput::File);
        assert_eq!(
            snap.history_path,
            home().join(".local/share/dustoff/history.jsonl")
        );
        Ok(())
    }

    #[test]
    fn logging_output_accepts_file_or_stdout_only() -> Result<(), ConfigError> {
        assert_eq!(
            parse(
                r#"scan_roots = ["~/d"]
[logging]
output = "stdout""#
            )?
            .log_output,
            LogOutput::Stdout
        );
        assert_eq!(
            parse(
                r#"scan_roots = ["~/d"]
[logging]
output = "file""#
            )?
            .log_output,
            LogOutput::File
        );
        assert!(
            parse(
                r#"scan_roots = ["~/d"]
[logging]
output = "stderr""#
            )
            .is_err()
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
        if cfg!(windows) {
            assert!(parse(r#"scan_roots = ["C:/"]"#).is_err());
        }
        let home = home().display().to_string();
        for suffix in ["/", "/./", "/x/.."] {
            assert!(parse(&format!(r#"scan_roots = ["{home}{suffix}"]"#)).is_err());
        }
    }

    #[test]
    fn cooldown_below_one_minute_is_rejected() {
        let text = "scan_roots = [\"~/d\"]\nsafety_cooldown = \"59s\"";
        assert!(parse(text).is_err());
    }

    #[test]
    fn zero_check_interval_is_rejected() {
        assert!(parse("scan_roots = [\"~/d\"]\ncheck_interval = \"0s\"").is_err());
    }

    #[test]
    fn unknown_fields_are_rejected() {
        assert!(parse("scan_roots = [\"~/d\"]\nexclude_path = [\"/x\"]").is_err());
        assert!(parse("scan_roots = [\"~/d\"]\n[logging]\nlog_dirr = \"/x\"").is_err());
    }

    #[test]
    fn type_override_keys_fold_case_and_reject_duplicates() -> Result<(), ConfigError> {
        let snap = parse("scan_roots = [\"~/d\"]\n[type_overrides]\nCaRgO = \"72h\"")?;
        assert_eq!(
            snap.type_overrides.get("cargo"),
            Some(&Duration::from_secs(72 * 3600))
        );
        assert!(
            parse("scan_roots = [\"~/d\"]\n[type_overrides]\nCargo = \"1h\"\ncargo = \"2h\"")
                .is_err()
        );
        assert!(parse("scan_roots = [\"~/d\"]\n[type_overrides]\ncarog = \"1h\"").is_err());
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
                "scan_roots = [\"~/d\"]\n[[custom_rules]]\nname = \"r\"\nanchors = [\"CMakeLists.txt\"]\ntargets = [\"{target}\"]"
            );
            assert!(parse(&text).is_err(), "应拒绝目标 {target}");
        }
    }

    #[test]
    fn custom_rule_anchor_rules() {
        for anchor in ["", ".", "..", "/abs", "a/b", "*.csproj"] {
            let text = format!(
                "scan_roots = [\"~/d\"]\n[[custom_rules]]\nname = \"r\"\nanchors = [\"{anchor}\"]\ntargets = [\"out\"]"
            );
            assert!(parse(&text).is_err(), "应拒绝锚点 {anchor:?}");
        }
        assert!(parse("scan_roots = [\"~/d\"]\n[[custom_rules]]\nname = \"r\"\nanchors = []\ntargets = [\"out\"]").is_err());
    }

    #[test]
    fn valid_custom_rule_is_kept_with_optional_idle() -> Result<(), ConfigError> {
        let snap = parse(
            "scan_roots = [\"~/d\"]\n[[custom_rules]]\nname = \"cmake-clion\"\nanchors = [\"CMakeLists.txt\"]\ntargets = [\"cmake-build-*\", \"out\"]\nidle_time = \"48h\"",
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
        let text = "scan_roots = [\"~/d\"]\n[logging]\nhistory_file = \"~/.local/share/dustoff/dustoff.lock\"";
        assert!(parse(text).is_err());
        let text = "scan_roots = [\"~/d\"]\n[logging]\nlog_dir = \"~/logs\"\nhistory_file = \"~/logs/dustoff.log.2\"";
        assert!(parse(text).is_err());
        let text = "scan_roots = [\"~/d\"]\n[logging]\nhistory_file = \"~/conf/config.toml\"";
        assert!(parse(text).is_err());
    }

    #[test]
    fn max_log_files_defaults_to_five_and_must_be_at_least_one() {
        let count = |text: &str| parse(text).map(|snap| snap.log_max_files).ok();
        assert_eq!(count("scan_roots = [\"~/d\"]"), Some(5));
        assert_eq!(
            count("scan_roots = [\"~/d\"]\n[logging]\nmax_log_files = 1"),
            Some(1)
        );
        assert_eq!(
            count("scan_roots = [\"~/d\"]\n[logging]\nmax_log_files = 0"),
            None
        );
        assert_eq!(
            count("scan_roots = [\"~/d\"]\n[logging]\nmax_log_files = -1"),
            None
        );
    }

    #[test]
    fn max_log_files_range_is_exactly_the_usize_range() {
        let with =
            |value: String| format!("scan_roots = [\"~/d\"]\n[logging]\nmax_log_files = {value}");
        let count = |text: String| parse(&text).map(|snap| snap.log_max_files).ok();
        assert_eq!(count(with(usize::MAX.to_string())), Some(usize::MAX));
        assert_eq!(count(with((usize::MAX as u128 + 1).to_string())), None);
    }

    #[test]
    fn history_named_like_manifest_or_its_temp_is_rejected() {
        let text = "scan_roots = [\"~/d\"]\n[logging]\nlog_dir = \"~/logs\"\nhistory_file = \"~/logs/dustoff-log-manifest.json\"";
        assert!(parse(text).is_err(), "历史文件不得与清单同名");
        let text = "scan_roots = [\"~/d\"]\n[logging]\nlog_dir = \"~/logs\"\nhistory_file = \"~/logs/dustoff-log-manifest.json.tmp\"";
        assert!(parse(text).is_err(), "历史文件不得与清单临时文件同名");
    }

    #[test]
    fn overflowing_duration_is_rejected() {
        assert!(
            parse("scan_roots = [\"~/d\"]\ndefault_idle_time = \"99999999999999999999y\"").is_err()
        );
    }

    #[test]
    fn normalize_resolves_dots_and_trailing_separators() {
        assert_eq!(normalize(Path::new("/a/./b/../c/")), PathBuf::from("/a/c"));
    }

    #[cfg(unix)]
    #[test]
    fn config_leaf_link_to_a_run_log_object_is_a_conflict() -> Result<(), Box<dyn std::error::Error>>
    {
        let dir = tempfile::tempdir()?;
        let logs = dir.path().join("logs");
        std::fs::create_dir_all(&logs)?;
        std::fs::write(logs.join("dustoff.log.1"), b"x")?;
        let config = dir.path().join("config.toml");
        std::os::unix::fs::symlink(logs.join("dustoff.log.1"), &config)?;
        let text = format!(
            "scan_roots = [\"/d\"]\n[logging]\nlog_dir = \"{}\"",
            logs.display()
        );
        let snap = parse_snapshot(&text, config, Some(&home()), dir.path().join("data"))?;
        let reason = snap.check_run_file_conflicts().err().unwrap_or_default();
        assert!(reason.contains("冲突"), "{reason}");
        Ok(())
    }

    #[test]
    fn windows_names_compare_case_insensitively_and_unix_names_exactly() {
        let upper = std::ffi::OsStr::new("DUSTOFF.LOG.1");
        assert_eq!(
            fold_name_with(upper, true),
            std::ffi::OsString::from("dustoff.log.1")
        );
        assert_eq!(
            fold_name_with(upper, false),
            std::ffi::OsString::from("DUSTOFF.LOG.1")
        );
    }

    #[test]
    fn check_interval_and_raw_bytes_are_preserved_in_snapshot()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let cfg = dir.path().join("cfg.toml");
        let sample = if cfg!(windows) { "D:/d" } else { "/d" };
        let body =
            format!("scan_roots = [\"{sample}\"]\ncheck_interval = \"30m\"\n# keep comment\n");
        std::fs::write(&cfg, &body)?;
        let snap = load_fixed(&cfg)?;
        assert_eq!(snap.check_interval, Duration::from_secs(30 * 60));
        assert_eq!(snap.raw_bytes, body.as_bytes());
        Ok(())
    }
}
