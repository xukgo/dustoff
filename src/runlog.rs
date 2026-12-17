//! 运行日志：标准库同步写入，单文件上限，超限时轮转并按归属清单清退。
//!
//! 归属与轮转的权威契约见 docs/design/observability.md#运行日志归属与轮转（修订 R01，ADR-SAFE-048）。
//! - 仅管理归属清单登记、且身份、链接数以及（轮转文件的）长度与修改时间均吻合的文件。
//! - 文件名匹配不证明归属：名称相同的他人文件不被接管、覆盖、移动、追加或删除。
//! - 清单读写与轮转均在日志目录锁持有期间进行，清单以同目录临时文件和重命名替换。
//! - 每次写入前核验活动文件仍是普通单链接文件，且路径仍指向所持对象。
//! - 归属令牌（首行归属头，清单版本 2）是对象身份之外新增的归属证据：认领、轮转、恢复与清退前都须核对，
//!   缺失、损坏或不符时不接管、不追加、不移动、不删除。

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use tracing_subscriber::Layer;
use tracing_subscriber::filter::LevelFilter;
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

use crate::manifest::{self, Active, Manifest, Sealed, Stamp};
use crate::ownership::{self, HEADER_BYTES};
use crate::platform::{self, FileIdentity};

pub const LOG_FILE_NAME: &str = "dustoff.log";

/// 同一次轮转中连续遇到已占用编号的最大跳过次数。超过则停止轮转，不做无界探测。
const MAX_ROTATION_PROBES: u32 = 10_000;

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

/// 轮转文件名：`dustoff.log.<seq>`，编号为无前导零的正整数。
pub fn rotated_name(seq: u64) -> String {
    format!("{LOG_FILE_NAME}.{seq}")
}

/// 解析轮转文件名。只接受规范形式（十进制、无前导零、不小于 1）。
pub fn rotated_seq(name: &str) -> Option<u64> {
    let digits = name.strip_prefix(LOG_FILE_NAME)?.strip_prefix('.')?;
    if digits.is_empty() || digits.starts_with('0') || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

/// 名称是否属于运行日志相关文件（活动日志、轮转文件、清单及其临时文件）。
///
/// 仅用于保护与路径冲突检查；名称匹配不构成归属证据。
pub fn is_run_file_name(name: &str) -> bool {
    name == LOG_FILE_NAME
        || name == manifest::FILE_NAME
        || name == manifest::TMP_NAME
        || rotated_seq(name).is_some()
}

/// 运行日志句柄。克隆共享同一个写入端。
#[derive(Debug, Clone)]
pub struct RunLog {
    sink: Arc<Mutex<Sink>>,
}

#[derive(Debug)]
struct Sink {
    dir: PathBuf,
    active: PathBuf,
    max_bytes: u64,
    max_files: usize,
    /// 不得与日志文件共享对象的既有运行文件（配置、历史、两把锁）及其身份。
    reserved: Vec<(PathBuf, FileIdentity)>,
    manifest: Manifest,
    /// 清单在磁盘上的对象证据：最近一次成功读取或发布得到；`None` 表示读取时清单不存在。
    /// 与 `manifest` 同步更新，发布前以它核验目标仍是预期的对象（见 [`manifest::store`]）。
    manifest_stamp: Option<Stamp>,
    /// 当前持有的活动日志；`None` 表示尚未建立、已释放（轮转中）或故障后不再持有。
    held: Option<Held>,
    /// 令牌随机源；生产为操作系统随机源，测试以此注入故障。
    random: ownership::RandomSource,
    failure: Option<String>,
}

/// 当前持有的活动日志。句柄、清单登记的对象身份与归属令牌描述的是同一个对象，
/// 总是一起建立、一起释放，因此归为一个值，不留下只更新其中一项的非法组合。
#[derive(Debug)]
struct Held {
    file: File,
    id: FileIdentity,
    token: String,
}

/// 路径的占用状态，不跟随最终链接。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Slot {
    Missing,
    Regular(FileIdentity),
    Other,
}

fn slot(path: &Path) -> Result<Slot, LogError> {
    match platform::symlink_meta_opt(path) {
        Err(source) => Err(LogError::Io {
            path: path.to_path_buf(),
            source,
        }),
        Ok(None) => Ok(Slot::Missing),
        Ok(Some(meta)) if meta.is_file() => platform::identity_at(path)
            .map(Slot::Regular)
            .map_err(|err| unsafe_at(path, err.to_string())),
        Ok(Some(_)) => Ok(Slot::Other),
    }
}

fn unsafe_at(path: &Path, reason: String) -> LogError {
    LogError::Unsafe {
        path: path.to_path_buf(),
        reason,
    }
}

fn io_at(path: &Path, source: io::Error) -> LogError {
    LogError::Io {
        path: path.to_path_buf(),
        source,
    }
}

/// 核验已登记的轮转文件仍是同一对象、链接数符合当前状态，长度与修改时间未变，且首行归属头令牌与登记一致。
/// 已封存的文件为单链接；中断的轮转在移除活动名称之前为双链接。
///
/// 以不跟随链接的句柄核验，身份、链接数与令牌取自同一对象。
fn verify_sealed(dir: &Path, record: &Sealed, expected_links: u64) -> Result<(), String> {
    let path = dir.join(rotated_name(record.seq));
    match platform::symlink_meta_opt(&path) {
        Ok(Some(meta)) if meta.is_file() => {}
        Ok(Some(_)) => return Err("不是普通文件".into()),
        Ok(None) => return Err("文件已不存在".into()),
        Err(err) => return Err(err.to_string()),
    }
    let mut options = OpenOptions::new();
    options.read(true);
    let file = platform::open_no_follow(&path, options).map_err(|err| err.to_string())?;
    let meta = file.metadata().map_err(|err| err.to_string())?;
    if !meta.is_file() {
        return Err("不是普通文件".into());
    }
    let id = platform::identity_of_file(&file).map_err(|err| err.to_string())?;
    if id != record.identity() {
        return Err("对象身份已改变".into());
    }
    let links = platform::link_count_of_file(&file).map_err(|err| err.to_string())?;
    if links != expected_links {
        return Err(format!("硬链接数为 {links}，要求恰为 {expected_links}"));
    }
    if meta.len() != record.len {
        return Err("长度已改变".into());
    }
    let modified = meta
        .modified()
        .map_err(|err| err.to_string())?
        .duration_since(UNIX_EPOCH)
        .map_err(|err| err.to_string())?;
    if modified.as_secs() != record.mtime_s || modified.subsec_nanos() != record.mtime_ns {
        return Err("修改时间已改变".into());
    }
    if ownership::read_token(&file)? != record.token {
        return Err("归属令牌与清单登记不符".into());
    }
    Ok(())
}

