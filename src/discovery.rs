//! 项目发现与候选合并。
//!
//! Dustoff 自主控制遍历：不跟随链接，在打开子目录前完成全局排除、扫描根入口、豁免标记
//! 与挂载边界检查。内置建议只使用 kondo-lib 的类型与产物路径映射；许可、证据、精确授权
//! 与优先级全部由本模块裁定。发现阶段只读，不产生任何删除权限。

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use kondo_lib::ProjectType;

use crate::license::{self, Level, Refusal};
use crate::platform::{self, FileIdentity};
use crate::project::{self, EntryInfo, EntryKind, read_entries};
use crate::rules::MatchKind;
use crate::shield::{Gate, Guard, marker_present_any};

/// 候选来源。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Builtin,
    Custom,
}

impl Source {
    pub fn label(self) -> &'static str {
        match self {
            Self::Builtin => "kondo",
            Self::Custom => "custom",
        }
    }
}

/// 通过许可与归并的候选（仍须经过评估阶段的全部安全检查）。
#[derive(Debug, Clone)]
pub struct Candidate {
    pub project_root: PathBuf,
    pub path: PathBuf,
    pub source: Source,
    /// 归属为全部建议类型；没有内置建议时才回退到项目已识别类型。
    pub owners: Vec<&'static str>,
    /// 类型展示名：内置为上游类型名，自定义为规则名。
    pub type_label: String,
    pub rule_idle: Option<Duration>,
    pub project_id: FileIdentity,
    pub path_id: FileIdentity,
}

/// 发现过程中的非候选事项。`Error` 为局部故障，会使退出码为 2。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IssueKind {
    Pruned,
    Unlicensed,
    Error,
}

#[derive(Debug, Clone)]
pub struct Issue {
    pub path: PathBuf,
    pub kind: IssueKind,
    pub reason: String,
}

#[derive(Debug, Default)]
pub struct DiscoveryReport {
    pub candidates: Vec<Candidate>,
    pub issues: Vec<Issue>,
    /// 位置无法核实的扫描根（沿途为链接、连接点或无法读取）。其真实位置未知，
    /// 无法证明它不在某个候选的范围内，因此发现结束时保守停止全部候选（见 [`discover`]）。
    unverified: Vec<PathBuf>,
    /// 多级建议与直接子目录的策略可来自不同扫描入口，按目录对象关联。
    closed: BTreeMap<FileIdentity, Closed>,
    pending: Vec<Pending>,
}

#[derive(Debug)]
struct Closed {
    path: PathBuf,
    owners: Vec<&'static str>,
    wildcard: bool,
}

#[derive(Debug)]
struct Pending {
    candidate: Candidate,
    mount: u64,
    exact: bool,
    has_suggestion: bool,
}

impl DiscoveryReport {
    fn push(&mut self, path: &Path, kind: IssueKind, reason: impl Into<String>) {
        self.issues.push(Issue {
            path: path.to_path_buf(),
            kind,
            reason: reason.into(),
        });
    }
}

/// 执行一次完整发现：遍历全部扫描根，合并候选并去重。
///
/// 保护依据 [`Guard`] 由编排层在取得挂载快照之后准备完成，发现与评估共用同一份；挂载快照的读取或解析失败是整体性故障，
/// 由编排层在发现之前处理（退出码 1，本轮不执行扫描），不会进入本函数。
pub fn discover(guard: &Guard) -> DiscoveryReport {
    let mut report = DiscoveryReport::default();
    for root in &guard.config().scan_roots {
        discover_root(guard, root, &mut report);
    }
    merge_projects(guard, &mut report);
    stop_candidates_for_unverified_roots(&mut report);
    dedupe(&mut report);
    report.candidates.sort_by(|a, b| a.path.cmp(&b.path));
    report
}

