//! 完整预演评估：身份核验、保护子树、活跃度与体积、构建锁探测、硬链接最后链接计量。
//!
//! 本模块只读：不修改产物、属性或历史。构建锁探测只以只读方式打开已存在的锁文件，
//! 获取后立即释放，从不创建或改写锁文件。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::OsStr;
use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use crate::config::Snapshot;
use crate::discovery::{Candidate, is_excluded, read_entries};
use crate::platform::{self, FileIdentity, LockProbe};
use crate::project::EntryKind;

/// 活跃构建锁文件名（候选允许检查范围内的根部与子目录均探测）。
pub const BUILD_LOCK_NAMES: [&str; 3] =
    [".cargo-lock", ".cargo-build-lock", ".cargo-artifact-lock"];

/// 正常跳过的原因，不影响退出码（局部故障见 [`Verdict::Failed`]）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkipKind {
    Marker,
    Protected,
    Locked,
    Identity,
    Cooldown,
    NotExpired,
    NothingToDelete,
}

impl SkipKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Marker => "豁免标记",
            Self::Protected => "受保护",
            Self::Locked => "构建锁占用",
            Self::Identity => "身份变化",
            Self::Cooldown => "安全冷却期内",
            Self::NotExpired => "未达闲置阈值",
            Self::NothingToDelete => "仅余保护内容",
        }
    }
}