/// 从元数据取得封存所需的长度与修改时间。
fn stamp_of(meta: &fs::Metadata, path: &Path) -> Result<(u64, u64, u32), LogError> {
    let modified = meta
        .modified()
        .map_err(|source| io_at(path, source))?
        .duration_since(UNIX_EPOCH)
        .map_err(|err| unsafe_at(path, format!("修改时间早于纪元，无法封存: {err}")))?;
    Ok((meta.len(), modified.as_secs(), modified.subsec_nanos()))
}

impl RunLog {
    /// 在 `dir` 下打开运行日志并与归属清单对齐（不截断已登记的活动日志）。
    ///
    /// `reserved` 为不得与日志文件共享对象的既有运行文件；`max_files` 为保留的已登记轮转文件数量。
    /// 调用方须已持有日志目录锁。无法证明归属或无法安全对齐时返回错误，且不认领任何文件。
    pub fn open(
        dir: &Path,
        max_bytes: u64,
        max_files: usize,
        reserved: &[PathBuf],
    ) -> Result<Self, LogError> {
        Self::open_with(dir, max_bytes, max_files, reserved, platform::random_bytes)
    }

    /// `open` 的实现，随机源作为参数。注入点的理由（ai-coding-constraints 第五节第 2 条）：
    /// 操作系统随机源无法在本地夹具中稳定地制造故障，因此以函数指针作为唯一测试接缝，不引入 trait。
    fn open_with(
        dir: &Path,
        max_bytes: u64,
        max_files: usize,
        reserved: &[PathBuf],
        random: ownership::RandomSource,
    ) -> Result<Self, LogError> {
        fs::create_dir_all(dir).map_err(|source| io_at(dir, source))?;
        let mut identities = Vec::with_capacity(reserved.len());
        for path in reserved {
            // 跟随末端链接取得所指对象的身份：指向日志文件的历史链接与该日志文件是同一对象。
            match platform::identity_resolved(path) {
                Ok(id) => identities.push((path.clone(), id)),
                Err(source) if source.kind() == io::ErrorKind::NotFound => {
                    if platform::symlink_meta_opt(path)
                        .map_err(|source| io_at(path, source))?
                        .is_some()
                    {
                        return Err(unsafe_at(
                            path,
                            "运行文件为悬空链接，无法核实所指对象".into(),
                        ));
                    }
                }
                Err(source) => return Err(io_at(path, source)),
            }
        }
        let mut sink = Sink {
            dir: dir.to_path_buf(),
            active: dir.join(LOG_FILE_NAME),
            max_bytes,
            max_files,
            reserved: identities,
            manifest: Manifest::new(),
            manifest_stamp: None,
            held: None,
            random,
            failure: None,
        };
        sink.reconcile()?;
        Ok(Self {
            sink: Arc::new(Mutex::new(sink)),
        })
    }

    /// 返回首次记录的故障（粘性）；`None` 表示至今无写入故障。
    pub fn failure(&self) -> Option<String> {
        let guard = self.sink.lock().unwrap_or_else(PoisonError::into_inner);
        guard.failure.clone()
    }

    /// 审计事件必须同步拿到文件写入结果，不依赖订阅者的 Drop 回调。
    #[cfg_attr(not(test), allow(dead_code, reason = "P4 写入端仅在沙箱验证"))]
    pub fn confirm_event(&self, text: &str) -> Result<(), LogError> {
        self.sink
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .write_text(text)
    }

    fn make_writer(&self) -> EventWriter {
        EventWriter {
            sink: Arc::clone(&self.sink),
            buf: Vec::new(),
        }
    }
}

impl Sink {
    /// 启动对齐：恢复中断的轮转，去除不再可证明归属的登记，认领或创建活动日志，最后按保留数量清退。
    fn reconcile(&mut self) -> Result<(), LogError> {
        let loaded = manifest::load(&self.dir, &self.reserved)?;
        let fresh = loaded.is_none();
        self.manifest_stamp = loaded.as_ref().map(|loaded| loaded.stamp);
        if let Some(loaded) = loaded {
            self.manifest = loaded.manifest;
        }
        self.check_registered_against_reserved()?;
        if fresh && slot(&self.active)? != Slot::Missing {
            return Err(unsafe_at(
                &self.active,
                "活动日志没有归属清单登记，无法证明归属，不认领".into(),
            ));
        }
        if self.manifest.pending.is_some() {
            self.recover()?;
        }
        self.drop_unverified_rotated()?;
        self.ensure_active()?;
        self.retain()
    }

    /// 处理中断的轮转（见 docs/design/observability.md#启动与恢复）。
    ///
    /// 移除活动名称或提交封存记录之前，先以与封存相同的证据核验目标：对象身份、普通文件、链接数
    /// （活动名称仍在时恰为 2，已移除时恰为 1）、长度、修改时间与归属头令牌。任一项不符即停止，
    /// 不改动任何对象，pending 保持原样留待人工处理。
    fn recover(&mut self) -> Result<(), LogError> {
        let Some(pending) = self.manifest.pending.clone() else {
            return Ok(());
        };
        let target = self.dir.join(rotated_name(pending.seq));
        let target_slot = slot(&target)?;
        let pending_id = pending.identity();
        if target_slot == Slot::Regular(pending_id) {
            let active_is_target = slot(&self.active)? == Slot::Regular(pending_id);
            let expected_links = if active_is_target { 2 } else { 1 };
            verify_sealed(&self.dir, &pending, expected_links).map_err(|reason| {
                unsafe_at(
                    &target,
                    format!("中断的轮转证据不符，不移除活动名称、不提交封存记录: {reason}"),
                )
            })?;
            if active_is_target {
                fs::remove_file(&self.active).map_err(|source| io_at(&self.active, source))?;
            }
            self.manifest.rotated.push(pending);
            self.manifest.rotated.sort_by_key(|record| record.seq);
            self.manifest.active = None;
        }
        // 其余情况：轮转未开始，或编号已被他人对象占用；只清除意图，不触碰任何对象。
        self.manifest.pending = None;
        self.persist()
    }

    /// 已登记的对象（活动日志、轮转意图、封存文件）不得与保留的运行文件（配置、历史、锁）是同一对象。
    /// 这是持锁后的二次核验：清退、恢复与追加之前执行，重合时不修改任何对象，整体降级。
    fn check_registered_against_reserved(&self) -> Result<(), LogError> {
        let sealed = self
            .manifest
            .rotated
            .iter()
            .chain(self.manifest.pending.iter())
            .map(|record| (rotated_name(record.seq), record.identity()));
        let active = self
            .manifest
            .active
            .iter()
            .filter_map(|record| record.identity())
            .map(|id| (LOG_FILE_NAME.to_owned(), id));
        for (name, id) in sealed.chain(active) {
            if let Some((reserved, _)) = self.reserved.iter().find(|(_, other)| *other == id) {
                return Err(unsafe_at(
                    &self.dir.join(name),
                    format!(
                        "已登记的日志对象与运行文件 {} 是同一对象，拒绝清退、恢复或追加",
                        reserved.display()
                    ),
                ));
            }
        }
        Ok(())
    }