/// 独立根可能先于外层项目到达。被关闭建议否决的临时候选恢复普通发现，
/// 每个只恢复一次。新分支也可能带来建议，因此最后再合并精确规则的阈值归属。
fn merge_projects(guard: &Guard, report: &mut DiscoveryReport) {
    loop {
        let mut resume = Vec::new();
        report.pending.retain(|item| {
            let c = &item.candidate;
            if !item.exact && report.closed.contains_key(&c.path_id) {
                resume.push((c.path.clone(), c.path_id, item.mount));
                false
            } else {
                true
            }
        });
        if resume.is_empty() {
            break;
        }
        for (path, id, mount) in resume {
            match guard.gate(&path) {
                Gate::Pruned(hit) => report.push(&path, IssueKind::Pruned, hit.why),
                Gate::Open
                    if candidate_identity(&path) == Ok(Some(id))
                        && platform::mount_id(&path).ok() == Some(mount) =>
                {
                    walk(guard, &path, mount, report)
                }
                _ => report.push(
                    &path,
                    IssueKind::Error,
                    "恢复发现时无法核实目录身份或挂载边界",
                ),
            }
        }
    }
    let mut authorized = BTreeSet::new();
    for mut item in std::mem::take(&mut report.pending) {
        let candidate = &mut item.candidate;
        if let Some(closed) = report.closed.get(&candidate.path_id) {
            authorized.insert(candidate.path_id);
            if !item.has_suggestion {
                candidate.owners.clear();
            }
            candidate.owners = unique_keys(candidate.owners.iter().chain(&closed.owners).copied());
        }
        report.candidates.push(item.candidate);
    }
    for (id, closed) in std::mem::take(&mut report.closed) {
        if !authorized.contains(&id) {
            report.push(
                &closed.path,
                IssueKind::Unlicensed,
                if closed.wildcard {
                    "内置未获默认许可，自定义仅通配命中，需精确名称授权"
                } else {
                    "内置建议未获默认许可，且无精确自定义规则授权"
                },
            );
        }
    }
}

/// 存在位置无法核实的扫描根时，保守停止全部候选：该根可能位于任一候选内部，
/// 父候选对独立根的保护无法证明有效（不得因入口被拒绝而撤销这份保护，也不得放行）。
fn stop_candidates_for_unverified_roots(report: &mut DiscoveryReport) {
    let Some(first) = report.unverified.first().cloned() else {
        return;
    };
    let count = report.unverified.len();
    let stopped: Vec<PathBuf> = report
        .candidates
        .drain(..)
        .map(|candidate| candidate.path)
        .collect();
    for path in stopped {
        report.push(
            &path,
            IssueKind::Error,
            format!(
                "扫描根 {} 的位置无法核实（共 {count} 个），无法证明它不在该候选范围内，停止评估该候选",
                crate::display::show_path(&first)
            ),
        );
    }
}

/// 检查扫描根入口。根本身或其沿途目录被排除/带豁免标记时整棵根被剪枝。
///
/// 由外向内逐级核验：每个目录通过核验之后，才读取其下一层的元数据；根自身的类型最后才读取。
fn discover_root(guard: &Guard, root: &Path, report: &mut DiscoveryReport) {
    match guard.gate(root) {
        Gate::Open => {}
        Gate::Pruned(hit) => return report.push(root, IssueKind::Pruned, hit.why),
        Gate::Missing => return report.push(root, IssueKind::Error, "扫描根不存在"),
        Gate::Unverifiable(reason) => {
            report.unverified.push(root.to_path_buf());
            return report.push(root, IssueKind::Error, reason);
        }
    }
    match platform::symlink_meta_opt(root) {
        Ok(Some(meta)) if meta.is_dir() => {}
        Ok(Some(_)) => return report.push(root, IssueKind::Error, "扫描根不是目录"),
        Ok(None) => return report.push(root, IssueKind::Error, "扫描根不存在"),
        Err(err) => return report.push(root, IssueKind::Error, format!("无法访问扫描根: {err}")),
    }
    let mount = match platform::mount_id(root) {
        Ok(mount) => mount,
        Err(err) => {
            return report.push(
                root,
                IssueKind::Error,
                format!("无法核验扫描根挂载身份: {err}"),
            );
        }
    };
    match alias_protection(guard, root, mount) {
        Ok(None) => walk(guard, root, mount, report),
        Ok(Some(reason)) => report.push(root, IssueKind::Pruned, reason),
        // 只影响本扫描根：位置本身已核实，不在这棵根之内的候选不受影响。
        Err(reason) => report.push(root, IssueKind::Error, reason),
    }
}

