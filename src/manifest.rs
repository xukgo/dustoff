//! 运行日志归属清单（格式版本 2）。契约见 docs/design/observability.md#运行日志归属与轮转。
//!
//! 清单保存对象身份、归属令牌、长度、修改时间与单调编号，不保存任何路径或文件名：名称由编号派生，
//! 因此清单内容无法引用日志目录之外的文件，也无法指定任意用户文件作为清退对象。
//! 令牌与日志首行的归属头配对（见 [`crate::ownership`]），是对象身份之外的归属证据。
//! 读取与写入只经固定名称完成；写入使用同目录临时文件，并以重命名替换。
//! 调用方须持有日志目录锁。
//!
//! 对象连续性（修复 L-13）：日志目录锁只协调遵守该锁的进程，清单仍可能被其他程序移走、替换或改写。
//! 因此每次读取与发布都得到一份[`Stamp`]（对象身份、长度、修改时间），发布前核验路径上的对象仍是它：
//! 首次发布用 Unix 硬链接或 Windows 禁止覆盖重命名（目标已存在即失败，不覆盖），已存在时先核验再原子重命名。
//! 核验与重命名之间的极短窗口无法消除（需要同权限进程主动竞争，超出可信本地文件系统边界）；
//! 正常并发变化与此前已发生的替换都会被拒绝，且不覆盖、不删除不属于本次操作的对象。

use std::fs::{self, OpenOptions};
use std::io::{self, BufReader, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};

use crate::ownership::is_valid_token;
use crate::platform::{self, FileIdentity};
use crate::runlog::LogError;

pub const FILE_NAME: &str = "dustoff-log-manifest.json";
pub const TMP_NAME: &str = "dustoff-log-manifest.json.tmp";
const FORMAT: &str = "dustoff-log-manifest";
const VERSION: u32 = 2;

/// 清单登记的活动日志：归属令牌，以及创建完成后才填入的对象身份。
///
/// 只有令牌而没有身份表示“创建意图”：令牌已落盘、文件可能尚未（完整）创建，
/// 中断后的恢复只接受首行归属头令牌与之相符的普通单链接文件。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Active {
    pub token: String,
    #[serde(default)]
    pub dev: Option<u64>,
    #[serde(default)]
    pub ino: Option<u64>,
}

impl Active {
    pub fn claiming(token: String) -> Self {
        Self {
            token,
            dev: None,
            ino: None,
        }
    }

    pub fn registered(token: String, id: FileIdentity) -> Self {
        Self {
            token,
            dev: Some(id.dev),
            ino: Some(id.ino),
        }
    }

    pub fn identity(&self) -> Option<FileIdentity> {
        match (self.dev, self.ino) {
            (Some(dev), Some(ino)) => Some(FileIdentity { dev, ino }),
            _ => None,
        }
    }
}

/// 已封存的轮转文件（或其轮转意图）：编号、身份、归属令牌、长度与修改时间。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Sealed {
    pub seq: u64,
    pub dev: u64,
    pub ino: u64,
    pub len: u64,
    pub mtime_s: u64,
    pub mtime_ns: u32,
    pub token: String,
}

impl Sealed {
    pub fn identity(&self) -> FileIdentity {
        FileIdentity {
            dev: self.dev,
            ino: self.ino,
        }
    }
}

/// 归属清单。字段均为必填或显式可空；未知字段一律拒绝。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub format: String,
    pub version: u32,
    pub next_seq: u64,
    #[serde(default)]
    pub active: Option<Active>,
    #[serde(default)]
    pub pending: Option<Sealed>,
    pub rotated: Vec<Sealed>,
}

/// 不支持的清单版本的诊断。版本 1 是未发布的旧格式：不迁移、不改写，给出人工处理建议。
fn unsupported_version(version: u32) -> String {
    if version == 1 {
        format!(
            "清单为版本 1（旧格式），本版本（版本 {VERSION}）不自动迁移、改写、认领或删除它及其日志文件；\
             日志功能按失效规则降级，预演继续。人工处理：确认其中的 dustoff.log* 确由 Dustoff 生成后，\
             自行移走或删除 {FILE_NAME} 与这些日志文件，下次运行将建立版本 {VERSION} 清单与新的活动日志"
        )
    } else {
        format!("版本 {version} 不受支持（本程序只支持版本 {VERSION}）")
    }
}

impl Manifest {
    /// 空清单：尚无登记的活动日志，下一编号为 1。
    pub fn new() -> Self {
        Self {
            format: FORMAT.into(),
            version: VERSION,
            next_seq: 1,
            active: None,
            pending: None,
            rotated: Vec::new(),
        }
    }