    /// 移除不再满足归属证据的登记；对应文件保持原样。
    fn drop_unverified_rotated(&mut self) -> Result<(), LogError> {
        let before = self.manifest.rotated.len();
        let dir = self.dir.clone();
        self.manifest
            .rotated
            .retain(|record| verify_sealed(&dir, record, 1).is_ok());
        if self.manifest.rotated.len() != before {
            self.persist()?;
        }
        Ok(())
    }

    /// 确保活动日志是清单登记的对象；未登记、被替换或归属证据不符时拒绝认领。
    fn ensure_active(&mut self) -> Result<(), LogError> {
        let current = slot(&self.active)?;
        match (self.manifest.active.clone(), current) {
            (_, Slot::Missing) => self.create_active(),
            (Some(record), Slot::Regular(found)) => match record.identity() {
                Some(id) if id == found => self.open_registered(&record, found),
                Some(_) => Err(unsafe_at(
                    &self.active,
                    "活动日志已不再是清单登记的对象（可能被替换），不认领、不修改".into(),
                )),
                // 仅有令牌：创建中断。只有首行归属头令牌相符的普通单链接文件才可完成登记。
                None => {
                    self.open_registered(&record, found)?;
                    self.manifest.active = Some(Active::registered(record.token, found));
                    self.persist()
                }
            },
            (Some(_), Slot::Other) => Err(unsafe_at(
                &self.active,
                "活动日志已不再是清单登记的对象（可能被替换），不认领、不修改".into(),
            )),
            (None, _) => Err(unsafe_at(
                &self.active,
                "活动日志没有归属清单登记，无法证明归属，不认领".into(),
            )),
        }
    }

    /// 打开登记的活动日志。除对象身份、普通文件与单链接外，首行归属头令牌必须与登记一致。
    fn open_registered(&mut self, record: &Active, id: FileIdentity) -> Result<(), LogError> {
        self.check_reserved(id)?;
        let file = self.open_active(false)?;
        let opened = platform::identity_of_file(&file)
            .map_err(|err| unsafe_at(&self.active, err.to_string()))?;
        if opened != id {
            return Err(unsafe_at(&self.active, "打开的对象与清单登记不符".into()));
        }
        check_token(&self.active, &file, &record.token)?;
        self.held = Some(Held {
            file,
            id,
            token: record.token.clone(),
        });
        Ok(())
    }

    /// 以追加加读取方式不跟随链接地打开活动日志，并核验普通单链接。
    fn open_active(&self, create: bool) -> Result<File, LogError> {
        let mut options = OpenOptions::new();
        options.read(true).append(true).create_new(create);
        let file = platform::open_no_follow(&self.active, options)
            .map_err(|source| io_at(&self.active, source))?;
        verify_single_link_file(&self.active, &file)?;
        Ok(file)
    }

    /// 创建新的活动日志：先登记令牌意图，再独占创建、写入归属头，最后登记对象身份。
    ///
    /// 随机源失败时不创建任何文件，也不使用默认令牌。任一步中断后，下次启动只在归属头令牌与登记相符时恢复，
    /// 否则降级且不触碰该文件。
    fn create_active(&mut self) -> Result<(), LogError> {
        let token = ownership::new_token(self.random).map_err(|source| {
            io_at(
                &self.active,
                io::Error::other(format!("无法取得随机令牌: {source}")),
            )
        })?;
        self.manifest.active = Some(Active::claiming(token.clone()));
        self.persist()?;
        let mut file = self.open_active(true)?;
        let id = platform::identity_of_file(&file)
            .map_err(|err| unsafe_at(&self.active, err.to_string()))?;
        self.check_reserved(id)?;
        file.write_all(ownership::header_line(&token).as_bytes())
            .and_then(|()| file.sync_all())
            .map_err(|source| io_at(&self.active, source))?;
        self.manifest.active = Some(Active::registered(token.clone(), id));
        self.persist()?;
        self.held = Some(Held { file, id, token });
        Ok(())
    }

    fn check_reserved(&self, id: FileIdentity) -> Result<(), LogError> {
        match self.reserved.iter().find(|(_, reserved)| *reserved == id) {
            Some((path, _)) => Err(unsafe_at(
                &self.active,
                format!("与运行文件 {} 指向同一对象", path.display()),
            )),
            None => Ok(()),
        }
    }

    /// 发布清单（临时文件与原子发布），以最近一次读取或发布的对象证据为预期；成功后更新证据。
    /// 失败时证据不变，调用方按粘性故障停止本进程的日志修改。
    fn persist(&mut self) -> Result<(), LogError> {
        let stamp = manifest::store(&self.dir, &self.manifest, self.manifest_stamp)?;
        self.manifest_stamp = Some(stamp);
        Ok(())
    }

    /// 清退超出保留数量的最旧登记（一次遍历）。
    ///
    /// 按编号从旧到新处理超出的前缀：每个文件独立核验归属，通过则删除，不通过则只移除登记。
    /// 遇到删除失败即停止；已处理的前缀一次性移出清单并落盘，失败的记录与其后的文件保持原样，
    /// 留待下次启动再核验。
    fn retain(&mut self) -> Result<(), LogError> {
        self.retain_with(|path| fs::remove_file(path))
    }

    /// `retain` 的实现。`remove` 只在核验通过后调用；生产路径为 `fs::remove_file`。
    /// 注入点的理由（ai-coding-constraints 第五节第 2 条）：非特权用户无法在本地夹具中稳定地制造删除失败，
    /// 且 `std::fs` 没有注入接口；因此仅以这一个泛型参数作为测试接缝，不引入 trait。
    fn retain_with<F>(&mut self, mut remove: F) -> Result<(), LogError>
    where
        F: FnMut(&Path) -> io::Result<()>,
    {
        let excess = self.manifest.rotated.len().saturating_sub(self.max_files);
        if excess == 0 {
            return Ok(());
        }
        let mut settled = 0usize;
        let mut failure = None;
        for record in self.manifest.rotated.iter().take(excess) {
            let path = self.dir.join(rotated_name(record.seq));
            if verify_sealed(&self.dir, record, 1).is_ok()
                && let Err(source) = remove(&path)
            {
                failure = Some(io_at(&path, source));
                break;
            }
            settled += 1;
        }
        self.manifest.rotated.drain(..settled);
        let stored = if settled > 0 { self.persist() } else { Ok(()) };
        match (failure, stored) {
            (None, Ok(())) => Ok(()),
            (None, Err(err)) | (Some(err), Ok(())) => Err(err),
            (Some(primary), Err(secondary)) => Err(combine(primary, secondary)),
        }
    }