/// 经绑定挂载的其他入口是否使本扫描根受保护。
///
/// 三种结果必须区分：`Ok(Some)` 已确认某个别名入口位于受保护范围，剪枝；`Ok(None)` 已确认没有冲突；
/// `Err` 无法可靠判断，调用方不得当作“没有冲突”，不进入该根。
///
/// 别名来自准备保护依据时对该根做的那一次挂载关系推导（[`Guard::relations`]，不重复计算，故障原因原样保留）。
/// 它们只是 mountinfo 推出的候选，不是已证明的对象身份：每个别名都走与普通入口相同的由外向内核验 [`Guard::gate`]，
/// 受保护时在最外层的失败节点处停止，不读取其下任何内容；通过时再核验目录对象身份与挂载 ID 都与本入口一致，
/// 不一致说明 mountinfo 与实际不符，按无法判断处理。
fn alias_protection(guard: &Guard, root: &Path, mount: u64) -> Result<Option<String>, String> {
    let relations = match guard.relations(root) {
        Some(Ok(relations)) => relations,
        Some(Err(why)) => return Err(format!("无法推导绑定挂载的保护范围: {why}")),
        None => return Err("扫描根没有对应的挂载关系推导结果".into()),
    };
    relations
        .confirm_mount(mount)
        .map_err(|why| format!("无法核验绑定挂载别名: {why}"))?;
    let mut aliases = relations
        .entries
        .iter()
        .filter_map(|entry| entry.alias.as_deref().map(|path| (path, entry.mount)))
        .peekable();
    if aliases.peek().is_none() {
        return Ok(None);
    }
    let own = platform::identity_at(root).map_err(|err| format!("无法读取扫描根身份: {err}"))?;
    let mut unreliable: Option<String> = None;
    for (alias, alias_mount) in aliases {
        let shown = crate::display::show_path(alias);
        match guard.gate(alias) {
            Gate::Pruned(hit) => {
                return Ok(Some(format!(
                    "经绑定挂载的另一入口 {shown} 位于受保护范围（{}）",
                    hit.why
                )));
            }
            Gate::Open => {
                let same = platform::identity_at(alias).map(|id| id == own);
                let mounted = platform::mount_id(alias).map(|id| id == alias_mount);
                if !matches!((same, mounted), (Ok(true), Ok(true))) {
                    unreliable.get_or_insert(format!(
                        "挂载信息推出的别名 {shown} 与实际观察不一致，无法判断它是否为同一目录"
                    ));
                }
            }
            Gate::Missing => {
                unreliable
                    .get_or_insert(format!("挂载信息推出的别名 {shown} 实际不存在，无法判断"));
            }
            Gate::Unverifiable(why) => {
                unreliable.get_or_insert(format!("无法核验别名入口 {shown}: {why}"));
            }
        }
    }
    unreliable.map_or(Ok(None), Err)
}

/// 遍历一个真实目录。调用前目录自身已通过入口与挂载检查。
fn walk(guard: &Guard, dir: &Path, mount: u64, report: &mut DiscoveryReport) {
    let snap = guard.config();
    let entries = match read_entries(dir) {
        Ok(entries) => entries,
        Err(err) => return report.push(dir, IssueKind::Error, format!("读取目录失败: {err}")),
    };
    if entries.iter().any(|entry| snap.is_marker_name(&entry.name)) {
        return report.push(dir, IssueKind::Pruned, "存在豁免标记，整棵子树受保护");
    }

    let types = project::detect(&entries);
    let decided = decide(guard, dir, mount, &entries, &types, report);
    let decided_paths: BTreeSet<PathBuf> =
        decided.iter().map(|c| c.candidate.path.clone()).collect();
    report.pending.extend(decided);

    for entry in entries.iter().filter(|e| e.kind == EntryKind::Dir) {
        let child = dir.join(&entry.name);
        if decided_paths.contains(&child) {
            continue;
        }
        match guard.is_scan_root(&child) {
            Ok(true) => {
                report.push(&child, IssueKind::Pruned, "由独立扫描根处理");
                continue;
            }
            Ok(false) => {}
            Err(err) => {
                report.push(
                    &child,
                    IssueKind::Error,
                    format!("无法核验独立扫描根身份: {err}"),
                );
                continue;
            }
        }
        match guard.protection(&child) {
            Ok(Some(hit)) => {
                report.push(&child, IssueKind::Pruned, hit.why);
                continue;
            }
            Ok(None) => {}
            Err(err) => {
                report.push(&child, IssueKind::Error, format!("无法核验保护范围: {err}"));
                continue;
            }
        }
        match platform::mount_id(&child) {
            Ok(child_mount) if child_mount == mount => walk(guard, &child, child_mount, report),
            Ok(_) => report.push(&child, IssueKind::Pruned, "挂载边界，不进入"),
            Err(err) => report.push(&child, IssueKind::Error, format!("无法核验挂载身份: {err}")),
        }
    }
}