    /// 结构校验：格式与版本、令牌格式、编号范围与严格递增、意图与记录不冲突。
    pub fn validate(&self) -> Result<(), String> {
        if self.format != FORMAT {
            return Err(format!("格式标识 {} 不受支持", self.format));
        }
        if self.version != VERSION {
            return Err(unsupported_version(self.version));
        }
        if self.next_seq < 1 {
            return Err("next_seq 必须不小于 1".into());
        }
        if let Some(active) = &self.active {
            if !is_valid_token(&active.token) {
                return Err("活动日志令牌格式非法".into());
            }
            if active.dev.is_some() != active.ino.is_some() {
                return Err("活动日志身份必须同时给出 dev 与 ino，或同时省略".into());
            }
        }
        let mut previous = 0u64;
        for record in &self.rotated {
            if record.seq <= previous || record.seq >= self.next_seq {
                return Err("轮转记录编号非法或未严格递增".into());
            }
            if !is_valid_token(&record.token) {
                return Err("轮转记录令牌格式非法".into());
            }
            previous = record.seq;
        }
        if let Some(pending) = &self.pending {
            if pending.seq < 1 || pending.seq >= self.next_seq {
                return Err("轮转意图编号非法".into());
            }
            if !is_valid_token(&pending.token) {
                return Err("轮转意图令牌格式非法".into());
            }
            if self.rotated.iter().any(|record| record.seq == pending.seq) {
                return Err("轮转意图与已记录编号重复".into());
            }
        }
        Ok(())
    }
}

impl Default for Manifest {
    fn default() -> Self {
        Self::new()
    }
}

/// 仅读取格式与版本，用于结构不符时给出旧版本诊断；其余字段被忽略。
#[derive(Deserialize)]
struct Probe {
    format: String,
    version: u32,
}

fn unsafe_at(path: &Path, reason: String) -> LogError {
    LogError::Unsafe {
        path: path.to_path_buf(),
        reason,
    }
}

/// 磁盘上一个普通文件的对象证据：身份、长度与修改时间。
///
/// 只凭 `dev`/`ino` 不足以证明对象连续：对象被删除后编号可能被他人新建的文件复用。
/// 与长度、修改时间一起比较，复用者的修改时间是它被创建的时刻，不会与登记值相同；
/// 原地截断或改写也会改变长度或修改时间。这是对正常变化的检测，不是对伪造时间戳的防御。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stamp {
    id: FileIdentity,
    len: u64,
    mtime: SystemTime,
}

impl Stamp {
    fn of(id: FileIdentity, meta: &fs::Metadata) -> io::Result<Self> {
        Ok(Self {
            id,
            len: meta.len(),
            mtime: meta.modified()?,
        })
    }

    /// 所持句柄对应的对象。
    fn of_file(file: &fs::File) -> io::Result<Self> {
        Self::of(platform::identity_of_file(file)?, &file.metadata()?)
    }

    /// 路径上当前的对象（不跟随链接）；缺失返回 `None`，不是普通文件或链接数不为 1 时返回原因。
    fn at(path: &Path) -> io::Result<Result<Option<Self>, String>> {
        let Some(meta) = platform::symlink_meta_opt(path)? else {
            return Ok(Ok(None));
        };
        if !meta.is_file() {
            return Ok(Err("不是普通文件（为目录、链接或其他对象）".into()));
        }
        let links = platform::link_count_at(path)?;
        if links != 1 {
            return Ok(Err(format!("硬链接数为 {links}，要求恰为 1")));
        }
        Ok(Ok(Some(Self::of(platform::identity_at(path)?, &meta)?)))
    }
}

/// 成功读取的清单及其对象证据。后续发布以此为“预期的当前对象”。
#[derive(Debug)]
pub struct Loaded {
    pub manifest: Manifest,
    pub stamp: Stamp,
}

