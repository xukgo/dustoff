//! 运行日志：标准库同步写入、按大小轮转、限制保留数量。
//!
//! 事件先完整格式化再整条写入；写入前核验活动文件仍是单链接普通文件且路径仍指向所持
//! 对象。写入或轮转失败被记录为可查询的故障状态，编排层据此决定是否继续。
//! 日志失败不得被解释为审计成功，也不得用控制台输出替代文件日志。

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::SystemTime;

use tracing_subscriber::Layer;
use tracing_subscriber::filter::LevelFilter;
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

use crate::platform;

pub const LOG_FILE_NAME: &str = "dustoff.log";

#[derive(Debug, thiserror::Error)]
pub enum LogError {
    #[error("运行日志 {path} 操作失败: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("运行日志 {path} 不安全，拒绝写入或轮转: {reason}")]
    Unsafe { path: PathBuf, reason: String },
}

#[derive(Debug)]
struct Sink {
    dir: PathBuf,
    active: PathBuf,
    max_bytes: u64,
    max_files: usize,
    file: Option<File>,
    failure: Option<String>,
}

/// 运行日志句柄。克隆共享同一个写入端。
#[derive(Debug, Clone)]
pub struct RunLog {
    sink: Arc<Mutex<Sink>>,
}

impl RunLog {
    /// 在 `dir` 下打开活动日志（不截断）。失败时调用方应按“日志不可用”处理。
    pub fn open(dir: &Path, max_bytes: u64, max_files: usize) -> Result<Self, LogError> {
        fs::create_dir_all(dir).map_err(|source| LogError::Io {
            path: dir.to_path_buf(),
            source,
        })?;
        let mut sink = Sink {
            dir: dir.to_path_buf(),
            active: dir.join(LOG_FILE_NAME),
            max_bytes,
            max_files,
            file: None,
            failure: None,
        };
        sink.open_active()?;
        Ok(Self {
            sink: Arc::new(Mutex::new(sink)),
        })
    }

    /// 返回首次记录的故障（粘性）；`None` 表示至今无写入故障。
    pub fn failure(&self) -> Option<String> {
        self.with_sink(|sink| Ok::<_, LogError>(sink.failure.clone()))
            .ok()
            .flatten()
    }

    fn make_writer(&self) -> EventWriter {
        EventWriter {
            sink: Arc::clone(&self.sink),
            buf: Vec::new(),
        }
    }

    fn with_sink<T>(
        &self,
        f: impl FnOnce(&mut Sink) -> Result<T, LogError>,
    ) -> Result<T, LogError> {
        let mut guard = self.sink.lock().unwrap_or_else(PoisonError::into_inner);
        f(&mut guard)
    }
}

impl Sink {
    fn open_active(&mut self) -> Result<(), LogError> {
        let mut options = OpenOptions::new();
        options.append(true).create(true);
        let file =
            platform::open_no_follow(&self.active, options).map_err(|source| LogError::Io {
                path: self.active.clone(),
                source,
            })?;
        verify_single_link_file(&self.active, &file)?;
        self.file = Some(file);
        Ok(())
    }

    /// 核验活动文件仍指向所持对象，然后整条写入。
    fn write_text(&mut self, text: &str) -> Result<(), LogError> {
        let result = self.write_text_inner(text);
        if let Err(err) = &result
            && self.failure.is_none()
        {
            self.failure = Some(err.to_string());
        }
        result
    }

    fn write_text_inner(&mut self, text: &str) -> Result<(), LogError> {
        let timestamp = humantime::format_rfc3339_seconds(SystemTime::now()).to_string();
        let line = fit_line(&timestamp, text, self.max_bytes);
        if self.file.is_none() {
            self.open_active()?;
        }
        let file_len = {
            let Some(file) = self.file.as_ref() else {
                return Err(LogError::Unsafe {
                    path: self.active.clone(),
                    reason: "活动日志句柄不可用".into(),
                });
            };
            verify_single_link_file(&self.active, file)?;
            file.metadata()
                .map_err(|source| LogError::Io {
                    path: self.active.clone(),
                    source,
                })?
                .len()
        };
        if file_len > 0 && file_len + line.len() as u64 > self.max_bytes {
            self.file = None;
            self.rotate()?;
            self.open_active()?;
        }
        let Some(file) = self.file.as_mut() else {
            return Err(LogError::Unsafe {
                path: self.active.clone(),
                reason: "活动日志句柄不可用".into(),
            });
        };
        file.write_all(line.as_bytes())
            .map_err(|source| LogError::Io {
                path: self.active.clone(),
                source,
            })
    }