/// 内置建议与自定义命中的合并状态，按候选路径聚合。
#[derive(Default)]
struct Merged {
    suggestions: Vec<Suggestion>,
    custom: Option<(usize, MatchKind)>,
    failed: bool,
}

struct Suggestion {
    key: &'static str,
    label: String,
    licensed: bool,
}

/// 在本目录内裁定候选：自定义命中优先，内置建议需许可或证据，精确授权可补足许可。
fn decide(
    guard: &Guard,
    dir: &Path,
    mount: u64,
    entries: &[EntryInfo],
    types: &[ProjectType],
    report: &mut DiscoveryReport,
) -> Vec<Pending> {
    let snap = guard.config();
    let project_id = match identity_of_dir(dir) {
        Ok(id) => id,
        Err(reason) => {
            report.push(dir, IssueKind::Error, format!("{reason}，本目录不产生候选"));
            return Vec::new();
        }
    };
    let mut merged: BTreeMap<PathBuf, Merged> = BTreeMap::new();

    for project_type in types {
        let key = project::key_of(project_type);
        let view = project::project_view(project_type, dir);
        let label = view.type_name().to_owned();
        for rel in view.artifact_dirs() {
            let path = match resolve_builtin(guard, dir, rel, mount) {
                Ok(Some(path)) => path,
                Ok(None) => continue,
                Err((kind, reason)) => {
                    report.push(&dir.join(rel), kind, reason);
                    continue;
                }
            };
            let entry = merged.entry(path.clone()).or_default();
            let licensed = match license::level(key, rel) {
                Level::Direct => Ok(true),
                Level::Evidence => license::evidence_holds(key, &path, dir, &|p: &Path| {
                    evidence_guard(guard, p, mount)
                }),
                Level::Closed => Ok(false),
            };
            match licensed {
                Ok(licensed) => entry.suggestions.push(Suggestion {
                    key,
                    label: label.clone(),
                    licensed,
                }),
                Err(err) => {
                    entry.failed = true;
                    report.push(&path, IssueKind::Error, err.to_string());
                }
            }
        }
    }

    for (index, rule) in snap.custom_rules.iter().enumerate() {
        let anchored = rule.anchors.iter().any(|anchor| {
            entries
                .iter()
                .any(|e| e.kind == EntryKind::File && e.name == std::ffi::OsStr::new(anchor))
        });
        if !anchored {
            continue;
        }
        for entry in entries.iter().filter(|e| e.kind == EntryKind::Dir) {
            let best = rule
                .targets
                .iter()
                .filter_map(|pattern| pattern.matches(&entry.name))
                .max();
            if let Some(kind) = best {
                let slot = merged.entry(dir.join(&entry.name)).or_default();
                if slot.custom.is_none() {
                    slot.custom = Some((index, kind));
                }
            }
        }
    }

    let identified: Vec<&'static str> = types.iter().map(project::key_of).collect();
    let mut out = Vec::new();
    for (path, merged) in merged {
        if merged.failed {
            continue;
        }
        match guard.protection(&path) {
            Ok(Some(hit)) => {
                report.push(&path, IssueKind::Pruned, hit.why);
                continue;
            }
            Ok(None) => {}
            Err(err) => {
                report.push(&path, IssueKind::Error, format!("无法核验保护范围: {err}"));
                continue;
            }
        }
        if is_vcs_metadata(&path) {
            report.push(&path, IssueKind::Pruned, "版本控制元数据目录不得作为候选");
            continue;
        }
        match guard.is_scan_root(&path) {
            Ok(true) => {
                report.push(&path, IssueKind::Pruned, "扫描根本身不得作为候选");
                continue;
            }
            Ok(false) => {}
            Err(err) => {
                report.push(
                    &path,
                    IssueKind::Error,
                    format!("无法核验独立扫描根身份: {err}"),
                );
                continue;
            }
        }
        let path_id = match candidate_identity(&path) {
            Ok(Some(id)) => id,
            Ok(None) => {
                report.push(&path, IssueKind::Pruned, "候选为链接或非目录，不跟随");
                continue;
            }
            Err(reason) => {
                report.push(&path, IssueKind::Error, reason);
                continue;
            }
        };
        match platform::mount_id(&path) {
            Ok(path_mount) if path_mount == mount => {}
            Ok(_) => {
                report.push(&path, IssueKind::Pruned, "候选为挂载点，跨越挂载边界");
                continue;
            }
            Err(err) => {
                report.push(
                    &path,
                    IssueKind::Error,
                    format!("无法核验候选挂载身份: {err}"),
                );
                continue;
            }
        }
        let all_licensed = merged.suggestions.iter().all(|s| s.licensed);
        let has_suggestion = !merged.suggestions.is_empty();
        let owners_from_suggestions = unique_keys(merged.suggestions.iter().map(|s| s.key));

        // 现有矩阵中多级建议全部关闭。不能在外层项目就丢弃这份约束。
        if !all_licensed {
            let closed = report.closed.entry(path_id).or_insert_with(|| Closed {
                path: path.clone(),
                owners: Vec::new(),
                wildcard: false,
            });
            closed.owners.extend(&owners_from_suggestions);
        }
        let exact = matches!(merged.custom, Some((_, MatchKind::Exact)));
        if let Some(closed) = report.closed.get_mut(&path_id)
            && !exact
        {
            closed.wildcard |= merged.custom.is_some();
            continue;
        }
        let (source, type_label, rule_idle) = if let Some((index, _)) = merged.custom {
            let rule = &snap.custom_rules[index];
            (Source::Custom, rule.name.clone(), rule.idle)
        } else if let Some(first) = merged.suggestions.first() {
            (Source::Builtin, first.label.clone(), None)
        } else {
            continue;
        };
        out.push(Pending {
            mount,
            exact,
            has_suggestion,
            candidate: Candidate {
                project_root: dir.to_path_buf(),
                path,
                source,
                owners: if has_suggestion {
                    owners_from_suggestions
                } else {
                    unique_keys(identified.iter().copied())
                },
                type_label,
                rule_idle,
                project_id,
                path_id,
            },
        });
    }
    out
}