    /// 写入一条事件；失败记录为粘性故障。
    /// 写入一条事件。首次故障后本进程永久停止写入、重开与轮转；环境恢复不改变这一状态，
    /// 新进程启动时重新核验（docs/design/observability.md#运行日志失效与恢复）。
    fn write_text(&mut self, text: &str) -> Result<(), LogError> {
        if let Some(first) = &self.failure {
            return Err(unsafe_at(
                &self.active,
                format!("本进程已发生日志故障，停止写入（首次原因：{first}）"),
            ));
        }
        // 一条事件只占一行：内嵌控制字符（换行、回车等）以可见转义写入，不能拆分或伪造日志行。
        let body = crate::display::escape_control(text.trim_end_matches(['\n', '\r']));
        let result = self.append(&body, &mut || {});
        if let Err(err) = &result {
            self.failure = Some(err.to_string());
        }
        result
    }

    /// 追加一行，必要时先轮转。`rotated` 观察点在轮转完成、对新对象做追加前核验之前调用。
    /// 注入点的理由（ai-coding-constraints 第五节第 2 条）：轮转刚创建的新对象在追加前被改动，
    /// 只能在这两步之间发生，本地夹具无法稳定制造这一时序，因此仅以这一个参数作为测试接缝，生产路径传入空操作。
    fn append(&mut self, text: &str, rotated: &mut dyn FnMut()) -> Result<(), LogError> {
        let timestamp = humantime::format_rfc3339_seconds(SystemTime::now()).to_string();
        // 归属头计入单文件上限：正文预算扣除归属头，空文件（仅有归属头）不因超限而轮转。
        let line = fit_line(
            &timestamp,
            text,
            self.max_bytes.saturating_sub(HEADER_BYTES),
        );
        let line_len = u64::try_from(line.len())
            .map_err(|_| unsafe_at(&self.active, "日志行长度不可表示".into()))?;
        // 每次追加前，在所持对象上重新核验归属证据（不重新打开，不使用缓存结果）。
        let held = self
            .held
            .as_ref()
            .ok_or_else(|| unsafe_at(&self.active, "活动日志句柄不可用".into()))?;
        verify_held(&self.active, &held.file, &held.token)?;
        let file_len = held
            .file
            .metadata()
            .map_err(|source| io_at(&self.active, source))?
            .len();
        let projected = file_len
            .checked_add(line_len)
            .ok_or_else(|| unsafe_at(&self.active, "日志长度累加溢出".into()))?;
        let rotates = file_len > HEADER_BYTES && projected > self.max_bytes;
        if rotates {
            self.rotate()?;
            rotated();
        }
        let held = self
            .held
            .as_mut()
            .ok_or_else(|| unsafe_at(&self.active, "活动日志句柄不可用".into()))?;
        if rotates {
            // 实际写入的是轮转后新建的对象：旧对象的核验不适用于它，首次追加之前同样须满足归属条件。
            verify_held(&self.active, &held.file, &held.token)?;
        }
        held.file
            .write_all(line.as_bytes())
            .map_err(|source| io_at(&self.active, source))
    }

    /// 单次轮转（顺序见 docs/design/observability.md#轮转）。
    fn rotate(&mut self) -> Result<(), LogError> {
        let (id, token, meta) = {
            let held = self
                .held
                .as_ref()
                .ok_or_else(|| unsafe_at(&self.active, "活动日志句柄不可用".into()))?;
            verify_held(&self.active, &held.file, &held.token)?;
            let meta = held
                .file
                .metadata()
                .map_err(|source| io_at(&self.active, source))?;
            (held.id, held.token.clone(), meta)
        };
        let (len, mtime_s, mtime_ns) = stamp_of(&meta, &self.active)?;
        // 释放句柄后再改动名称（Windows 不允许删除仍被打开的文件）。
        self.held = None;

        let mut seq = self.manifest.next_seq;
        let mut probes = 0u32;
        let target = loop {
            self.manifest.pending = Some(Sealed {
                seq,
                dev: id.dev,
                ino: id.ino,
                len,
                mtime_s,
                mtime_ns,
                token: token.clone(),
            });
            self.manifest.next_seq = seq
                .checked_add(1)
                .ok_or_else(|| unsafe_at(&self.dir, "轮转编号已耗尽".into()))?;
            self.persist()?;
            let target = self.dir.join(rotated_name(seq));
            match fs::hard_link(&self.active, &target) {
                Ok(()) => break target,
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                    probes += 1;
                    if probes >= MAX_ROTATION_PROBES {
                        return Err(unsafe_at(
                            &target,
                            format!("连续 {MAX_ROTATION_PROBES} 个编号已被占用，停止轮转"),
                        ));
                    }
                    seq = seq
                        .checked_add(1)
                        .ok_or_else(|| unsafe_at(&self.dir, "轮转编号已耗尽".into()))?;
                }
                Err(source) => return Err(io_at(&target, source)),
            }
        };

        let target_id =
            platform::identity_at(&target).map_err(|err| unsafe_at(&target, err.to_string()))?;
        let links =
            platform::link_count_at(&target).map_err(|err| unsafe_at(&target, err.to_string()))?;
        if target_id != id || links != 2 {
            return Err(unsafe_at(
                &target,
                format!("新建链接与活动日志不符（链接数 {links}），停止轮转"),
            ));
        }
        if platform::identity_at(&self.active)
            .map_err(|err| unsafe_at(&self.active, err.to_string()))?
            != id
        {
            return Err(unsafe_at(
                &self.active,
                "活动日志在轮转中被替换，停止轮转".into(),
            ));
        }
        fs::remove_file(&self.active).map_err(|source| io_at(&self.active, source))?;

        self.manifest.pending = None;
        self.manifest.rotated.push(Sealed {
            seq,
            dev: id.dev,
            ino: id.ino,
            len,
            mtime_s,
            mtime_ns,
            token,
        });
        self.manifest.active = None;
        self.persist()?;
        self.create_active()?;
        self.retain()
    }
}

/// 同时出现两个故障时合并报告，不丢弃任何一个原因。
fn combine(primary: LogError, secondary: LogError) -> LogError {
    let path = match &primary {
        LogError::Io { path, .. } | LogError::Unsafe { path, .. } => path.clone(),
    };
    LogError::Unsafe {
        path,
        reason: format!("{primary}；另有故障：{secondary}"),
    }
}

/// 活动文件必须是普通文件、单链接，且路径仍指向所持句柄对应的对象。
fn verify_single_link_file(path: &Path, file: &File) -> Result<(), LogError> {
    let opened = file.metadata().map_err(|source| io_at(path, source))?;
    if !opened.is_file() {
        return Err(unsafe_at(path, "不是普通文件".into()));
    }
    let links =
        platform::link_count_of_file(file).map_err(|err| unsafe_at(path, err.to_string()))?;
    if links != 1 {
        return Err(unsafe_at(path, format!("硬链接数为 {links}，要求恰为 1")));
    }
    let opened_id =
        platform::identity_of_file(file).map_err(|err| unsafe_at(path, err.to_string()))?;
    match platform::symlink_meta_opt(path).map_err(|source| io_at(path, source))? {
        Some(meta) if !meta.file_type().is_symlink() => {
            let current_id =
                platform::identity_at(path).map_err(|err| unsafe_at(path, err.to_string()))?;
            if current_id == opened_id {
                Ok(())
            } else {
                Err(unsafe_at(path, "路径已指向其他对象".into()))
            }
        }
        _ => Err(unsafe_at(path, "路径不再指向普通文件".into())),
    }
}