/// 路径上的对象是否仍是预期：`None` 预期缺失，`Some` 预期恰为该对象。
fn check_expected(path: &Path, expect: Option<Stamp>) -> Result<(), LogError> {
    let found = Stamp::at(path).map_err(|source| LogError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    match (expect, found) {
        (None, Ok(None)) => Ok(()),
        (None, _) => Err(unsafe_at(
            path,
            "清单在本进程确认其不存在之后被他人创建，不覆盖，不修改".into(),
        )),
        (Some(_), Ok(None)) => Err(unsafe_at(
            path,
            "清单已被移走或删除，不重建（无法证明目标位置没有他人的文件），不修改".into(),
        )),
        (Some(_), Err(reason)) => Err(unsafe_at(path, format!("清单已被替换: {reason}，不覆盖，不修改"))),
        (Some(expected), Ok(Some(current))) if expected == current => Ok(()),
        (Some(_), Ok(Some(_))) => Err(unsafe_at(
            path,
            "清单已不是本进程上次读取或发布的对象，或其内容已被改写（身份、长度或修改时间不符），不覆盖，不修改"
                .into(),
        )),
    }
}

/// 读取清单。不存在时返回 `None`。存在但无法据以决策时返回错误，且不修改该文件。
///
/// 资源约束：清单以句柄打开，先核验句柄对象（普通文件、身份、单链接）再解析，解析为流式读取，
/// 不把整个文件一次性载入内存。非 JSON 或超大无效输入在第一个错误处即被拒绝。
/// 不设大小上限：内存开销与合法记录数线性相关，结构约束由反序列化与 `validate` 承担。
///
/// `reserved` 为不得与清单共享对象的既有运行文件（配置、历史、两把锁）及其身份。
pub fn load(dir: &Path, reserved: &[(PathBuf, FileIdentity)]) -> Result<Option<Loaded>, LogError> {
    let path = dir.join(FILE_NAME);
    match platform::symlink_meta_opt(&path) {
        Ok(None) => return Ok(None),
        Ok(Some(meta)) if !meta.is_file() => {
            return Err(unsafe_at(&path, "清单不是普通文件".into()));
        }
        Ok(Some(_)) => {}
        Err(source) => return Err(LogError::Io { path, source }),
    }
    let mut options = OpenOptions::new();
    options.read(true);
    let file = platform::open_no_follow(&path, options).map_err(|source| LogError::Io {
        path: path.clone(),
        source,
    })?;
    let meta = file.metadata().map_err(|source| LogError::Io {
        path: path.clone(),
        source,
    })?;
    if !meta.is_file() {
        return Err(unsafe_at(&path, "清单不是普通文件".into()));
    }
    let id = platform::identity_of_file(&file).map_err(|err| unsafe_at(&path, err.to_string()))?;
    if let Some((other, _)) = reserved.iter().find(|(_, reserved)| *reserved == id) {
        return Err(unsafe_at(
            &path,
            format!("与运行文件 {} 指向同一对象", other.display()),
        ));
    }
    let links =
        platform::link_count_of_file(&file).map_err(|err| unsafe_at(&path, err.to_string()))?;
    if links != 1 {
        return Err(unsafe_at(&path, format!("硬链接数为 {links}，要求恰为 1")));
    }
    let mut file = file;
    let manifest: Manifest = match serde_json::from_reader(BufReader::new(&file)) {
        Ok(manifest) => manifest,
        Err(err) if err.is_io() => {
            return Err(LogError::Io {
                path,
                source: io::Error::from(err),
            });
        }
        Err(err) => return Err(unsafe_at(&path, describe_parse_failure(&mut file, &err))),
    };
    manifest
        .validate()
        .map_err(|reason| unsafe_at(&path, reason))?;
    // 证据取自读取所用的同一个句柄；读取期间被改写则不接受。
    let stamp = Stamp::of_file(&file).map_err(|source| LogError::Io {
        path: path.clone(),
        source,
    })?;
    if stamp
        != Stamp::of(id, &meta).map_err(|source| LogError::Io {
            path: path.clone(),
            source,
        })?
    {
        return Err(unsafe_at(&path, "清单在读取期间被改写".into()));
    }
    Ok(Some(Loaded { manifest, stamp }))
}

/// 结构不符时重读格式与版本：属于旧版本或未知版本的清单给出对应诊断，否则报告解析错误。
fn describe_parse_failure(file: &mut fs::File, err: &serde_json::Error) -> String {
    let probe = file
        .seek(SeekFrom::Start(0))
        .ok()
        .and_then(|_| serde_json::from_reader::<_, Probe>(BufReader::new(&*file)).ok());
    match probe {
        Some(probe) if probe.format == FORMAT && probe.version != VERSION => {
            unsupported_version(probe.version)
        }
        _ => format!("无法解析: {err}"),
    }
}

/// 发布流程中的测试观察点，见 [`store_with`]。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    /// 临时文件已写入并同步，尚未核验。
    Written,
    /// 目标与临时文件均已核验通过，即将发布。
    Verified,
}

/// 发布清单并返回新对象的证据。`expect` 是本进程认定的目标当前状态：
/// `None` 表示读取时清单不存在，`Some` 表示读取或上次发布得到的对象。
///
/// 发布前核验目标仍符合预期，且临时路径仍是本次创建的对象；任一不符即失败，
/// 不覆盖目标，也不删除不属于本次操作的对象（临时文件被替换时原样保留并报告）。
pub fn store(dir: &Path, manifest: &Manifest, expect: Option<Stamp>) -> Result<Stamp, LogError> {
    store_with(dir, manifest, expect, &mut |_| {})
}