fn unique_keys(keys: impl Iterator<Item = &'static str>) -> Vec<&'static str> {
    let mut out: Vec<&'static str> = Vec::new();
    for key in keys {
        if !out.contains(&key) {
            out.push(key);
        }
    }
    out
}

/// 项目目录身份：无法读取或核验时返回错误，不得静默视为未知。
fn identity_of_dir(dir: &Path) -> Result<FileIdentity, String> {
    platform::identity_at(dir).map_err(|err| format!("无法核验项目目录身份: {err}"))
}

/// 版本控制元数据目录名（修复 R02）。
fn is_vcs_metadata(path: &Path) -> bool {
    matches!(
        path.file_name().and_then(|name| name.to_str()),
        Some(".git" | ".hg" | ".svn")
    )
}

/// 证据路径上每个目录的守卫：排除与挂载边界（修复 R04、L-04）。豁免标记由候选遍历统一处理。
///
/// 全局排除与挂载边界是已证明的独立保护分支，返回 `Protected`（不进入，不是故障）；
/// 排除身份或挂载身份无法核验是真实故障，返回 `Fault`。
fn evidence_guard(guard: &Guard, dir: &Path, mount: u64) -> Result<(), Refusal> {
    match guard.protection(dir) {
        Ok(Some(hit)) => return Err(Refusal::Protected(format!("证据路径{}", hit.why))),
        Ok(None) => {}
        Err(err) => return Err(Refusal::Fault(format!("无法核验证据路径保护范围: {err}"))),
    }
    match platform::mount_id(dir) {
        Ok(child_mount) if child_mount == mount => Ok(()),
        Ok(_) => Err(Refusal::Protected("证据路径跨越挂载边界".into())),
        Err(err) => Err(Refusal::Fault(format!("无法核验证据路径挂载身份: {err}"))),
    }
}

/// 候选必须是真实目录；链接与非目录返回 `Ok(None)`。身份不可核验返回错误。
fn candidate_identity(path: &Path) -> Result<Option<FileIdentity>, String> {
    let meta =
        platform::symlink_meta_opt(path).map_err(|err| format!("无法读取候选元数据: {err}"))?;
    let Some(meta) = meta else {
        return Ok(None);
    };
    if platform::unrecognized_reparse(&meta) {
        return Err("候选是无法识别的重解析点，无法核实边界".into());
    }
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Ok(None);
    }
    platform::identity_at(path)
        .map(Some)
        .map_err(|err| format!("无法核验候选身份: {err}"))
}