/// 一个合格候选的预演计划。
#[derive(Debug, Clone)]
pub struct Plan {
    pub idle: Duration,
    pub threshold: Duration,
    pub estimated_bytes: u64,
    /// 因保护而保留的子树或文件（路径与原因）。非空即为选择性清理。
    pub preserved: Vec<(PathBuf, &'static str)>,
}

impl Plan {
    pub fn is_partial(&self) -> bool {
        !self.preserved.is_empty()
    }
}

#[derive(Debug, Clone)]
pub enum Verdict {
    Eligible(Plan),
    Skipped {
        kind: SkipKind,
        reason: String,
    },
    /// 局部故障（退出码 2）：该候选无法被可靠判定。
    Failed {
        reason: String,
    },
}

/// 一个候选及其裁定。
#[derive(Debug, Clone)]
pub struct Outcome {
    pub candidate: Candidate,
    pub verdict: Verdict,
}

/// 本轮运行文件的保护集合：词法路径与（若存在）对象身份。
#[derive(Debug, Default)]
pub struct ProtectedSet {
    paths: HashSet<PathBuf>,
    ids: HashSet<FileIdentity>,
}

impl ProtectedSet {
    pub fn build(snap: &Snapshot) -> Result<Self, String> {
        let mut set = Self::default();
        for path in snap.protected_run_files() {
            match platform::symlink_meta_opt(&path) {
                Ok(Some(meta)) if meta.is_file() => {
                    let id = platform::identity(&meta)
                        .map_err(|err| format!("{}: {err}", path.display()))?;
                    set.ids.insert(id);
                }
                Ok(_) => {}
                Err(err) => return Err(format!("无法核实运行文件 {}: {err}", path.display())),
            }
            set.paths.insert(path);
        }
        Ok(set)
    }
}

/// 同一文件对象的硬链接计量状态（跨候选累计，仅在候选合格时提交）。
#[derive(Debug, Default)]
pub struct LinkAccounting {
    covered: HashMap<FileIdentity, LinkState>,
}

#[derive(Debug, Clone, Copy)]
struct LinkState {
    nlink: u64,
    covered: u64,
}

/// 暂存的链接计量更新：对象身份、链接数、已覆盖计数。
type LinkUpdate = (FileIdentity, u64, u64);

#[derive(Debug, Clone, Copy)]
struct FileUse {
    id: FileIdentity,
    nlink: u64,
    len: u64,
}

/// 对全部候选顺序评估。顺序决定硬链接长度归属，故调用方应传入确定的顺序。
pub fn evaluate_all(
    snap: &Snapshot,
    candidates: Vec<Candidate>,
    protected: &ProtectedSet,
    now: SystemTime,
) -> Vec<Outcome> {
    let mut accounting = LinkAccounting::default();
    candidates
        .into_iter()
        .map(|candidate| {
            let verdict = evaluate_one(snap, &candidate, protected, now, &mut accounting);
            Outcome { candidate, verdict }
        })
        .collect()
}

/// 候选的闲置阈值：自定义规则显式值 > 归属类型覆盖的最大值 > 全局默认值。
pub fn resolve_threshold(snap: &Snapshot, candidate: &Candidate) -> Duration {
    if let Some(idle) = candidate.rule_idle {
        return idle;
    }
    candidate
        .owners
        .iter()
        .filter_map(|key| snap.type_overrides.get(key).copied())
        .max()
        .unwrap_or(snap.default_idle)
}

fn evaluate_one(
    snap: &Snapshot,
    candidate: &Candidate,
    protected: &ProtectedSet,
    now: SystemTime,
    accounting: &mut LinkAccounting,
) -> Verdict {
    if candidate.path.to_str().is_none() || candidate.project_root.to_str().is_none() {
        return Verdict::Failed {
            reason: "审计路径无法无损表示为 Unicode，跳过该候选".into(),
        };
    }
    if is_excluded(snap, &candidate.path) {
        return skipped(SkipKind::Protected, "候选位于全局排除路径下");
    }
    let root_meta = match platform::symlink_meta_opt(&candidate.path) {
        Ok(Some(meta)) if meta.is_dir() && !meta.file_type().is_symlink() => meta,
        Ok(_) => return skipped(SkipKind::Identity, "候选已不再是普通目录"),
        Err(err) => return failed(format!("无法读取候选元数据: {err}")),
    };
    match platform::identity(&root_meta) {
        Ok(id) if id == candidate.path_id => {}
        Ok(_) => return skipped(SkipKind::Identity, "候选对象在发现后已被替换"),
        Err(err) => return failed(format!("无法核验候选身份: {err}")),
    }
    match platform::symlink_meta_opt(&candidate.project_root)
        .ok()
        .flatten()
        .and_then(|meta| platform::identity(&meta).ok())
    {
        Some(id) if id == candidate.project_id => {}
        _ => return skipped(SkipKind::Identity, "项目根在发现后已被替换或无法核验"),
    }
    let root_mtime = match root_meta.modified() {
        Ok(time) => time,
        Err(err) => return failed(format!("无法读取候选修改时间: {err}")),
    };
    let mount = match platform::mount_id(&candidate.path) {
        Ok(mount) => mount,
        Err(err) => return failed(format!("无法核验候选挂载身份: {err}")),
    };

    let mut walk = Walk::new(snap, &candidate.path, protected, root_mtime);
    if let Err(reason) = walk.visit(&candidate.path, mount) {
        return failed(reason);
    }
    if walk.marker_hit {
        return skipped(SkipKind::Marker, "候选或其子树存在豁免标记，整个候选保留");
    }
    if let Some(busy) = &walk.busy_lock {
        return skipped(
            SkipKind::Locked,
            format!("构建锁被占用，跳过整个候选: {}", busy.display()),
        );
    }

    match platform::symlink_meta_opt(&candidate.path)
        .ok()
        .flatten()
        .and_then(|meta| platform::identity(&meta).ok())
    {
        Some(id) if id == candidate.path_id => {}
        _ => return skipped(SkipKind::Identity, "候选在评估过程中被替换"),
    }

    let latest = walk.mtimes.iter().copied().max().unwrap_or(root_mtime);
    let idle = now.duration_since(latest).unwrap_or(Duration::ZERO);
    let threshold = resolve_threshold(snap, candidate);
    if idle < snap.cooldown {
        return skipped(
            SkipKind::Cooldown,
            format!(
                "闲置 {} 未超过安全冷却 {}",
                fmt_dur(idle),
                fmt_dur(snap.cooldown)
            ),
        );
    }
    if idle < threshold {
        return skipped(
            SkipKind::NotExpired,
            format!("闲置 {} 未达阈值 {}", fmt_dur(idle), fmt_dur(threshold)),
        );
    }

    let plan_shape = walk.plan_shape();
    if plan_shape.deletable_entries == 0 {
        return skipped(SkipKind::NothingToDelete, "候选仅余保护内容，不计入清理");
    }

    let (bytes, updates) = match stage_links(accounting, &walk.files) {
        Ok(staged) => staged,
        Err(reason) => return failed(reason),
    };
    for (id, nlink, covered) in updates {
        accounting.covered.insert(id, LinkState { nlink, covered });
    }

    Verdict::Eligible(Plan {
        idle,
        threshold,
        estimated_bytes: bytes,
        preserved: walk.preserved.clone(),
    })
}

fn skipped(kind: SkipKind, reason: impl Into<String>) -> Verdict {
    Verdict::Skipped {
        kind,
        reason: reason.into(),
    }
}

fn failed(reason: impl Into<String>) -> Verdict {
    Verdict::Failed {
        reason: reason.into(),
    }
}

/// 计算本次候选的硬链接贡献：只有使某文件全部链接都进入计划的候选才计入其长度。
/// 仅返回暂存结果，不修改累计状态；调用方在候选合格后再提交。
fn stage_links(
    accounting: &LinkAccounting,
    files: &[FileUse],
) -> Result<(u64, Vec<LinkUpdate>), String> {
    let mut groups: BTreeMap<FileIdentity, (u64, u64, u64)> = BTreeMap::new();
    for file in files {
        let entry = groups.entry(file.id).or_insert((file.nlink, file.len, 0));
        if entry.0 != file.nlink || entry.1 != file.len {
            return Err("同一文件对象在读取期间链接数或长度不一致".into());
        }
        entry.2 += 1;
    }
    let mut bytes = 0u64;
    let mut updates = Vec::with_capacity(groups.len());
    for (id, (nlink, len, count)) in groups {
        let previous = match accounting.covered.get(&id) {
            Some(state) if state.nlink != nlink => {
                return Err("同一文件对象在不同候选中的链接数不一致".into());
            }
            Some(state) => state.covered,
            None => 0,
        };
        let next = previous + count;
        if next > nlink {
            return Err("硬链接计数矛盾，拒绝计量".into());
        }
        if next == nlink {
            bytes += len;
        }
        updates.push((id, nlink, next));
    }
    Ok((bytes, updates))
}

struct PlanShape {
    deletable_entries: usize,
}

/// 单候选的只读遍历状态。
struct Walk<'a> {
    snap: &'a Snapshot,
    root: &'a Path,
    protected: &'a ProtectedSet,
    mtimes: Vec<SystemTime>,
    dirs: Vec<PathBuf>,
    leaves: usize,
    files: Vec<FileUse>,
    preserved: Vec<(PathBuf, &'static str)>,
    marker_hit: bool,
    busy_lock: Option<PathBuf>,
}

impl<'a> Walk<'a> {
    fn new(
        snap: &'a Snapshot,
        root: &'a Path,
        protected: &'a ProtectedSet,
        root_mtime: SystemTime,
    ) -> Self {
        Self {
            snap,
            root,
            protected,
            mtimes: vec![root_mtime],
            dirs: Vec::new(),
            leaves: 0,
            files: Vec::new(),
            preserved: Vec::new(),
            marker_hit: false,
            busy_lock: None,
        }
    }