/// [`store`] 的实现，带观察点。注入点的理由（ai-coding-constraints 第五节第 2 条）：
/// 临时文件在发布前被替换只能在写入与重命名之间发生，本地夹具无法稳定地制造这一时序，
/// 因此仅以这一个函数参数作为测试接缝，生产路径传入空操作；不引入 trait。
fn store_with(
    dir: &Path,
    manifest: &Manifest,
    expect: Option<Stamp>,
    observe: &mut dyn FnMut(Stage),
) -> Result<Stamp, LogError> {
    let path = dir.join(FILE_NAME);
    let tmp = dir.join(TMP_NAME);
    let io_at = |path: &Path| {
        let path = path.to_path_buf();
        move |source| LogError::Io { path, source }
    };
    let bytes = serde_json::to_vec_pretty(manifest)
        .map_err(|err| unsafe_at(&path, format!("无法序列化: {err}")))?;
    // 先核验：目标已不符合预期时不创建临时文件。
    check_expected(&path, expect)?;

    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    let mut file = platform::open_no_follow(&tmp, options).map_err(io_at(&tmp))?;
    // 独占创建得到的对象身份：句柄持有期间其编号不会被复用。
    let created = platform::identity_of_file(&file).map_err(io_at(&tmp))?;
    let written = file.write_all(&bytes).and_then(|()| file.sync_all());
    if let Err(source) = written {
        return Err(discard_own_temp(
            &tmp,
            created,
            None,
            LogError::Io {
                path: tmp.clone(),
                source,
            },
        ));
    }
    let stamp = match Stamp::of_file(&file) {
        Ok(stamp) => stamp,
        Err(source) => {
            return Err(discard_own_temp(
                &tmp,
                created,
                None,
                LogError::Io {
                    path: tmp.clone(),
                    source,
                },
            ));
        }
    };
    drop(file);

    observe(Stage::Written);
    // 发布前最后一次核验：临时路径仍是本次创建的对象，目标仍符合预期。
    if let Err(err) = verify_temp(&tmp, stamp).and_then(|()| check_expected(&path, expect)) {
        // 临时文件若仍是本次创建的对象则清理，否则保留。
        return Err(discard_own_temp(&tmp, created, Some(stamp), err));
    }
    observe(Stage::Verified);

    let published = match expect {
        None => {
            #[cfg(unix)]
            let result = fs::hard_link(&tmp, &path);
            #[cfg(windows)]
            let result = platform::publish_new_manifest(&tmp, &path);
            result.map_err(|source| {
                if source.kind() == io::ErrorKind::AlreadyExists {
                    unsafe_at(&path, "清单在发布瞬间被他人创建，不覆盖，不修改".into())
                } else {
                    LogError::Io {
                        path: path.clone(),
                        source,
                    }
                }
            })
        }
        Some(_) => fs::rename(&tmp, &path).map_err(io_at(&path)),
    };
    if let Err(err) = published {
        return Err(discard_own_temp(&tmp, created, Some(stamp), err));
    }
    #[cfg(unix)]
    if expect.is_none() {
        // 硬链接发布后临时名称仍在：核验它仍是本次的对象再移除，否则保留。
        let removed = verify_temp_links(&tmp, stamp)
            .and_then(|()| fs::remove_file(&tmp).map_err(io_at(&tmp)));
        if let Err(err) = removed {
            return Err(unsafe_at(
                &path,
                format!("清单已发布，但临时名称未能移除，后续将因链接数不符而降级: {err}"),
            ));
        }
    }
    // 发布后复核：路径上的对象就是刚发布的那一个。
    match Stamp::at(&path).map_err(io_at(&path))? {
        Ok(Some(current)) if current == stamp => {}
        _ => {
            return Err(unsafe_at(
                &path,
                "清单发布后路径上的对象与刚发布的不符（发布期间被他人替换），停止修改".into(),
            ));
        }
    }
    sync_directory(dir)?;
    Ok(stamp)
}

/// 临时路径仍是本次创建、写入并同步的对象（单链接）。
fn verify_temp(tmp: &Path, stamp: Stamp) -> Result<(), LogError> {
    match Stamp::at(tmp).map_err(|source| LogError::Io {
        path: tmp.to_path_buf(),
        source,
    })? {
        Ok(Some(current)) if current == stamp => Ok(()),
        Ok(None) => Err(unsafe_at(tmp, "临时文件在发布前消失".into())),
        Ok(Some(_)) => Err(unsafe_at(
            tmp,
            "临时文件在发布前被替换或改写，不发布，原样保留".into(),
        )),
        Err(reason) => Err(unsafe_at(
            tmp,
            format!("临时文件在发布前被替换: {reason}，不发布，原样保留"),
        )),
    }
}