/// 沿内置相对路径逐层确认：不跟随链接，不进入排除、挂载或带豁免标记的中间目录。
/// 返回 `Ok(None)` 表示路径不存在或不是目录（非候选）。
fn resolve_builtin(
    guard: &Guard,
    dir: &Path,
    rel: &str,
    dir_mount: u64,
) -> Result<Option<PathBuf>, (IssueKind, String)> {
    let segments: Vec<&str> = rel.split('/').collect();
    let mut current = dir.to_path_buf();
    let mut mount = dir_mount;
    for (index, segment) in segments.iter().enumerate() {
        current.push(segment);
        let meta = match platform::symlink_meta_opt(&current) {
            Ok(Some(meta)) => meta,
            Ok(None) => return Ok(None),
            Err(err) => return Err((IssueKind::Error, format!("无法读取内置路径元数据: {err}"))),
        };
        if meta.file_type().is_symlink() {
            return Err((IssueKind::Pruned, "内置路径经过链接，不跟随".into()));
        }
        if platform::unrecognized_reparse(&meta) {
            return Err((
                IssueKind::Error,
                "内置路径含无法识别的重解析点，无法核实边界".into(),
            ));
        }
        if !meta.is_dir() {
            return Ok(None);
        }
        match guard.protection(&current) {
            Ok(Some(hit)) => {
                return Err((IssueKind::Pruned, format!("内置路径{}", hit.why)));
            }
            Ok(None) => {}
            Err(err) => {
                return Err((IssueKind::Error, format!("无法核验内置路径保护范围: {err}")));
            }
        }
        let child_mount = platform::mount_id(&current)
            .map_err(|err| (IssueKind::Error, format!("无法核验内置路径挂载身份: {err}")))?;
        if child_mount != mount {
            return Err((IssueKind::Pruned, "内置路径跨越挂载边界".into()));
        }
        mount = child_mount;
        let is_intermediate = index + 1 < segments.len();
        if is_intermediate
            && marker_present_any(&current, guard.config())
                .map_err(|reason| (IssueKind::Error, reason))?
        {
            return Err((IssueKind::Pruned, "内置路径中间目录存在豁免标记".into()));
        }
    }
    Ok(Some(current))
}

/// 同一对象在多个路径下出现时无法安全归并：保留的候选全部移除并报告。
fn dedupe(report: &mut DiscoveryReport) {
    let mut by_path: BTreeMap<PathBuf, Candidate> = BTreeMap::new();
    for candidate in std::mem::take(&mut report.candidates) {
        by_path.entry(candidate.path.clone()).or_insert(candidate);
    }
    let mut by_identity: BTreeMap<FileIdentity, BTreeSet<PathBuf>> = BTreeMap::new();
    for candidate in by_path.values() {
        by_identity
            .entry(candidate.path_id)
            .or_default()
            .insert(candidate.path.clone());
    }
    for paths in by_identity.values().filter(|paths| paths.len() > 1) {
        for path in paths {
            by_path.remove(path);
            report.push(
                path,
                IssueKind::Error,
                "同一对象出现在多个路径下，无法安全归并",
            );
        }
    }
    report.candidates = by_path.into_values().collect();
}

#[cfg(all(test, target_os = "linux"))]
mod alias_tests {
    //! 挂载快照失败与无法对应的语义（进程内合成快照 + 真实临时目录）。
    //! 真实绑定挂载下的保护关系见 tests/bind_mount_roots.rs。

    use super::*;
    use crate::mounts::MountView;
    use crate::mounts::Relations;
    use crate::testkit::{TestResult, prepare, project, run, snapshot, view};
    use std::fs;

    fn errors(report: &DiscoveryReport) -> Vec<&Issue> {
        report
            .issues
            .iter()
            .filter(|issue| issue.kind == IssueKind::Error)
            .collect()
    }