    fn visit(&mut self, dir: &Path, mount: u64) -> Result<(), String> {
        let entries =
            read_entries(dir).map_err(|err| format!("读取目录失败 {}: {err}", dir.display()))?;
        if entries
            .iter()
            .any(|entry| entry.name == OsStr::new(&self.snap.ignore_marker))
        {
            self.marker_hit = true;
            return Ok(());
        }
        for entry in entries {
            if self.marker_hit || self.busy_lock.is_some() {
                return Ok(());
            }
            let path = dir.join(&entry.name);
            if is_excluded(self.snap, &path) {
                self.preserved.push((path, "排除路径"));
                continue;
            }
            if self.snap.scan_roots.contains(&path) {
                self.preserved.push((path, "另一扫描根"));
                continue;
            }
            match entry.kind {
                EntryKind::Dir => {
                    let meta = lstat(&path)?;
                    let child_mount = platform::mount_id(&path)
                        .map_err(|err| format!("无法核验挂载身份 {}: {err}", path.display()))?;
                    if child_mount != mount {
                        self.preserved.push((path, "挂载边界"));
                        continue;
                    }
                    self.mtimes.push(modified(&meta, &path)?);
                    self.dirs.push(path.clone());
                    self.visit(&path, child_mount)?;
                }
                EntryKind::Symlink => {
                    let meta = lstat(&path)?;
                    self.mtimes.push(modified(&meta, &path)?);
                    self.leaves += 1;
                }
                EntryKind::File => {
                    let meta = lstat(&path)?;
                    if !meta.is_file() {
                        return Err(format!("读取期间类型发生变化: {}", path.display()));
                    }
                    let id = platform::identity(&meta)
                        .map_err(|err| format!("无法核验文件身份 {}: {err}", path.display()))?;
                    if self.protected.paths.contains(&path) || self.protected.ids.contains(&id) {
                        self.preserved.push((path, "运行文件保护"));
                        continue;
                    }
                    let nlink = platform::link_count(&meta)
                        .map_err(|err| format!("无法读取链接数 {}: {err}", path.display()))?;
                    if BUILD_LOCK_NAMES
                        .iter()
                        .any(|name| entry.name == OsStr::new(name))
                    {
                        let mut options = OpenOptions::new();
                        options.read(true);
                        let file = platform::open_no_follow(&path, options)
                            .map_err(|err| format!("无法打开构建锁 {}: {err}", path.display()))?;
                        match platform::probe_exclusive(&file) {
                            Ok(LockProbe::Free) => {}
                            Ok(LockProbe::Busy) => {
                                self.busy_lock = Some(path.clone());
                                return Ok(());
                            }
                            Err(err) => {
                                return Err(format!("构建锁探测失败 {}: {err}", path.display()));
                            }
                        }
                    }
                    self.mtimes.push(modified(&meta, &path)?);
                    self.leaves += 1;
                    self.files.push(FileUse {
                        id,
                        nlink,
                        len: meta.len(),
                    });
                }
                EntryKind::Other => {
                    return Err(format!(
                        "遇到不支持的文件类型，无法判定: {}",
                        path.display()
                    ));
                }
            }
        }
        Ok(())
    }

