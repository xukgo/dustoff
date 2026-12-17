//! 完整预演评估：身份核验、保护子树、活跃度与体积、构建锁探测、硬链接最后链接计量。
//!
//! 本模块只读：不修改产物、属性或历史。构建锁探测只以只读方式打开已存在的锁文件，
//! 获取后立即释放，从不创建或改写锁文件。

use std::collections::{BTreeMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use crate::config::Snapshot;
use crate::discovery::Candidate;
use crate::platform::{self, FileIdentity, LockProbe};
use crate::project::{EntryKind, read_entries};
use crate::shield::{Cause, Guard};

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
    Overlap,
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
            Self::Overlap => "范围冲突",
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
    /// 固定运行文件清单加上日志目录中实际存在的轮转文件（按目录内容发现，不枚举编号）。
    pub fn build(snap: &Snapshot) -> Result<Self, String> {
        let mut set = Self::default();
        let mut candidates = snap.protected_run_files();
        match fs::read_dir(&snap.log_dir) {
            Ok(entries) => {
                for entry in entries {
                    let entry = entry.map_err(|err| {
                        format!("无法枚举日志目录 {}: {err}", snap.log_dir.display())
                    })?;
                    if crate::runlog::is_run_file_name(&entry.file_name().to_string_lossy()) {
                        candidates.push(entry.path());
                    }
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => {
                return Err(format!(
                    "无法枚举日志目录 {}: {err}",
                    snap.log_dir.display()
                ));
            }
        }
        for path in candidates {
            match platform::symlink_meta_opt(&path) {
                Ok(Some(meta)) if meta.is_file() => {
                    let id = platform::identity_at(&path)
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
    covered: BTreeMap<FileIdentity, LinkState>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PreservedKind {
    Excluded,
    ScanRoot,
    MountBoundary(u64),
    JunctionOrMountPoint,
    RunFile,
    #[cfg(windows)]
    ReadonlyMultiHardlink,
}

#[derive(Debug, Clone)]
pub(crate) struct PreservedChild {
    pub name: OsString,
    pub id: Option<FileIdentity>,
    pub kind: PreservedKind,
    pub junction_target: Option<PathBuf>,
}

#[derive(Debug, Clone)]
pub(crate) struct PlannedLeaf {
    pub name: OsString,
    pub id: FileIdentity,
    pub nlink: u64,
    pub len: u64,
    pub is_symlink: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct PlannedDir {
    pub id: FileIdentity,
    pub mount: u64,
    pub dirs: Vec<(OsString, PlannedDir)>,
    pub leaves: Vec<PlannedLeaf>,
    pub preserve_self: bool,
    pub preserved_children: Vec<PreservedChild>,
}

#[derive(Debug, Clone)]
pub(crate) struct ExecutionPlan {
    pub candidate: Candidate,
    pub mount: u64,
    pub idle: Duration,
    pub tree: PlannedDir,
}

pub(crate) enum ExecutionPrep {
    Ready(Box<ExecutionPlan>),
    Skipped { kind: SkipKind, reason: String },
    Failed { reason: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LinkState {
    nlink: u64,
    len: u64,
    covered: u64,
}

/// 暂存的链接计量更新：对象身份、链接数、长度与已覆盖计数。
type LinkUpdate = (FileIdentity, LinkState);

#[derive(Debug, Clone, Copy)]
struct FileUse {
    id: FileIdentity,
    nlink: u64,
    len: u64,
}

/// 对全部候选顺序评估。先检查实际拟删除范围是否冲突，再提交硬链接计量。
pub fn evaluate_all(
    guard: &Guard,
    candidates: Vec<Candidate>,
    protected: &ProtectedSet,
    now: SystemTime,
) -> Vec<Outcome> {
    let mut raw: Vec<(Candidate, CoreVerdict)> = candidates
        .into_iter()
        .map(|candidate| {
            let verdict = evaluate_core(guard, &candidate, protected, now);
            (candidate, verdict)
        })
        .collect();

    let conflicts = overlapping_conflicts(&raw);
    let mut accounting = LinkAccounting::default();
    raw.drain(..)
        .enumerate()
        .map(|(index, (candidate, verdict))| {
            let verdict = if conflicts[index] {
                skipped(
                    SkipKind::Overlap,
                    "与其他合格候选删除范围重叠，本轮跳过以免冲突",
                )
            } else {
                match verdict {
                    CoreVerdict::Qualified {
                        idle,
                        threshold,
                        files,
                        preserved,
                        ..
                    } => match stage_links(&accounting, &files) {
                        Ok((estimated_bytes, updates)) => {
                            for (id, state) in updates {
                                accounting.covered.insert(id, state);
                            }
                            Verdict::Eligible(Plan {
                                idle,
                                threshold,
                                estimated_bytes,
                                preserved,
                            })
                        }
                        Err(reason) => failed(reason),
                    },
                    CoreVerdict::Skipped { kind, reason } => skipped(kind, reason),
                    CoreVerdict::Failed { reason } => failed(reason),
                }
            };
            Outcome { candidate, verdict }
        })
        .collect()
}

/// 临删前按同一评估判据重新生成可执行树计划。
pub(crate) fn prepare_execution(
    guard: &Guard,
    candidate: &Candidate,
    protected: &ProtectedSet,
    now: SystemTime,
) -> ExecutionPrep {
    match evaluate_core(guard, candidate, protected, now) {
        CoreVerdict::Qualified {
            mount, idle, tree, ..
        } => ExecutionPrep::Ready(Box::new(ExecutionPlan {
            candidate: candidate.clone(),
            mount,
            idle,
            tree,
        })),
        CoreVerdict::Skipped { kind, reason } => ExecutionPrep::Skipped { kind, reason },
        CoreVerdict::Failed { reason } => ExecutionPrep::Failed { reason },
    }
}

fn overlapping_conflicts(items: &[(Candidate, CoreVerdict)]) -> Vec<bool> {
    let mut conflicts = vec![false; items.len()];
    for i in 0..items.len() {
        let CoreVerdict::Qualified {
            preserved: preserved_i,
            ..
        } = &items[i].1
        else {
            continue;
        };
        let cand_i = &items[i].0;
        for j in (i + 1)..items.len() {
            let CoreVerdict::Qualified {
                preserved: preserved_j,
                ..
            } = &items[j].1
            else {
                continue;
            };
            let cand_j = &items[j].0;
            if scope_covers(cand_i, preserved_i, cand_j)
                || scope_covers(cand_j, preserved_j, cand_i)
            {
                conflicts[i] = true;
                conflicts[j] = true;
            }
        }
    }
    conflicts
}

fn scope_covers(
    parent: &Candidate,
    parent_preserved: &[(PathBuf, &'static str)],
    child: &Candidate,
) -> bool {
    if parent.path == child.path || parent.path_id == child.path_id {
        return true;
    }
    child.path.starts_with(&parent.path)
        && !parent_preserved
            .iter()
            .any(|(preserved, _)| child.path.starts_with(preserved))
}

enum CoreVerdict {
    Qualified {
        mount: u64,
        idle: Duration,
        threshold: Duration,
        files: Vec<FileUse>,
        preserved: Vec<(PathBuf, &'static str)>,
        tree: PlannedDir,
    },
    Skipped {
        kind: SkipKind,
        reason: String,
    },
    Failed {
        reason: String,
    },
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

fn evaluate_core(
    guard: &Guard,
    candidate: &Candidate,
    protected: &ProtectedSet,
    now: SystemTime,
) -> CoreVerdict {
    let skip = |kind, reason: String| CoreVerdict::Skipped { kind, reason };
    let fail = |reason: String| CoreVerdict::Failed { reason };

    if candidate.path.to_str().is_none() || candidate.project_root.to_str().is_none() {
        return fail("审计路径无法无损表示为 Unicode，跳过该候选".into());
    }
    let snap = guard.config();
    match guard.protection(&candidate.path) {
        Ok(Some(hit)) => {
            let kind = if hit.cause == Cause::Marker {
                SkipKind::Marker
            } else {
                SkipKind::Protected
            };
            return skip(kind, format!("候选{}", hit.why));
        }
        Ok(None) => {}
        Err(err) => return fail(format!("无法核验候选保护范围: {err}")),
    }
    let root_meta = match platform::symlink_meta_opt(&candidate.path) {
        Ok(Some(meta)) if platform::unrecognized_reparse(&meta) => {
            return fail("候选是无法识别的重解析点，无法核实边界".into());
        }
        Ok(Some(meta)) if meta.is_dir() && !meta.file_type().is_symlink() => meta,
        Ok(_) => return skip(SkipKind::Identity, "候选已不再是普通目录".into()),
        Err(err) => return fail(format!("无法读取候选元数据: {err}")),
    };
    match platform::identity_at(&candidate.path) {
        Ok(id) if id == candidate.path_id => {}
        Ok(_) => return skip(SkipKind::Identity, "候选对象在发现后已被替换".into()),
        Err(err) => return fail(format!("无法核验候选身份: {err}")),
    }
    match identity_now(&candidate.project_root) {
        Ok(Some(id)) if id == candidate.project_id => {}
        Ok(_) => return skip(SkipKind::Identity, "项目根在发现后已被替换".into()),
        Err(reason) => return fail(format!("无法核验项目根身份: {reason}")),
    }

    let root_mtime = match root_meta.modified() {
        Ok(time) => time,
        Err(err) => return fail(format!("无法读取候选修改时间: {err}")),
    };
    let mount = match platform::mount_id(&candidate.path) {
        Ok(mount) => mount,
        Err(err) => return fail(format!("无法核验候选挂载身份: {err}")),
    };

    let mut walk = Walk::new(guard, &candidate.path, protected, root_mtime);
    let tree = match walk.visit(&candidate.path, candidate.path_id, mount) {
        Ok(tree) => tree,
        Err(reason) => return fail(reason),
    };
    if walk.marker_hit {
        return skip(
            SkipKind::Marker,
            "候选或其子树存在豁免标记，整个候选保留".into(),
        );
    }
    if let Some(busy) = &walk.busy_lock {
        return skip(
            SkipKind::Locked,
            format!("构建锁被占用，跳过整个候选: {}", busy.display()),
        );
    }

    match identity_now(&candidate.path) {
        Ok(Some(id)) if id == candidate.path_id => {}
        Ok(_) => return skip(SkipKind::Identity, "候选在评估过程中被替换".into()),
        Err(reason) => return fail(format!("无法复核候选身份: {reason}")),
    }

    let latest = walk.mtimes.iter().copied().max().unwrap_or(root_mtime);
    let idle = now.duration_since(latest).unwrap_or(Duration::ZERO);
    let threshold = resolve_threshold(snap, candidate);
    if idle < snap.cooldown {
        return skip(
            SkipKind::Cooldown,
            format!(
                "闲置 {} 未超过安全冷却 {}",
                fmt_dur(idle),
                fmt_dur(snap.cooldown)
            ),
        );
    }
    if idle < threshold {
        return skip(
            SkipKind::NotExpired,
            format!("闲置 {} 未达阈值 {}", fmt_dur(idle), fmt_dur(threshold)),
        );
    }

    let plan_shape = walk.plan_shape();
    if plan_shape.deletable_entries == 0 {
        return skip(
            SkipKind::NothingToDelete,
            "候选仅余保护内容，不计入清理".into(),
        );
    }

    CoreVerdict::Qualified {
        mount,
        idle,
        threshold,
        files: walk.files,
        preserved: walk.preserved,
        tree,
    }
}

/// 当前对象身份：不存在返回 `None`；存在但无法核验返回错误（局部故障）。
fn identity_now(path: &Path) -> Result<Option<FileIdentity>, String> {
    let meta =
        platform::symlink_meta_opt(path).map_err(|err| format!("{}: {err}", path.display()))?;
    match meta {
        Some(meta) if meta.file_type().is_symlink() => Ok(None),
        Some(meta) if platform::unrecognized_reparse(&meta) => Err(format!(
            "{}: 无法识别的重解析点，无法核实身份",
            path.display()
        )),
        Some(_) => platform::identity_at(path)
            .map(Some)
            .map_err(|err| format!("{}: {err}", path.display())),
        None => Ok(None),
    }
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
            Some(state) if state.nlink != nlink || state.len != len => {
                return Err("同一文件对象在不同候选中的链接数或长度不一致，拒绝计量".into());
            }
            Some(state) => state.covered,
            None => 0,
        };
        let next = previous
            .checked_add(count)
            .ok_or_else(|| "硬链接计数溢出".to_owned())?;
        if next > nlink {
            return Err("硬链接计数矛盾，拒绝计量".into());
        }
        if next == nlink {
            bytes = bytes
                .checked_add(len)
                .ok_or_else(|| "预计释放字节数溢出".to_owned())?;
        }
        updates.push((
            id,
            LinkState {
                nlink,
                len,
                covered: next,
            },
        ));
    }
    Ok((bytes, updates))
}

struct PlanShape {
    deletable_entries: usize,
}

/// 单候选的只读遍历状态。
struct Walk<'a> {
    guard: &'a Guard<'a>,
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
        guard: &'a Guard<'a>,
        root: &'a Path,
        protected: &'a ProtectedSet,
        root_mtime: SystemTime,
    ) -> Self {
        Self {
            guard,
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

    fn visit(
        &mut self,
        dir: &Path,
        dir_id: FileIdentity,
        mount: u64,
    ) -> Result<PlannedDir, String> {
        let mut sub_dirs = Vec::new();
        let mut leaves = Vec::new();
        let mut preserved_children = Vec::new();
        let empty = |preserve_self| PlannedDir {
            id: dir_id,
            mount,
            dirs: Vec::new(),
            leaves: Vec::new(),
            preserve_self,
            preserved_children: Vec::new(),
        };

        let entries =
            read_entries(dir).map_err(|err| format!("读取目录失败 {}: {err}", dir.display()))?;
        if entries
            .iter()
            .any(|entry| self.guard.config().is_marker_name(&entry.name))
        {
            self.marker_hit = true;
            return Ok(empty(false));
        }
        for entry in entries {
            if self.marker_hit || self.busy_lock.is_some() {
                return Ok(empty(false));
            }
            let path = dir.join(&entry.name);
            match self
                .guard
                .protection_within_candidate(&path)
                .map_err(|err| format!("无法核验保护范围 {}: {err}", path.display()))?
            {
                // 豁免标记经绑定挂载的另一入口传递：与候选内发现标记相同，整个候选免于清理。
                Some(hit) if hit.cause == Cause::Marker => {
                    self.marker_hit = true;
                    return Ok(empty(false));
                }
                Some(_) => {
                    self.preserved.push((path, "排除路径"));
                    preserved_children.push(PreservedChild {
                        name: entry.name,
                        id: None,
                        kind: PreservedKind::Excluded,
                        junction_target: None,
                    });
                    continue;
                }
                None => {}
            }
            if entry.kind == EntryKind::Dir
                && self
                    .guard
                    .is_scan_root(&path)
                    .map_err(|err| format!("无法核验独立扫描根身份 {}: {err}", path.display()))?
            {
                let id = platform::identity_at(&path)
                    .map_err(|err| format!("无法核验独立扫描根身份 {}: {err}", path.display()))?;
                self.preserved.push((path, "另一扫描根"));
                preserved_children.push(PreservedChild {
                    name: entry.name,
                    id: Some(id),
                    kind: PreservedKind::ScanRoot,
                    junction_target: None,
                });
                continue;
            }
            let is_build_lock = BUILD_LOCK_NAMES
                .iter()
                .any(|name| entry.name == OsStr::new(name));
            if is_build_lock && entry.kind != EntryKind::File {
                return Err(format!(
                    "构建锁对象不是普通文件，无法安全探测: {}",
                    path.display()
                ));
            }
            match entry.kind {
                EntryKind::Dir => {
                    let meta = lstat(&path)?;
                    let child_id = platform::identity_at(&path)
                        .map_err(|err| format!("无法核验目录身份 {}: {err}", path.display()))?;
                    let child_mount = platform::mount_id(&path)
                        .map_err(|err| format!("无法核验挂载身份 {}: {err}", path.display()))?;
                    if child_mount != mount {
                        self.preserved.push((path, "挂载边界"));
                        preserved_children.push(PreservedChild {
                            name: entry.name,
                            id: Some(child_id),
                            kind: PreservedKind::MountBoundary(child_mount),
                            junction_target: None,
                        });
                        continue;
                    }
                    self.mtimes.push(modified(&meta, &path)?);
                    self.dirs.push(path.clone());
                    let child_plan = self.visit(&path, child_id, child_mount)?;
                    sub_dirs.push((entry.name, child_plan));
                }
                EntryKind::Symlink => {
                    // Windows 挂载点与 Junction 只保留入口：不进入、不计量、不作为叶子解除。
                    let kind = platform::link_kind_at(&path)
                        .map_err(|err| format!("无法识别链接类别 {}: {err}", path.display()))?;
                    let id = platform::identity_at(&path)
                        .map_err(|err| format!("无法核验链接身份 {}: {err}", path.display()))?;
                    if kind == Some(platform::LinkKind::MountPoint) {
                        let junction_target = fs::read_link(&path).map_err(|err| {
                            format!("无法读取挂载点或 Junction 映射 {}: {err}", path.display())
                        })?;
                        self.preserved
                            .push((path, "挂载点或 Junction 入口，保留且不计量"));
                        preserved_children.push(PreservedChild {
                            name: entry.name,
                            id: Some(id),
                            kind: PreservedKind::JunctionOrMountPoint,
                            junction_target: Some(junction_target),
                        });
                        continue;
                    }
                    let meta = lstat(&path)?;
                    self.mtimes.push(modified(&meta, &path)?);
                    self.leaves += 1;
                    leaves.push(PlannedLeaf {
                        name: entry.name,
                        id,
                        nlink: 1,
                        len: 0,
                        is_symlink: true,
                    });
                }
                EntryKind::File => {
                    let meta = lstat(&path)?;
                    if !meta.is_file() {
                        return Err(format!("读取期间类型发生变化: {}", path.display()));
                    }
                    let id = platform::identity_at(&path)
                        .map_err(|err| format!("无法核验文件身份 {}: {err}", path.display()))?;
                    let nlink = platform::link_count_at(&path)
                        .map_err(|err| format!("无法读取链接数 {}: {err}", path.display()))?;
                    // 构建锁探测先于运行文件保护判定：受保护的同名文件仍可能是正在使用的构建锁。
                    if is_build_lock {
                        self.probe_build_lock(&path)?;
                        if self.busy_lock.is_some() {
                            return Ok(empty(false));
                        }
                    }
                    if self.protected.paths.contains(&path) || self.protected.ids.contains(&id) {
                        self.preserved.push((path, "运行文件保护"));
                        preserved_children.push(PreservedChild {
                            name: entry.name,
                            id: Some(id),
                            kind: PreservedKind::RunFile,
                            junction_target: None,
                        });
                        continue;
                    }
                    // Windows 只读多硬链接文件：计划保留，不清除只读属性、不删除目录项（见 cleanup-safety 只读重试章节）。
                    #[cfg(windows)]
                    {
                        if meta.permissions().readonly() && nlink > 1 {
                            self.preserved
                                .push((path, "Windows 只读多硬链接文件，计划保留"));
                            preserved_children.push(PreservedChild {
                                name: entry.name,
                                id: Some(id),
                                kind: PreservedKind::ReadonlyMultiHardlink,
                                junction_target: None,
                            });
                            continue;
                        }
                    }
                    let len = meta.len();
                    self.mtimes.push(modified(&meta, &path)?);
                    self.leaves += 1;
                    self.files.push(FileUse { id, nlink, len });
                    leaves.push(PlannedLeaf {
                        name: entry.name,
                        id,
                        nlink,
                        len,
                        is_symlink: false,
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
        let preserve_self =
            !preserved_children.is_empty() || sub_dirs.iter().any(|(_, child)| child.preserve_self);
        Ok(PlannedDir {
            id: dir_id,
            mount,
            dirs: sub_dirs,
            leaves,
            preserve_self,
            preserved_children,
        })
    }

    /// 非阻塞探测构建锁。占用时记录对象；探测失败返回错误（局部故障，不等于占用）。
    fn probe_build_lock(&mut self, path: &Path) -> Result<(), String> {
        let mut options = OpenOptions::new();
        options.read(true);
        let file = platform::open_no_follow(path, options)
            .map_err(|err| format!("无法打开构建锁 {}: {err}", path.display()))?;
        match platform::probe_exclusive(&file) {
            Ok(LockProbe::Free) => Ok(()),
            Ok(LockProbe::Busy) => {
                self.busy_lock = Some(path.to_path_buf());
                Ok(())
            }
            Err(err) => Err(format!("构建锁探测失败 {}: {err}", path.display())),
        }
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
            Some(Path::new(if cfg!(windows) { "C:/h" } else { "/h" })),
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
            "scan_roots = [\"~/s\"]\ndefault_idle_time = \"72h\"\n[type_overrides]\ncargo = \"168h\"\nnode = \"24h\"\n",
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
        for (id, state) in updates {
            accounting.covered.insert(id, state);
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

    #[test]
    fn length_change_across_candidates_is_rejected() -> Result<(), String> {
        let id = FileIdentity { dev: 7, ino: 7 };
        let mut accounting = LinkAccounting::default();
        let (_, updates) = stage_links(
            &accounting,
            &[FileUse {
                id,
                nlink: 2,
                len: 10,
            }],
        )?;
        for (id, state) in updates {
            accounting.covered.insert(id, state);
        }
        assert!(
            stage_links(
                &accounting,
                &[FileUse {
                    id,
                    nlink: 2,
                    len: 11
                }]
            )
            .is_err(),
            "长度变化须拒绝计量"
        );
        Ok(())
    }

    #[test]
    fn byte_sum_overflow_is_rejected_instead_of_wrapping() {
        let files = [
            FileUse {
                id: FileIdentity { dev: 1, ino: 1 },
                nlink: 1,
                len: u64::MAX,
            },
            FileUse {
                id: FileIdentity { dev: 1, ino: 2 },
                nlink: 1,
                len: 1,
            },
        ];
        assert!(
            stage_links(&LinkAccounting::default(), &files).is_err(),
            "字节累加溢出必须报错"
        );
    }

    #[test]
    fn scope_covers_detects_unpreserved_overlap_and_allows_preserved_subroot() {
        let parent = Candidate {
            project_root: PathBuf::from("/p"),
            path: PathBuf::from("/p/target"),
            source: Source::Builtin,
            owners: vec!["cargo"],
            type_label: "Cargo".into(),
            rule_idle: None,
            project_id: FileIdentity { dev: 1, ino: 1 },
            path_id: FileIdentity { dev: 1, ino: 2 },
        };
        let child = Candidate {
            project_root: PathBuf::from("/p/target/sub"),
            path: PathBuf::from("/p/target/sub/build"),
            source: Source::Custom,
            owners: vec![],
            type_label: "rule".into(),
            rule_idle: None,
            project_id: FileIdentity { dev: 1, ino: 3 },
            path_id: FileIdentity { dev: 1, ino: 4 },
        };
        assert!(scope_covers(&parent, &[], &child));
        assert!(!scope_covers(
            &parent,
            &[(PathBuf::from("/p/target/sub"), "另一扫描根")],
            &child
        ));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn evaluate_all_skips_both_overlapping_candidates_and_keeps_independent()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let outer = dir.path().join("projects/outer");
        let inner = outer.join("target/sub");
        let indep = dir.path().join("projects/indep");
        crate::testkit::project(&inner)?;
        crate::testkit::project(&outer)?;
        crate::testkit::project(&indep)?;

        let snap = crate::testkit::snapshot(&[&dir.path().join("projects")], &[])?;
        let guard = crate::shield::Admitted::admit(&snap)
            .map_err(|e| format!("{e:?}"))?
            .prepare(&crate::mounts::load()?);

        let c_outer = Candidate {
            project_root: outer.clone(),
            path: outer.join("target"),
            source: Source::Builtin,
            owners: vec!["cargo"],
            type_label: "Cargo".into(),
            rule_idle: None,
            project_id: platform::identity_at(&outer)?,
            path_id: platform::identity_at(&outer.join("target"))?,
        };
        let c_inner = Candidate {
            project_root: inner.clone(),
            path: inner.join("target"),
            source: Source::Builtin,
            owners: vec!["cargo"],
            type_label: "Cargo".into(),
            rule_idle: None,
            project_id: platform::identity_at(&inner)?,
            path_id: platform::identity_at(&inner.join("target"))?,
        };
        let c_indep = Candidate {
            project_root: indep.clone(),
            path: indep.join("target"),
            source: Source::Builtin,
            owners: vec!["cargo"],
            type_label: "Cargo".into(),
            rule_idle: None,
            project_id: platform::identity_at(&indep)?,
            path_id: platform::identity_at(&indep.join("target"))?,
        };

        let outcomes = evaluate_all(
            &guard,
            vec![c_outer, c_inner, c_indep],
            &ProtectedSet::default(),
            SystemTime::now(),
        );
        assert_eq!(outcomes.len(), 3);
        assert!(matches!(
            outcomes[0].verdict,
            Verdict::Skipped {
                kind: SkipKind::Overlap,
                ..
            }
        ));
        assert!(matches!(
            outcomes[1].verdict,
            Verdict::Skipped {
                kind: SkipKind::Overlap,
                ..
            }
        ));
        assert!(matches!(outcomes[2].verdict, Verdict::Eligible(_)));
        Ok(())
    }
}