/// 硬链接发布后，临时名称与清单是同一对象（链接数为 2）。
#[cfg(unix)]
fn verify_temp_links(tmp: &Path, stamp: Stamp) -> Result<(), LogError> {
    let meta = platform::symlink_meta_opt(tmp)
        .map_err(|source| LogError::Io {
            path: tmp.to_path_buf(),
            source,
        })?
        .ok_or_else(|| unsafe_at(tmp, "临时名称在发布后消失".into()))?;
    let id = platform::identity_at(tmp).map_err(|err| unsafe_at(tmp, err.to_string()))?;
    if meta.is_file() && Stamp::of(id, &meta).is_ok_and(|current| current == stamp) {
        Ok(())
    } else {
        Err(unsafe_at(tmp, "临时名称在发布后被替换，保留不删除".into()))
    }
}

/// 失败后清理本次创建的临时文件。只有路径上仍是本次创建的对象才删除；
/// 已被替换或无法确认时保留并在错误中说明，不删除不属于本次操作的对象。
/// `stamp` 在写入完成前为 `None`，此时只能依据创建时的对象身份。
fn discard_own_temp(
    tmp: &Path,
    created: FileIdentity,
    stamp: Option<Stamp>,
    error: LogError,
) -> LogError {
    let ours = match stamp {
        Some(stamp) => Stamp::at(tmp).is_ok_and(|found| matches!(found, Ok(Some(c)) if c == stamp)),
        None => platform::identity_at(tmp).is_ok_and(|id| id == created),
    };
    if !ours {
        return LogError::Unsafe {
            path: tmp.to_path_buf(),
            reason: format!("{error}；临时文件已不是本次创建的对象，保留不删除"),
        };
    }
    match fs::remove_file(tmp) {
        Ok(()) => error,
        Err(cleanup) => LogError::Unsafe {
            path: tmp.to_path_buf(),
            reason: format!("{error}；临时文件也无法删除: {cleanup}"),
        },
    }
}

#[cfg(unix)]
fn sync_directory(dir: &Path) -> Result<(), LogError> {
    let handle = fs::File::open(dir).map_err(|source| LogError::Io {
        path: dir.to_path_buf(),
        source,
    })?;
    handle.sync_all().map_err(|source| LogError::Io {
        path: dir.to_path_buf(),
        source,
    })
}