    /// 保留的祖先（含候选根）不可删除；其余目录与叶子项计入可删除项。
    fn plan_shape(&self) -> PlanShape {
        if self.preserved.is_empty() {
            return PlanShape {
                deletable_entries: self.leaves + self.dirs.len() + 1,
            };
        }
        let mut ancestors: HashSet<&Path> = HashSet::new();
        ancestors.insert(self.root);
        for (path, _) in &self.preserved {
            let mut current = path.parent();
            while let Some(dir) = current {
                if !dir.starts_with(self.root) {
                    break;
                }
                ancestors.insert(dir);
                current = dir.parent();
            }
        }
        let removable_dirs = self
            .dirs
            .iter()
            .filter(|dir| !ancestors.contains(dir.as_path()))
            .count();
        PlanShape {
            deletable_entries: self.leaves + removable_dirs,
        }
    }
}

fn lstat(path: &Path) -> Result<fs::Metadata, String> {
    fs::symlink_metadata(path).map_err(|err| format!("无法读取元数据 {}: {err}", path.display()))
}

fn modified(meta: &fs::Metadata, path: &Path) -> Result<SystemTime, String> {
    meta.modified()
        .map_err(|err| format!("无法读取修改时间 {}: {err}", path.display()))
}

/// 人类可读的时长（秒精度）。
pub fn fmt_dur(duration: Duration) -> String {
    humantime::format_duration(Duration::from_secs(duration.as_secs())).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::discovery::Source;

    fn snapshot(text: &str) -> Result<Snapshot, crate::config::ConfigError> {
        crate::config::parse_snapshot(
            text,
            PathBuf::from("/c/config.toml"),
            Some(Path::new("/h")),
            PathBuf::from("/d"),
        )
    }

    fn candidate(owners: Vec<&'static str>, rule_idle: Option<Duration>) -> Candidate {
        Candidate {
            project_root: PathBuf::from("/p"),
            path: PathBuf::from("/p/target"),
            source: Source::Builtin,
            owners,
            type_label: "Cargo".into(),
            rule_idle,
            project_id: FileIdentity { dev: 1, ino: 1 },
            path_id: FileIdentity { dev: 1, ino: 2 },
        }
    }

    #[test]
    fn threshold_inheritance_follows_the_confirmed_order() -> Result<(), crate::config::ConfigError>
    {
        let snap = snapshot(
            "scan_roots = [\"/s\"]\ndefault_idle_time = \"72h\"\n[type_overrides]\ncargo = \"168h\"\nnode = \"24h\"\n",
        )?;
        let hours = |h: u64| Duration::from_secs(h * 3600);
        assert_eq!(
            resolve_threshold(&snap, &candidate(vec!["cargo"], Some(hours(48)))),
            hours(48),
            "自定义显式值优先"
        );
        assert_eq!(
            resolve_threshold(&snap, &candidate(vec!["cargo", "node"], None)),
            hours(168),
            "多归属取最长覆盖"
        );
        assert_eq!(
            resolve_threshold(&snap, &candidate(vec!["python"], None)),
            hours(72),
            "无覆盖回落全局值"
        );
        Ok(())
    }

    #[test]
    fn shared_hard_link_is_counted_only_when_the_last_link_is_planned() -> Result<(), String> {
        let id = FileIdentity { dev: 9, ino: 9 };
        let file = FileUse {
            id,
            nlink: 2,
            len: 100,
        };
        let mut accounting = LinkAccounting::default();
        let (first, updates) = stage_links(&accounting, &[file])?;
        assert_eq!(first, 0, "只计划一个名称时不计入");
        for (id, nlink, covered) in updates {
            accounting.covered.insert(id, LinkState { nlink, covered });
        }
        let (second, _) = stage_links(&accounting, &[file])?;
        assert_eq!(second, 100, "补齐最后一个链接时计入一次");
        Ok(())
    }

    #[test]
    fn contradictory_link_counts_are_rejected() {
        let id = FileIdentity { dev: 9, ino: 10 };
        let files = [
            FileUse {
                id,
                nlink: 1,
                len: 5,
            },
            FileUse {
                id,
                nlink: 1,
                len: 5,
            },
        ];
        assert!(stage_links(&LinkAccounting::default(), &files).is_err());
    }
}