    #[test]
    fn an_unmappable_scan_root_is_a_local_failure_and_other_roots_continue() -> TestResult {
        let dir = tempfile::tempdir()?;
        let (p1, p2) = (dir.path().join("p1"), dir.path().join("p2"));
        project(&p1)?;
        project(&p2)?;
        let snap = snapshot(&[&p1, &p2], &[])?;
        let id = platform::mount_id(&p1)?;
        // 快照声称 p1 位于另一个挂载 999999，而内核实际报告的是 id：二者不一致。
        let report = run(
            &snap,
            view(
                &p1,
                &format!("999999 {id} 9:9 /x {} rw - ext4 x rw\n", p1.display()),
            ),
        )?;
        let failed: Vec<_> = errors(&report);
        assert_eq!(failed.len(), 1, "{:?}", report.issues);
        assert_eq!(failed[0].path, p1);
        assert!(failed[0].reason.contains("不一致"), "{}", failed[0].reason);
        assert_eq!(report.candidates.len(), 1, "其他根不受影响");
        assert!(report.candidates[0].path.starts_with(&p2));
        assert!(
            !report.candidates.iter().any(|c| c.path.starts_with(&p1)),
            "无法判断的根不得被遍历"
        );
        Ok(())
    }

    #[test]
    fn a_linux_root_without_aliases_is_still_refused_when_the_snapshot_mount_id_differs()
    -> TestResult {
        let dir = tempfile::tempdir()?;
        let (p1, p2) = (dir.path().join("p1"), dir.path().join("p2"));
        project(&p1)?;
        project(&p2)?;
        let snap = snapshot(&[&p1, &p2], &[])?;
        let actual = platform::mount_id(&p1)?;
        let guard = prepare(&snap, view(&p1, ""))?;
        let related = guard
            .relations(&p1)
            .and_then(|found| found.as_ref().ok())
            .ok_or("快照应推导出关系")?
            .clone();
        assert!(related.entries.is_empty(), "前提：没有任何别名");
        // 一致：正常扫描两个根。
        assert_eq!(discover(&guard).candidates.len(), 2);
        // 不一致：只拒绝 p1，p2 不受影响，且不进入 p1。
        let guard = guard.with_relations(&p1, Ok(related.with_mount(actual + 1)));
        let report = discover(&guard);
        let failed = errors(&report);
        assert_eq!(failed.len(), 1, "{:?}", report.issues);
        assert_eq!(failed[0].path, p1);
        assert!(
            failed[0].reason.contains("无法核验绑定挂载别名")
                && failed[0].reason.contains("与实际观察不一致"),
            "{}",
            failed[0].reason
        );
        assert_eq!(report.candidates.len(), 1);
        assert!(report.candidates[0].path.starts_with(&p2));
        Ok(())
    }

    /// L-19：没有挂载快照的平台（非 Linux）不得拿占位值与真实的非零挂载观察比较。
    /// 在 Linux 上以真实的非零挂载观察与“无快照”的关系走同一条公共发现与评估路径。
    #[test]
    fn a_platform_without_a_mount_snapshot_scans_an_ordinary_root_with_a_nonzero_observation()
    -> TestResult {
        let dir = tempfile::tempdir()?;
        let p = dir.path().join("p");
        project(&p)?;
        let snap = snapshot(&[&p], &[])?;
        assert_ne!(platform::mount_id(&p)?, 0, "前提：实际观察非零");
        let guard =
            prepare(&snap, view(&p, ""))?.with_relations(&p, Ok(Relations::without_snapshot()));
        let report = discover(&guard);
        assert!(errors(&report).is_empty(), "{:?}", report.issues);
        assert_eq!(report.candidates.len(), 1, "{:?}", report.issues);
        let outcomes = crate::evaluate::evaluate_all(
            &guard,
            report.candidates,
            &crate::evaluate::ProtectedSet::default(),
            std::time::SystemTime::now(),
        );
        assert_eq!(outcomes.len(), 1);
        assert!(
            matches!(&outcomes[0].verdict, crate::evaluate::Verdict::Eligible(_)),
            "{:?}",
            outcomes[0].verdict
        );
        Ok(())
    }

    /// 快照推出 `q` 是 `p` 的另一入口（`q` 是真实存在的普通目录，不是绑定挂载）。
    fn claim_alias(p: &Path, q: &Path) -> Result<MountView, String> {
        view(
            p,
            &format!(
                "7777 {} 9:9 {} {} rw - ext4 x rw\n",
                platform::mount_id(p).map_err(|err| err.to_string())?,
                p.display(),
                q.display()
            ),
        )
    }