/// 所持对象首行的归属头令牌必须与登记一致。从偏移 0 定位读取，不移动追加位置。
fn check_token(path: &Path, file: &File, token: &str) -> Result<(), LogError> {
    let found = ownership::read_token(file).map_err(|reason| unsafe_at(path, reason))?;
    if found == token {
        Ok(())
    } else {
        Err(unsafe_at(
            path,
            "归属头令牌与清单登记不符（可能被替换，或对象编号被他人文件复用），不认领、不追加、不修改".into(),
        ))
    }
}

/// 所持对象是否仍是登记的活动日志：普通文件、单链接、路径仍指向它，且归属头令牌与登记一致。
///
/// 每次追加、轮转与认领前都在同一个已打开的对象上完成，不重新打开其他对象，也不使用缓存的核验结果。
/// 开销为一次元数据读取与 55 字节的定位读取。
fn verify_held(path: &Path, file: &File, token: &str) -> Result<(), LogError> {
    verify_single_link_file(path, file)?;
    check_token(path, file, token)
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

/// daemon 跨轮可切换的活动运行日志槽位：轮次期间挂载，轮间清零以彻底释放文件句柄。
#[derive(Clone, Default)]
pub struct ActiveLogSlot {
    active: Arc<Mutex<Option<RunLog>>>,
}

impl ActiveLogSlot {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set(&self, log: Option<RunLog>) {
        let mut guard = self.active.lock().unwrap_or_else(PoisonError::into_inner);
        *guard = log;
    }
}

pub struct SlotWriter(Option<EventWriter>);

impl Write for SlotWriter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        match &mut self.0 {
            Some(writer) => writer.write(data),
            None => Ok(data.len()),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match &mut self.0 {
            Some(writer) => writer.flush(),
            None => Ok(()),
        }
    }
}

impl<'a> MakeWriter<'a> for ActiveLogSlot {
    type Writer = SlotWriter;

    fn make_writer(&'a self) -> Self::Writer {
        let guard = self.active.lock().unwrap_or_else(PoisonError::into_inner);
        SlotWriter(guard.as_ref().map(RunLog::make_writer))
    }
}

/// 为 daemon 安装全局订阅者（整个进程一次）：终端层始终有效，文件层随活动轮次动态挂载。
pub fn install_slot(
    slot: &ActiveLogSlot,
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
    let file_layer = tracing_subscriber::fmt::layer()
        .with_writer(slot.clone())
        .without_time()
        .with_ansi(false)
        .with_filter(LevelFilter::INFO);
    tracing_subscriber::registry()
        .with(stderr_layer)
        .with(file_layer)
        .try_init()
}

/// 安装全局 tracing 订阅者：文件层（INFO 及以上，日志不可用时省略）与标准错误层。
///
/// 标准错误层默认只输出 WARN 及以上；`verbose` 时输出 DEBUG 及以上。
pub fn install(
    log: Option<&RunLog>,
    verbose: bool,
) -> Result<(), tracing_subscriber::util::TryInitError> {
    subscriber(log, verbose, io::stderr).try_init()
}

/// 安装仅写标准输出的诊断订阅者，用于 logging.output = stdout 的预演。
pub fn install_stdout(verbose: bool) -> Result<(), tracing_subscriber::util::TryInitError> {
    let level = if verbose {
        LevelFilter::DEBUG
    } else {
        LevelFilter::INFO
    };
    tracing_subscriber::registry()
        .with(
            tracing_subscriber::fmt::layer()
                .with_writer(io::stdout)
                .without_time()
                .with_ansi(false)
                .with_target(false)
                .with_filter(level),
        )
        .try_init()
}