/// Windows 无法对目录同步；残留风险记入测试追踪的缺口清单。
#[cfg(not(unix))]
fn sync_directory(_dir: &Path) -> Result<(), LogError> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKEN_A: &str = "0123456789abcdef0123456789abcdef";
    const TOKEN_B: &str = "fedcba9876543210fedcba9876543210";

    fn sealed(seq: u64, token: &str) -> Sealed {
        Sealed {
            seq,
            dev: 1,
            ino: 9,
            len: 10,
            mtime_s: 100,
            mtime_ns: 5,
            token: token.into(),
        }
    }

    fn sample() -> Manifest {
        Manifest {
            format: FORMAT.into(),
            version: VERSION,
            next_seq: 4,
            active: Some(Active::registered(
                TOKEN_A.into(),
                FileIdentity { dev: 1, ino: 2 },
            )),
            pending: None,
            rotated: vec![sealed(2, TOKEN_B)],
        }
    }

    #[test]
    fn round_trip_preserves_every_field() -> Result<(), Box<dyn std::error::Error>> {
        let manifest = sample();
        let text = serde_json::to_string(&manifest)?;
        let back: Manifest = serde_json::from_str(&text)?;
        assert_eq!(back, manifest);
        back.validate()?;
        Ok(())
    }

    #[test]
    fn unknown_fields_and_path_fields_are_rejected() {
        let text = r#"{"format":"dustoff-log-manifest","version":2,"next_seq":1,
            "rotated":[],"path":"/etc/passwd"}"#;
        assert!(serde_json::from_str::<Manifest>(text).is_err());
        let text = format!(
            r#"{{"format":"dustoff-log-manifest","version":2,"next_seq":2,
            "rotated":[{{"seq":1,"name":"../x","dev":1,"ino":1,"len":0,"mtime_s":0,"mtime_ns":0,"token":"{TOKEN_A}"}}]}}"#
        );
        assert!(serde_json::from_str::<Manifest>(&text).is_err());
    }

    #[test]
    fn unknown_format_or_version_is_invalid() {
        let mut manifest = sample();
        manifest.version = 3;
        assert!(manifest.validate().is_err());
        let mut manifest = sample();
        manifest.format = "other".into();
        assert!(manifest.validate().is_err());
    }

    #[test]
    fn version_one_is_refused_with_manual_guidance() {
        let mut manifest = sample();
        manifest.version = 1;
        let reason = manifest.validate().err().unwrap_or_default();
        assert!(reason.contains("版本 1"), "{reason}");
        assert!(reason.contains("不自动迁移"), "{reason}");
        assert!(reason.contains("人工处理"), "{reason}");
    }

    #[test]
    fn malformed_tokens_and_partial_identity_are_invalid() {
        for bad in [
            "",
            "short",
            "0123456789ABCDEF0123456789ABCDEF",
            "g123456789abcdef0123456789abcdef",
        ] {
            let mut manifest = sample();
            manifest.active = Some(Active::claiming(bad.into()));
            assert!(manifest.validate().is_err(), "活动令牌 {bad:?} 应被拒绝");
            let mut manifest = sample();
            manifest.rotated[0].token = bad.into();
            assert!(manifest.validate().is_err(), "轮转令牌 {bad:?} 应被拒绝");
        }
        let mut manifest = sample();
        manifest.active = Some(Active {
            token: TOKEN_A.into(),
            dev: Some(1),
            ino: None,
        });
        assert!(manifest.validate().is_err(), "身份必须成对出现");
        let mut manifest = sample();
        manifest.active = Some(Active::claiming(TOKEN_A.into()));
        assert!(manifest.validate().is_ok(), "创建意图（仅令牌）合法");
    }

    #[test]
    fn sequence_rules_are_enforced() {
        let mut manifest = sample();
        manifest.next_seq = 0;
        assert!(manifest.validate().is_err(), "next_seq 不得为 0");

        let mut manifest = sample();
        manifest.next_seq = 2;
        assert!(manifest.validate().is_err(), "记录编号不得不小于 next_seq");

        let mut manifest = sample();
        let duplicate = manifest.rotated[0].clone();
        manifest.rotated.push(duplicate);
        assert!(manifest.validate().is_err(), "编号必须严格递增");

        let mut manifest = sample();
        manifest.pending = Some(sealed(2, TOKEN_A));
        assert!(manifest.validate().is_err(), "意图不得与已记录编号重复");
    }

    // ---- 对象连续性（L-13） -------------------------------------------------

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn manifest_path(dir: &Path) -> PathBuf {
        dir.join(FILE_NAME)
    }

    fn reason(err: &LogError) -> String {
        err.to_string()
    }

    /// 在临时目录里发布一份清单并返回其证据。
    fn published(dir: &Path) -> Result<Stamp, LogError> {
        store(dir, &Manifest::new(), None)
    }

    fn assert_untouched(path: &Path, expected: &[u8]) -> TestResult {
        assert_eq!(fs::read(path)?, expected, "{} 的字节被改动", path.display());
        Ok(())
    }

    fn assert_no_temp(dir: &Path) {
        assert!(!dir.join(TMP_NAME).exists(), "不应残留临时文件");
    }

    #[test]
    fn first_publication_and_consecutive_publications_keep_continuity() -> TestResult {
        let dir = tempfile::tempdir()?;
        let mut stamp = published(dir.path())?;
        let loaded = load(dir.path(), &[])?.ok_or("应已发布")?;
        assert_eq!(loaded.stamp, stamp, "读取得到的证据与发布得到的证据一致");
        let mut manifest = loaded.manifest;
        for next_seq in 2..6 {
            manifest.next_seq = next_seq;
            stamp = store(dir.path(), &manifest, Some(stamp))?;
            assert_eq!(load(dir.path(), &[])?.ok_or("应存在")?.stamp, stamp);
        }
        assert_no_temp(dir.path());
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn first_publication_preserves_identity_on_long_windows_paths() -> TestResult {
        use std::os::windows::ffi::OsStrExt;

        let dir = tempfile::tempdir()?;
        let root = dir
            .path()
            .join("构建日志".repeat(32))
            .join("manifest".repeat(16));
        fs::create_dir_all(&root)?;
        assert!(manifest_path(&root).as_os_str().encode_wide().count() > 260);
        let mut before = None;
        let first = store_with(&root, &Manifest::new(), None, &mut |stage| {
            if stage == Stage::Verified {
                before = Some(platform::identity_at(&root.join(TMP_NAME)));
            }
        })?;
        assert_eq!(before.ok_or("缺少发布前身份")??, first.id);
        assert_no_temp(&root);
        let next = store(&root, &Manifest::new(), Some(first))?;
        assert_eq!(load(&root, &[])?.ok_or("清单缺失")?.stamp, next);
        assert_no_temp(&root);
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn first_publication_stops_on_windows_sharing_conflict() -> TestResult {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;

        let dir = tempfile::tempdir()?;
        let tmp = dir.path().join(TMP_NAME);
        let mut held = None;
        let result = store_with(dir.path(), &Manifest::new(), None, &mut |stage| {
            if stage == Stage::Verified {
                held = Some(
                    OpenOptions::new()
                        .read(true)
                        .share_mode(FILE_SHARE_READ)
                        .open(&tmp),
                );
            }
        });
        let handle = held.ok_or("未执行占用夹具")??;
        let err = result.err().ok_or("共享冲突应阻止发布")?;
        assert!(reason(&err).contains("临时文件也无法删除"), "{err}");
        assert!(platform::symlink_meta_opt(&manifest_path(dir.path()))?.is_none());
        assert_eq!(
            platform::identity_of_file(&handle)?,
            platform::identity_at(&tmp)?
        );
        Ok(())
    }

    #[test]
    fn first_publication_never_overwrites_a_file_that_appeared_after_absence_was_observed()
    -> TestResult {
        let dir = tempfile::tempdir()?;
        fs::write(manifest_path(dir.path()), b"different")?;
        let err = store(dir.path(), &Manifest::new(), None)
            .err()
            .ok_or("应拒绝")?;
        assert!(reason(&err).contains("被他人创建"), "{err}");
        assert_untouched(&manifest_path(dir.path()), b"different")?;
        assert_no_temp(dir.path());
        Ok(())
    }

    #[test]
    fn first_publication_is_atomic_against_a_file_created_just_before_publishing() -> TestResult {
        // 核验之后、发布之前目标被抢先创建：首次发布失败，不覆盖。
        let dir = tempfile::tempdir()?;
        let target = manifest_path(dir.path());
        let err = store_with(dir.path(), &Manifest::new(), None, &mut |stage| {
            if stage == Stage::Verified {
                let _ = fs::write(&target, b"intruder");
            }
        })
        .err()
        .ok_or("应拒绝")?;
        assert!(reason(&err).contains("发布瞬间被他人创建"), "{err}");
        assert_untouched(&target, b"intruder")?;
        assert_no_temp(dir.path());
        Ok(())
    }

    #[test]
    fn a_manifest_moved_away_is_not_recreated() -> TestResult {
        let dir = tempfile::tempdir()?;
        let stamp = published(dir.path())?;
        let saved = dir.path().join("saved");
        fs::rename(manifest_path(dir.path()), &saved)?;
        let err = store(dir.path(), &Manifest::new(), Some(stamp))
            .err()
            .ok_or("应拒绝")?;
        assert!(reason(&err).contains("已被移走或删除"), "{err}");
        assert!(!manifest_path(dir.path()).exists(), "不得在原位重建");
        assert!(saved.exists());
        assert_no_temp(dir.path());
        Ok(())
    }

    #[test]
    fn a_manifest_replaced_by_another_regular_file_is_not_overwritten() -> TestResult {
        let dir = tempfile::tempdir()?;
        let stamp = published(dir.path())?;
        let saved = dir.path().join("saved");
        fs::rename(manifest_path(dir.path()), &saved)?;
        fs::write(manifest_path(dir.path()), b"different")?;
        let err = store(dir.path(), &Manifest::new(), Some(stamp))
            .err()
            .ok_or("应拒绝")?;
        assert!(
            reason(&err).contains("已不是本进程上次读取或发布的对象"),
            "{err}"
        );
        assert_untouched(&manifest_path(dir.path()), b"different")?;
        assert!(saved.exists(), "原清单未被触碰");
        assert_no_temp(dir.path());
        Ok(())
    }

    #[test]
    fn a_manifest_replaced_by_a_directory_or_extra_hard_link_is_not_replaced() -> TestResult {
        let dir = tempfile::tempdir()?;
        let stamp = published(dir.path())?;
        let other = dir.path().join("other-name");
        fs::hard_link(manifest_path(dir.path()), &other)?;
        let err = store(dir.path(), &Manifest::new(), Some(stamp))
            .err()
            .ok_or("应拒绝")?;
        assert!(reason(&err).contains("硬链接数为 2"), "{err}");
        assert!(other.exists() && manifest_path(dir.path()).exists());
        fs::remove_file(&other)?;

        fs::remove_file(manifest_path(dir.path()))?;
        fs::create_dir(manifest_path(dir.path()))?;
        let err = store(dir.path(), &Manifest::new(), Some(stamp))
            .err()
            .ok_or("应拒绝")?;
        assert!(reason(&err).contains("不是普通文件"), "{err}");
        assert!(manifest_path(dir.path()).is_dir());
        assert_no_temp(dir.path());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn a_manifest_replaced_by_a_symbolic_link_is_not_followed_or_replaced() -> TestResult {
        let dir = tempfile::tempdir()?;
        let stamp = published(dir.path())?;
        let victim = dir.path().join("victim");
        fs::write(&victim, b"user data")?;
        fs::remove_file(manifest_path(dir.path()))?;
        std::os::unix::fs::symlink(&victim, manifest_path(dir.path()))?;
        let err = store(dir.path(), &Manifest::new(), Some(stamp))
            .err()
            .ok_or("应拒绝")?;
        assert!(reason(&err).contains("不是普通文件"), "{err}");
        assert_untouched(&victim, b"user data")?;
        assert!(
            fs::symlink_metadata(manifest_path(dir.path()))?
                .file_type()
                .is_symlink()
        );
        assert_no_temp(dir.path());
        Ok(())
    }

    #[test]
    fn in_place_truncation_and_rewrite_of_the_same_object_are_detected() -> TestResult {
        // 对象编号不变（原地改写）时，仅凭 dev/ino 不足以证明连续：长度与修改时间一并比较。
        let dir = tempfile::tempdir()?;
        let stamp = published(dir.path())?;
        let path = manifest_path(dir.path());
        let original = fs::read(&path)?;

        // 原地截断。
        fs::OpenOptions::new().write(true).open(&path)?.set_len(3)?;
        let err = store(dir.path(), &Manifest::new(), Some(stamp))
            .err()
            .ok_or("应拒绝")?;
        assert!(reason(&err).contains("长度或修改时间不符"), "{err}");
        assert_eq!(fs::read(&path)?.len(), 3, "不覆盖被改写的清单");

        // 同长度改写，并把修改时间改回另一个时刻（内核时间戳粒度可能使两次写入同刻，显式区分）。
        fs::write(&path, &original)?;
        let same_object = fs::OpenOptions::new().write(true).open(&path)?;
        same_object.set_modified(stamp.mtime + std::time::Duration::from_secs(5))?;
        drop(same_object);
        let mut rewritten = original.clone();
        rewritten[0] = b'[';
        let same_object = fs::OpenOptions::new().write(true).open(&path)?;
        std::io::Write::write_all(&mut &same_object, &rewritten)?;
        same_object.set_modified(stamp.mtime + std::time::Duration::from_secs(9))?;
        drop(same_object);
        let err = store(dir.path(), &Manifest::new(), Some(stamp))
            .err()
            .ok_or("应拒绝")?;
        assert!(reason(&err).contains("长度或修改时间不符"), "{err}");
        assert_untouched(&path, &rewritten)?;
        assert_no_temp(dir.path());
        Ok(())
    }

    #[test]
    fn a_temporary_file_replaced_before_publishing_is_neither_published_nor_deleted() -> TestResult
    {
        let dir = tempfile::tempdir()?;
        let stamp = published(dir.path())?;
        let before = fs::read(manifest_path(dir.path()))?;
        let tmp = dir.path().join(TMP_NAME);
        let err = store_with(dir.path(), &Manifest::new(), Some(stamp), &mut |stage| {
            if stage == Stage::Written {
                let _ = fs::remove_file(&tmp);
                let _ = fs::write(&tmp, b"intruder");
            }
        })
        .err()
        .ok_or("应拒绝")?;
        assert!(reason(&err).contains("被替换"), "{err}");
        assert_untouched(&manifest_path(dir.path()), &before)?;
        assert_untouched(&tmp, b"intruder")?;
        Ok(())
    }

    #[test]
    fn a_failed_publication_removes_only_its_own_temporary_file() -> TestResult {
        let dir = tempfile::tempdir()?;
        let stamp = published(dir.path())?;
        let tmp = dir.path().join(TMP_NAME);
        let path = manifest_path(dir.path());

        // 对照：目标在核验之后变成目录，重命名失败；临时文件仍是本次创建的对象，被清理。
        let err = store_with(dir.path(), &Manifest::new(), Some(stamp), &mut |stage| {
            if stage == Stage::Verified {
                let _ = fs::remove_file(&path);
                let _ = fs::create_dir(&path);
            }
        })
        .err()
        .ok_or("应失败")?;
        assert!(path.is_dir(), "{err}");
        assert_no_temp(dir.path());

        // 同样的失败，但临时路径此时已被他人对象替换：不得删除它。
        fs::remove_dir(&path)?;
        let stamp = published(dir.path())?;
        let err = store_with(dir.path(), &Manifest::new(), Some(stamp), &mut |stage| {
            if stage == Stage::Verified {
                let _ = fs::remove_file(&path);
                let _ = fs::create_dir(&path);
                let _ = fs::remove_file(&tmp);
                let _ = fs::write(&tmp, b"intruder");
            }
        })
        .err()
        .ok_or("应失败")?;
        assert!(reason(&err).contains("保留不删除"), "{err}");
        assert_untouched(&tmp, b"intruder")?;
        assert!(path.is_dir());
        Ok(())
    }

    #[test]
    fn a_leftover_temporary_file_still_blocks_publication_without_being_deleted() -> TestResult {
        let dir = tempfile::tempdir()?;
        let stamp = published(dir.path())?;
        let tmp = dir.path().join(TMP_NAME);
        fs::write(&tmp, b"someone else's file")?;
        assert!(store(dir.path(), &Manifest::new(), Some(stamp)).is_err());
        assert_untouched(&tmp, b"someone else's file")?;
        Ok(())
    }
}