    #[test]
    fn an_alias_that_is_not_the_same_directory_is_unverifiable_not_conflict_free() -> TestResult {
        let dir = tempfile::tempdir()?;
        let (p, q) = (dir.path().join("p"), dir.path().join("q"));
        project(&p)?;
        fs::create_dir_all(&q)?;
        let snap = snapshot(&[&p], &[])?;
        let report = run(&snap, claim_alias(&p, &q))?;
        assert!(
            report.candidates.is_empty(),
            "无法判断时不得继续: {:?}",
            report.candidates
        );
        let failed = errors(&report);
        assert_eq!(failed.len(), 1, "{:?}", report.issues);
        assert!(
            failed[0].reason.contains("与实际观察不一致"),
            "{}",
            failed[0].reason
        );
        Ok(())
    }

    #[test]
    fn an_alias_that_does_not_exist_is_unverifiable() -> TestResult {
        let dir = tempfile::tempdir()?;
        let (p, q) = (dir.path().join("p"), dir.path().join("missing"));
        project(&p)?;
        let snap = snapshot(&[&p], &[])?;
        let report = run(&snap, claim_alias(&p, &q))?;
        assert!(report.candidates.is_empty());
        let failed = errors(&report);
        assert_eq!(failed.len(), 1, "{:?}", report.issues);
        assert!(
            failed[0].reason.contains("实际不存在"),
            "{}",
            failed[0].reason
        );
        Ok(())
    }

    #[test]
    fn a_protected_alias_prunes_the_root_without_verifying_inside_the_protected_area() -> TestResult
    {
        let dir = tempfile::tempdir()?;
        let (p, q) = (dir.path().join("p"), dir.path().join("q"));
        project(&p)?;
        // q 被排除且不存在：词法排除先于任何文件系统访问，无需（也不能）核验它是否真是同一目录。
        let snap = snapshot(&[&p], &[&q])?;
        let report = run(&snap, claim_alias(&p, &q))?;
        assert!(report.candidates.is_empty());
        assert!(errors(&report).is_empty(), "{:?}", report.issues);
        assert!(
            report
                .issues
                .iter()
                .any(|issue| issue.kind == IssueKind::Pruned
                    && issue.path == p
                    && issue.reason.contains("绑定挂载")),
            "{:?}",
            report.issues
        );
        Ok(())
    }

    #[test]
    fn a_live_mountinfo_of_this_process_keeps_an_ordinary_root_working() -> TestResult {
        let dir = tempfile::tempdir()?;
        let p = dir.path().join("p");
        project(&p)?;
        let snap = snapshot(&[&p], &[])?;
        let report = run(&snap, MountView::load())?;
        assert_eq!(report.candidates.len(), 1, "{:?}", report.issues);
        assert!(errors(&report).is_empty(), "{:?}", report.issues);
        Ok(())
    }

    #[test]
    fn a_root_whose_protection_cannot_be_derived_is_a_local_failure_not_unprotected() -> TestResult
    {
        let dir = tempfile::tempdir()?;
        let (p1, p2) = (dir.path().join("p1"), dir.path().join("p2"));
        project(&p1)?;
        project(&p2)?;
        // p1 之下有两个同父同挂载点的挂载：无法确定哪个可见，推导该根的保护范围失败。
        let parent = platform::mount_id(&p1)?;
        let extra = format!(
            "21 {parent} 9:9 {p}/sub1 {p}/target rw - ext4 x rw\n22 {parent} 9:9 {p}/sub2 {p}/target rw - ext4 x rw\n",
            p = p1.display()
        );
        let snap = snapshot(&[&p1, &p2], &[])?;
        let report = run(&snap, view(dir.path(), &extra))?;
        let failed = errors(&report);
        assert_eq!(failed.len(), 1, "{:?}", report.issues);
        assert_eq!(failed[0].path, p1);
        assert!(
            failed[0].reason.contains("无法推导绑定挂载的保护范围"),
            "{}",
            failed[0].reason
        );
        assert_eq!(report.candidates.len(), 1, "其他根不受影响");
        assert!(report.candidates[0].path.starts_with(&p2));
        Ok(())
    }
}