    /// 轮转：删除超出保留数量的旧文件，逐个后移，再把活动文件改名为 `.1`。
    /// 所有被改动的对象先核验为单链接普通文件，否则拒绝轮转。
    fn rotate(&mut self) -> Result<(), LogError> {
        let mut rotated: Vec<(usize, PathBuf)> = Vec::new();
        let entries = fs::read_dir(&self.dir).map_err(|source| LogError::Io {
            path: self.dir.clone(),
            source,
        })?;
        for entry in entries {
            let entry = entry.map_err(|source| LogError::Io {
                path: self.dir.clone(),
                source,
            })?;
            let name = entry.file_name();
            if let Some(index) = rotated_index(&name.to_string_lossy()) {
                rotated.push((index, entry.path()));
            }
        }
        rotated.sort_by_key(|(index, _)| *index);

        for (index, path) in &rotated {
            if *index >= self.max_files {
                verify_removable(path)?;
                fs::remove_file(path).map_err(|source| LogError::Io {
                    path: path.clone(),
                    source,
                })?;
            }
        }
        for index in (1..self.max_files).rev() {
            let from = self.dir.join(format!("{LOG_FILE_NAME}.{index}"));
            if platform::symlink_meta_opt(&from)
                .map_err(|source| LogError::Io {
                    path: from.clone(),
                    source,
                })?
                .is_some()
            {
                verify_removable(&from)?;
                fs::rename(
                    &from,
                    self.dir.join(format!("{LOG_FILE_NAME}.{}", index + 1)),
                )
                .map_err(|source| LogError::Io {
                    path: from.clone(),
                    source,
                })?;
            }
        }
        if platform::symlink_meta_opt(&self.active)
            .map_err(|source| LogError::Io {
                path: self.active.clone(),
                source,
            })?
            .is_some()
        {
            verify_removable(&self.active)?;
            fs::rename(&self.active, self.dir.join(format!("{LOG_FILE_NAME}.1"))).map_err(
                |source| LogError::Io {
                    path: self.active.clone(),
                    source,
                },
            )?;
        }
        Ok(())
    }
}