/// 诊断订阅者：终端层（默认 WARN 及以上，`verbose` 时 DEBUG 及以上）与运行日志层（INFO 及以上）。
///
/// 一条诊断事件经 `tracing` 同时到达两层，各一次：终端诊断的唯一出口是终端层，运行日志的唯一出口是日志层。
/// 因此需要同时出现在终端与日志中的诊断只通过 `tracing` 发出，不再另行打印。
/// 终端写入端作为参数，测试以内存缓冲替换，其余与生产路径完全相同。
pub fn subscriber<W>(
    log: Option<&RunLog>,
    verbose: bool,
    stderr: W,
) -> impl tracing::Subscriber + Send + Sync + 'static
where
    W: for<'w> tracing_subscriber::fmt::MakeWriter<'w> + Send + Sync + 'static,
{
    let stderr_level = if verbose {
        LevelFilter::DEBUG
    } else {
        LevelFilter::WARN
    };
    let stderr_layer = tracing_subscriber::fmt::layer()
        .with_writer(stderr)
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
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(log: &RunLog, text: &str) -> Result<(), LogError> {
        let mut guard = log.sink.lock().unwrap_or_else(PoisonError::into_inner);
        guard.write_text(text)
    }

    #[test]
    fn rotated_names_are_canonical_numbers_only() {
        assert_eq!(rotated_seq("dustoff.log.1"), Some(1));
        assert_eq!(rotated_seq("dustoff.log.12"), Some(12));
        assert_eq!(rotated_seq("dustoff.log.0"), None);
        assert_eq!(rotated_seq("dustoff.log.01"), None, "前导零不是规范编号");
        assert_eq!(rotated_seq("dustoff.log."), None);
        assert_eq!(rotated_seq("dustoff.log.x"), None);
        assert_eq!(
            rotated_seq("dustoff.log.99999999999999999999999"),
            None,
            "溢出即不匹配"
        );
        assert_eq!(rotated_seq("dustoff.log"), None);
        assert_eq!(rotated_seq("dustoff-log.lock"), None);
        assert_eq!(rotated_name(7), "dustoff.log.7");
    }

    #[test]
    fn run_file_names_cover_log_manifest_and_temp() {
        assert!(is_run_file_name("dustoff.log"));
        assert!(is_run_file_name("dustoff.log.3"));
        assert!(is_run_file_name("dustoff-log-manifest.json"));
        assert!(is_run_file_name("dustoff-log-manifest.json.tmp"));
        assert!(!is_run_file_name("dustoff-log.lock"));
        assert!(!is_run_file_name("notes.txt"));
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

    #[test]
    fn reserved_file_sharing_the_active_object_is_refused() -> Result<(), Box<dyn std::error::Error>>
    {
        let dir = tempfile::tempdir()?;
        fs::write(dir.path().join("dustoff.log"), b"x")?;
        fs::hard_link(
            dir.path().join("dustoff.log"),
            dir.path().join("history.jsonl"),
        )?;
        let result = RunLog::open(dir.path(), 1024, 5, &[dir.path().join("history.jsonl")]);
        assert!(result.is_err(), "与历史文件共享对象的活动日志必须拒绝");
        Ok(())
    }

    #[test]
    fn foreign_active_log_without_manifest_is_never_adopted()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        fs::write(dir.path().join("dustoff.log"), b"foreign")?;
        let result = RunLog::open(dir.path(), 1024, 5, &[]);
        assert!(result.is_err(), "无清单登记的活动日志不得认领");
        assert_eq!(fs::read(dir.path().join("dustoff.log"))?, b"foreign");
        assert!(!dir.path().join(manifest::FILE_NAME).exists());
        Ok(())
    }

    #[test]
    fn rotation_is_bounded_and_keeps_only_registered_files()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let log = RunLog::open(dir.path(), 300, 2, &[])?;
        for index in 0..60 {
            write(&log, &format!("INFO event {index} 中文正文"))?;
        }
        let mut names: Vec<String> = fs::read_dir(dir.path())?
            .filter_map(|entry| {
                entry
                    .ok()
                    .map(|e| e.file_name().to_string_lossy().into_owned())
            })
            .filter(|name| rotated_seq(name).is_some())
            .collect();
        names.sort();
        assert_eq!(names.len(), 2, "只保留两个已登记轮转文件: {names:?}");
        assert!(log.failure().is_none());
        Ok(())
    }

    /// 写入事件直到已登记的轮转文件达到 `count` 个（上限 200 字节）。
    fn log_with_rotations(dir: &Path, count: usize) -> Result<RunLog, LogError> {
        let log = RunLog::open(dir, 200, 100, &[])?;
        for index in 1..=10_000 {
            let rotated = {
                let guard = log.sink.lock().unwrap_or_else(PoisonError::into_inner);
                guard.manifest.rotated.len()
            };
            if rotated >= count {
                break;
            }
            write(&log, &format!("INFO event {index} {}", "x".repeat(90)))?;
        }
        Ok(log)
    }

    fn seqs(sink: &Sink) -> Vec<u64> {
        sink.manifest
            .rotated
            .iter()
            .map(|record| record.seq)
            .collect()
    }

    #[test]
    fn retention_removes_the_oldest_prefix_in_order_and_keeps_the_rest()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let log = log_with_rotations(dir.path(), 6)?;
        let mut guard = log.sink.lock().unwrap_or_else(PoisonError::into_inner);
        let before = seqs(&guard);
        assert!(before.len() >= 6, "{before:?}");
        guard.max_files = 2;
        let mut calls = Vec::new();
        guard.retain_with(|path| {
            calls.push(path.to_path_buf());
            fs::remove_file(path)
        })?;
        let (removed, kept) = before.split_at(before.len() - 2);
        let expected: Vec<PathBuf> = removed
            .iter()
            .map(|seq| dir.path().join(rotated_name(*seq)))
            .collect();
        assert_eq!(calls, expected, "按编号从旧到新逐个核验并删除");
        assert_eq!(seqs(&guard), kept.to_vec());
        for seq in removed {
            assert!(!dir.path().join(rotated_name(*seq)).exists());
        }
        for seq in kept {
            assert!(dir.path().join(rotated_name(*seq)).is_file());
        }
        Ok(())
    }

    #[test]
    fn retention_failure_settles_the_removed_prefix_and_keeps_the_failed_record()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let log = log_with_rotations(dir.path(), 6)?;
        let mut guard = log.sink.lock().unwrap_or_else(PoisonError::into_inner);
        let before = seqs(&guard);
        guard.max_files = 2;
        let mut attempts = 0;
        let result = guard.retain_with(|path| {
            attempts += 1;
            if attempts == 2 {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "注入的删除失败",
                ));
            }
            fs::remove_file(path)
        });
        assert!(matches!(result, Err(LogError::Io { .. })), "{result:?}");
        assert_eq!(attempts, 2, "失败后立即停止，不尝试后续文件");
        let after = seqs(&guard);
        assert_eq!(
            after,
            before[1..].to_vec(),
            "已完成的前缀移出清单，失败记录保留"
        );
        assert!(!dir.path().join(rotated_name(before[0])).exists());
        assert!(
            dir.path().join(rotated_name(before[1])).is_file(),
            "失败的文件保留"
        );
        assert!(
            dir.path().join(rotated_name(before[2])).is_file(),
            "未尝试的文件保留"
        );
        let on_disk = manifest::load(dir.path(), &[])?.ok_or("清单应存在")?;
        let on_disk_seqs: Vec<u64> = on_disk
            .manifest
            .rotated
            .iter()
            .map(|record| record.seq)
            .collect();
        assert_eq!(on_disk_seqs, after, "磁盘清单与内存一致");
        Ok(())
    }

    #[test]
    fn retention_failure_at_the_first_record_changes_neither_list_nor_manifest()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let log = log_with_rotations(dir.path(), 6)?;
        let mut guard = log.sink.lock().unwrap_or_else(PoisonError::into_inner);
        let before = seqs(&guard);
        let manifest_path = dir.path().join(manifest::FILE_NAME);
        let manifest_bytes = fs::read(&manifest_path)?;
        guard.max_files = 2;
        let result = guard.retain_with(|_| Err(io::Error::other("注入的删除失败")));
        assert!(result.is_err());
        assert_eq!(seqs(&guard), before);
        assert_eq!(
            fs::read(&manifest_path)?,
            manifest_bytes,
            "没有完成任何清退时不改写清单"
        );
        Ok(())
    }

    #[test]
    fn retention_drops_a_changed_record_without_deleting_it_and_continues()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let log = log_with_rotations(dir.path(), 6)?;
        let mut guard = log.sink.lock().unwrap_or_else(PoisonError::into_inner);
        let before = seqs(&guard);
        let victim = dir.path().join(rotated_name(before[1]));
        fs::OpenOptions::new()
            .append(true)
            .open(&victim)?
            .write_all(b"!")?;
        guard.max_files = 2;
        let mut calls = Vec::new();
        guard.retain_with(|path| {
            calls.push(path.to_path_buf());
            fs::remove_file(path)
        })?;
        assert!(!calls.contains(&victim), "已改变的对象不得删除");
        assert!(victim.is_file());
        assert_eq!(
            seqs(&guard),
            before[4..].to_vec(),
            "前缀内的变化记录只移除登记"
        );
        Ok(())
    }

    #[test]
    fn first_failure_stops_every_later_write_in_this_process()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let log = RunLog::open(dir.path(), 1024 * 1024, 5, &[])?;
        write(&log, "first event")?;
        let active = dir.path().join(LOG_FILE_NAME);
        let extra = dir.path().join("extra-link");
        fs::hard_link(&active, &extra)?;
        assert!(write(&log, "second event").is_err(), "多链接必须拒绝写入");
        fs::remove_file(&extra)?;
        let before = fs::read(&active)?;
        assert!(
            write(&log, "third event").is_err(),
            "首次故障之后，即使环境已恢复，本进程也不得再写入"
        );
        assert_eq!(fs::read(&active)?, before, "文件内容不变");
        assert!(log.failure().is_some(), "首次故障原因须保留");
        drop(log);
        let restarted = RunLog::open(dir.path(), 1024 * 1024, 5, &[])?;
        write(&restarted, "fourth event")?;
        assert!(
            fs::read_to_string(&active)?.contains("fourth event"),
            "新进程按契约恢复"
        );
        Ok(())
    }

    #[test]
    fn size_limit_counts_the_ownership_header() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let log = RunLog::open(dir.path(), 300, 3, &[])?;
        for index in 0..80 {
            write(&log, &format!("INFO event {index} {}", "x".repeat(60)))?;
        }
        let mut checked = 0;
        for entry in fs::read_dir(dir.path())? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if name == LOG_FILE_NAME || rotated_seq(&name).is_some() {
                let len = entry.metadata()?.len();
                assert!(len <= 300, "{name} 长度 {len} 超过单文件上限（含归属头）");
                checked += 1;
            }
        }
        assert!(checked >= 2, "应至少检查活动日志与一个轮转文件");
        Ok(())
    }

    fn failing_random(_: &mut [u8]) -> io::Result<()> {
        Err(io::Error::other("注入的随机源故障"))
    }

    #[test]
    fn random_source_failure_creates_no_log_and_no_default_token()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let result = RunLog::open_with(dir.path(), 1024, 5, &[], failing_random);
        assert!(result.is_err(), "随机源失败时不得创建活动日志");
        assert_eq!(
            fs::read_dir(dir.path())?.count(),
            0,
            "不得留下活动日志、清单或任何默认令牌的痕迹"
        );
        Ok(())
    }

    #[test]
    fn random_source_failure_during_rotation_leaves_the_sealed_file_consistent()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let log = RunLog::open(dir.path(), 300, 5, &[])?;
        write(&log, &format!("INFO first {}", "x".repeat(120)))?;
        write(&log, &format!("INFO second {}", "x".repeat(120)))?;
        let before = {
            let mut guard = log.sink.lock().unwrap_or_else(PoisonError::into_inner);
            guard.random = failing_random;
            guard.manifest.rotated.len()
        };
        let mut failed = false;
        for index in 0..10 {
            if write(&log, &format!("INFO more {index} {}", "x".repeat(120))).is_err() {
                failed = true;
                break;
            }
        }
        assert!(failed, "轮转后创建新活动日志需要随机令牌，失败必须上报");
        let loaded = manifest::load(dir.path(), &[])?.ok_or("清单应存在")?;
        assert_eq!(
            loaded.manifest.rotated.len(),
            before + 1,
            "刚封存的文件已登记"
        );
        assert!(
            loaded.manifest.active.is_none(),
            "没有令牌就没有新的活动登记"
        );
        assert!(
            !dir.path().join(LOG_FILE_NAME).exists(),
            "不得创建无归属头的活动日志"
        );
        drop(log);
        let restarted = RunLog::open(dir.path(), 300, 5, &[])?;
        write(&restarted, "INFO recovered")?;
        Ok(())
    }

    /// 原地改写活动日志（同一 inode，链接数不变），模拟外部工具截断或替换内容。
    fn rewrite_in_place(path: &Path, bytes: &[u8]) -> io::Result<()> {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(path)?;
        file.write_all(bytes)
    }

    #[test]
    fn append_stops_when_the_held_object_loses_its_ownership_header()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let active = dir.path().join(LOG_FILE_NAME);
        let other = ownership::header_line(&"ab".repeat(16));
        let cases: [(&str, Vec<u8>); 3] = [
            ("原地截断", b"different".to_vec()),
            ("等长错误令牌", other.clone().into_bytes()),
            (
                "归属头被覆盖为同长度的非归属头",
                vec![b'x'; ownership::HEADER_LEN],
            ),
        ];
        for (label, replacement) in cases {
            let log = RunLog::open(dir.path(), 1024 * 1024, 5, &[])?;
            write(&log, "first event")?;
            let original = fs::read(&active)?;
            rewrite_in_place(&active, &replacement)?;
            assert!(
                write(&log, "second event").is_err(),
                "{label}: 失去归属证据后不得追加"
            );
            assert_eq!(fs::read(&active)?, replacement, "{label}: 文件不得被追加");
            assert!(log.failure().is_some(), "{label}: 进入粘性故障");
            // 恢复原内容后本进程仍不写入；新进程重新核验后恢复。
            rewrite_in_place(&active, &original)?;
            assert!(
                write(&log, "third event").is_err(),
                "{label}: 本进程不得自动恢复"
            );
            assert_eq!(fs::read(&active)?, original, "{label}: 恢复后仍不追加");
            drop(log);
            let restarted = RunLog::open(dir.path(), 1024 * 1024, 5, &[])?;
            write(&restarted, "fourth event")?;
            assert!(
                fs::read_to_string(&active)?.contains("fourth event"),
                "{label}"
            );
            drop(restarted);
            fs::remove_file(&active)?;
            fs::remove_file(dir.path().join(manifest::FILE_NAME))?;
        }
        Ok(())
    }

    #[test]
    fn append_verification_is_made_on_the_held_object_and_keeps_append_semantics()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let log = RunLog::open(dir.path(), 1024 * 1024, 5, &[])?;
        for index in 0..50 {
            write(&log, &format!("INFO event {index}"))?;
        }
        let text = fs::read_to_string(dir.path().join(LOG_FILE_NAME))?;
        assert!(text.starts_with("#dustoff-log-owner v1 "), "归属头仍在首行");
        assert_eq!(
            text.matches("INFO event").count(),
            50,
            "每条事件恰好追加一次，读取归属头不影响追加位置"
        );
        assert!(log.failure().is_none());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn registered_objects_sharing_an_object_with_a_reserved_file_are_never_retired()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let log = log_with_rotations(dir.path(), 3)?;
        drop(log);
        // 历史文件是日志目录外的末端符号链接，指向已登记的轮转文件（独立链接不增加目标链接数）。
        let outside = tempfile::tempdir()?;
        let history = outside.path().join("history.jsonl");
        let first = dir.path().join(rotated_name(1));
        std::os::unix::fs::symlink(&first, &history)?;
        let before = fs::read(&first)?;
        let result = RunLog::open(dir.path(), 200, 1, std::slice::from_ref(&history));
        assert!(result.is_err(), "已登记对象与保留的运行文件重合必须拒绝");
        assert_eq!(fs::read(&first)?, before, "登记文件不得被清退");
        assert!(fs::symlink_metadata(&history)?.file_type().is_symlink());
        assert!(history.exists(), "历史链接不得悬空");
        Ok(())
    }

    // ---- 清单对象连续性（L-13） ---------------------------------------------

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    /// 写满活动日志的一半，使下一条事件触发轮转。
    fn log_about_to_rotate(dir: &Path) -> Result<RunLog, LogError> {
        let log = RunLog::open(dir, 300, 5, &[])?;
        write(&log, &format!("INFO first {}", "x".repeat(140)))?;
        Ok(log)
    }

    fn trigger_rotation(log: &RunLog) -> Result<(), LogError> {
        write(log, &format!("INFO second {}", "y".repeat(140)))
    }

    fn manifest_file(dir: &Path) -> PathBuf {
        dir.join(manifest::FILE_NAME)
    }

    /// 轮转因清单被他人动过而被拒绝：新文件原样保留，没有产生轮转，日志不再被修改，本进程进入粘性故障。
    fn assert_rotation_refused(log: &RunLog, dir: &Path, replacement: &[u8]) -> TestResult {
        let active_before = fs::read(dir.join(LOG_FILE_NAME))?;
        let err = trigger_rotation(log).err().ok_or("轮转应被拒绝")?;
        assert!(err.to_string().contains("清单"), "{err}");
        assert_eq!(
            fs::read(manifest_file(dir))?,
            replacement,
            "他人的文件不得被覆盖"
        );
        assert!(!dir.join(rotated_name(1)).exists(), "不得产生轮转文件");
        assert!(!dir.join(manifest::TMP_NAME).exists(), "不得残留临时文件");
        assert_eq!(
            fs::read(dir.join(LOG_FILE_NAME))?,
            active_before,
            "活动日志不得被改动"
        );
        assert!(log.failure().is_some(), "进入粘性故障");
        assert!(write(log, "INFO later").is_err(), "本进程不再写入");
        assert_eq!(fs::read(dir.join(LOG_FILE_NAME))?, active_before);
        Ok(())
    }

    #[test]
    fn rotation_does_not_overwrite_a_manifest_replaced_while_running() -> TestResult {
        // 第四轮独立脚本 live：运行期间原清单被改名保存，原位置写入另一个普通文件。
        let dir = tempfile::tempdir()?;
        let log = log_about_to_rotate(dir.path())?;
        let saved = dir.path().join("manifest.saved");
        fs::rename(manifest_file(dir.path()), &saved)?;
        fs::write(manifest_file(dir.path()), b"different")?;
        assert_rotation_refused(&log, dir.path(), b"different")?;
        assert!(saved.exists(), "原清单未被触碰");

        // 重启后证据不足：不认领，安全降级，且不改动他人的文件。
        drop(log);
        let err = RunLog::open(dir.path(), 300, 5, &[])
            .err()
            .ok_or("应降级")?;
        assert!(!err.to_string().is_empty());
        assert_eq!(fs::read(manifest_file(dir.path()))?, b"different");
        Ok(())
    }

    #[test]
    fn rotation_does_not_recreate_a_manifest_that_was_moved_away() -> TestResult {
        let dir = tempfile::tempdir()?;
        let log = log_about_to_rotate(dir.path())?;
        let saved = dir.path().join("manifest.saved");
        fs::rename(manifest_file(dir.path()), &saved)?;
        let active_before = fs::read(dir.path().join(LOG_FILE_NAME))?;
        let err = trigger_rotation(&log).err().ok_or("轮转应被拒绝")?;
        assert!(err.to_string().contains("已被移走或删除"), "{err}");
        assert!(!manifest_file(dir.path()).exists(), "不得在原位重建清单");
        assert!(!dir.path().join(rotated_name(1)).exists());
        assert_eq!(fs::read(dir.path().join(LOG_FILE_NAME))?, active_before);
        assert!(log.failure().is_some());
        Ok(())
    }

    #[test]
    fn rotation_does_not_overwrite_a_manifest_rewritten_in_place() -> TestResult {
        let dir = tempfile::tempdir()?;
        let log = log_about_to_rotate(dir.path())?;
        rewrite_in_place(&manifest_file(dir.path()), b"{\"half written")?;
        assert_rotation_refused(&log, dir.path(), b"{\"half written")
    }

    #[test]
    fn rotation_does_not_replace_a_manifest_that_became_a_directory_or_gained_a_link() -> TestResult
    {
        let dir = tempfile::tempdir()?;
        let log = log_about_to_rotate(dir.path())?;
        fs::hard_link(manifest_file(dir.path()), dir.path().join("second-name"))?;
        let err = trigger_rotation(&log).err().ok_or("轮转应被拒绝")?;
        assert!(err.to_string().contains("硬链接数为 2"), "{err}");
        assert!(manifest_file(dir.path()).exists() && dir.path().join("second-name").exists());
        assert!(!dir.path().join(rotated_name(1)).exists());

        let dir = tempfile::tempdir()?;
        let log = log_about_to_rotate(dir.path())?;
        fs::remove_file(manifest_file(dir.path()))?;
        fs::create_dir(manifest_file(dir.path()))?;
        let err = trigger_rotation(&log).err().ok_or("轮转应被拒绝")?;
        assert!(err.to_string().contains("不是普通文件"), "{err}");
        assert!(manifest_file(dir.path()).is_dir());
        Ok(())
    }

    #[test]
    fn normal_rotation_and_retention_keep_publishing_through_many_cycles() -> TestResult {
        // 正向对照：没有外部干预时，连续轮转与清退的每一次清单发布都以上一次发布的对象为预期。
        let dir = tempfile::tempdir()?;
        let log = RunLog::open(dir.path(), 200, 2, &[])?;
        for index in 1..=60 {
            write(&log, &format!("INFO event {index} {}", "z".repeat(90)))?;
        }
        assert!(log.failure().is_none());
        let guard = log.sink.lock().unwrap_or_else(PoisonError::into_inner);
        assert!(guard.manifest.rotated.len() <= 2 && !guard.manifest.rotated.is_empty());
        let on_disk = manifest::load(dir.path(), &[])?.ok_or("清单应存在")?;
        assert_eq!(on_disk.manifest, guard.manifest);
        assert_eq!(Some(on_disk.stamp), guard.manifest_stamp);
        Ok(())
    }

    #[test]
    fn the_object_appended_after_rotation_is_verified_before_its_first_append() -> TestResult {
        // 轮转后实际写入的是新对象：旧对象的核验不适用于它。
        let dir = tempfile::tempdir()?;
        let log = log_about_to_rotate(dir.path())?;
        let active = dir.path().join(LOG_FILE_NAME);
        let mut guard = log.sink.lock().unwrap_or_else(PoisonError::into_inner);
        let err = guard
            .append(&format!("INFO second {}", "y".repeat(140)), &mut || {
                // 新对象在建立与首次追加之间失去归属头。
                let _ = rewrite_in_place(&active, b"different");
            })
            .err()
            .ok_or("新对象核验失败时不得追加")?;
        assert!(err.to_string().contains("归属头"), "{err}");
        assert_eq!(
            fs::read(&active)?,
            b"different",
            "不得向失去归属的新对象追加"
        );
        assert!(
            dir.path().join(rotated_name(1)).exists(),
            "旧对象已正常封存"
        );
        Ok(())
    }
}