/// 活动文件必须是普通文件、单链接，且路径仍指向所持句柄对应的对象。
fn verify_single_link_file(path: &Path, file: &File) -> Result<(), LogError> {
    let opened = file.metadata().map_err(|source| LogError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    if !opened.is_file() {
        return Err(LogError::Unsafe {
            path: path.to_path_buf(),
            reason: "不是普通文件".into(),
        });
    }
    let links = platform::link_count(&opened).map_err(|err| LogError::Unsafe {
        path: path.to_path_buf(),
        reason: err.to_string(),
    })?;
    if links != 1 {
        return Err(LogError::Unsafe {
            path: path.to_path_buf(),
            reason: format!("硬链接数为 {links}，要求恰为 1"),
        });
    }
    let opened_id = platform::identity(&opened).map_err(|err| LogError::Unsafe {
        path: path.to_path_buf(),
        reason: err.to_string(),
    })?;
    let current = platform::symlink_meta_opt(path).map_err(|source| LogError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    match current {
        Some(meta) if !meta.file_type().is_symlink() => {
            let current_id = platform::identity(&meta).map_err(|err| LogError::Unsafe {
                path: path.to_path_buf(),
                reason: err.to_string(),
            })?;
            if current_id == opened_id {
                Ok(())
            } else {
                Err(LogError::Unsafe {
                    path: path.to_path_buf(),
                    reason: "路径已指向其他对象".into(),
                })
            }
        }
        _ => Err(LogError::Unsafe {
            path: path.to_path_buf(),
            reason: "路径不再指向普通文件".into(),
        }),
    }
}

/// 待删除或改名的轮转文件必须是普通、单链接对象。
fn verify_removable(path: &Path) -> Result<(), LogError> {
    let meta = platform::symlink_meta_opt(path)
        .map_err(|source| LogError::Io {
            path: path.to_path_buf(),
            source,
        })?
        .ok_or_else(|| LogError::Unsafe {
            path: path.to_path_buf(),
            reason: "轮转对象已消失".into(),
        })?;
    if !meta.is_file() {
        return Err(LogError::Unsafe {
            path: path.to_path_buf(),
            reason: "轮转对象不是普通文件（可能是链接）".into(),
        });
    }
    let links = platform::link_count(&meta).map_err(|err| LogError::Unsafe {
        path: path.to_path_buf(),
        reason: err.to_string(),
    })?;
    if links != 1 {
        return Err(LogError::Unsafe {
            path: path.to_path_buf(),
            reason: format!("轮转对象硬链接数为 {links}"),
        });
    }
    Ok(())
}

/// 解析 `dustoff.log.<N>`（N ≥ 1）。
fn rotated_index(name: &str) -> Option<usize> {
    let suffix = name.strip_prefix(LOG_FILE_NAME)?.strip_prefix('.')?;
    if suffix.is_empty() || !suffix.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let index: usize = suffix.parse().ok()?;
    (index >= 1).then_some(index)
}

/// 生成一条完整日志行（含换行）。超过单文件上限时在字符边界截断正文并标注。
fn fit_line(timestamp: &str, text: &str, max_bytes: u64) -> String {
    let text = text.trim_end_matches(['\n', '\r']);
    let line = format!("{timestamp} {text}\n");
    let max = usize::try_from(max_bytes).unwrap_or(usize::MAX);
    if line.len() <= max {
        return line;
    }
    let marker = format!("{timestamp} [truncated] ");
    let budget = max.saturating_sub(marker.len() + 1);
    let mut cut = budget.min(text.len());
    while !text.is_char_boundary(cut) {
        cut -= 1;
    }
    format!("{marker}{}\n", &text[..cut])
}

/// `tracing` 的事件写入器：缓冲单个事件，Drop 时整条提交。
pub struct EventWriter {
    sink: Arc<Mutex<Sink>>,
    buf: Vec<u8>,
}

impl Write for EventWriter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.buf.extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Drop for EventWriter {
    fn drop(&mut self) {
        if self.buf.is_empty() {
            return;
        }
        let text = String::from_utf8_lossy(&self.buf).into_owned();
        let mut sink = self.sink.lock().unwrap_or_else(PoisonError::into_inner);
        // 失败已在 Sink 内记录为粘性故障，编排层通过 `RunLog::failure` 读取。
        let _ = sink.write_text(text.trim_start());
    }
}

impl<'a> MakeWriter<'a> for RunLog {
    type Writer = EventWriter;

    fn make_writer(&'a self) -> Self::Writer {
        RunLog::make_writer(self)
    }
}

/// 安装全局 tracing 订阅者：文件层（INFO 及以上，日志不可用时省略）与标准错误层。
///
/// 标准错误层默认只输出 WARN 及以上；`verbose` 时输出 DEBUG 及以上。
pub fn install(
    log: Option<&RunLog>,
    verbose: bool,
) -> Result<(), tracing_subscriber::util::TryInitError> {
    let stderr_level = if verbose {
        LevelFilter::DEBUG
    } else {
        LevelFilter::WARN
    };
    let stderr_layer = tracing_subscriber::fmt::layer()
        .with_writer(io::stderr)
        .without_time()
        .with_ansi(false)
        .with_target(false)
        .with_filter(stderr_level);
    let file_layer = log.map(|log| {
        tracing_subscriber::fmt::layer()
            .with_writer(log.clone())
            .without_time()
            .with_ansi(false)
            .with_filter(LevelFilter::INFO)
    });
    tracing_subscriber::registry()
        .with(stderr_layer)
        .with(file_layer)
        .try_init()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotated_index_accepts_only_numbered_names() {
        assert_eq!(rotated_index("dustoff.log.1"), Some(1));
        assert_eq!(rotated_index("dustoff.log.12"), Some(12));
        assert_eq!(rotated_index("dustoff.log.0"), None);
        assert_eq!(rotated_index("dustoff.log."), None);
        assert_eq!(rotated_index("dustoff.log.x"), None);
        assert_eq!(rotated_index("dustoff.log"), None);
        assert_eq!(rotated_index("dustoff-log.lock"), None);
    }

    #[test]
    fn fit_line_truncates_on_char_boundary_and_marks() {
        let text = "INFO 中文".repeat(40);
        let max = 120;
        let line = fit_line("2026-12-16T00:00:00Z", &text, max);
        assert!(line.len() as u64 <= max);
        assert!(line.contains("[truncated]"));
        assert!(line.ends_with('\n'));
        assert!(line.is_char_boundary(line.len()));
    }

    #[test]
    fn fit_line_keeps_short_lines_unchanged() {
        let line = fit_line("2026-12-16T00:00:00Z", "INFO ok", 1024);
        assert_eq!(line, "2026-12-16T00:00:00Z INFO ok\n");
    }
}

#[cfg(test)]
mod rotation_tests {
    use super::*;

    #[test]
    fn rotation_keeps_only_configured_number_of_rotated_files()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let log = RunLog::open(dir.path(), 300, 2)?;
        for index in 0..60 {
            log.with_sink(|sink| sink.write_text(&format!("INFO event {index} 中文正文")))?;
        }
        assert!(dir.path().join("dustoff.log").exists());
        assert!(dir.path().join("dustoff.log.1").exists());
        assert!(dir.path().join("dustoff.log.2").exists());
        assert!(
            !dir.path().join("dustoff.log.3").exists(),
            "保留数量不得超过配置"
        );
        for name in ["dustoff.log", "dustoff.log.1", "dustoff.log.2"] {
            let len = fs::metadata(dir.path().join(name))?.len();
            assert!(len <= 300, "{name} 超过单文件上限: {len}");
        }
        assert!(log.failure().is_none());
        Ok(())
    }
}
