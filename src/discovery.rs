//! 项目发现与候选合并。
//!
//! Dustoff 自主控制遍历：不跟随链接，在打开子目录前完成全局排除、扫描根入口、豁免标记
//! 与挂载边界检查。内置建议只使用 kondo-lib 的类型与产物路径映射；许可、证据、精确授权
//! 与优先级全部由本模块裁定。发现阶段只读，不产生任何删除权限。

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use kondo_lib::ProjectType;

use crate::config::Snapshot;
use crate::license::{self, Level};
use crate::platform::{self, FileIdentity};
use crate::project::{self, EntryInfo, EntryKind};
use crate::rules::MatchKind;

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
    /// 归属的规范类型键：内置候选为产生建议的类型；自定义候选为所属项目全部已识别类型。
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

/// 读取目录项（不跟随链接）。任一条目元数据失败都使整个目录读取失败，不得当作空目录。
pub fn read_entries(dir: &Path) -> io::Result<Vec<EntryInfo>> {
    let mut out = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        let kind = if file_type.is_symlink() {
            EntryKind::Symlink
        } else if file_type.is_dir() {
            EntryKind::Dir
        } else if file_type.is_file() {
            EntryKind::File
        } else {
            EntryKind::Other
        };
        out.push(EntryInfo {
            name: entry.file_name(),
            kind,
        });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

/// 执行一次完整发现：遍历全部扫描根，合并候选并去重。
pub fn discover(snap: &Snapshot) -> DiscoveryReport {
    let mut report = DiscoveryReport::default();
    for root in &snap.scan_roots {
        discover_root(snap, root, &mut report);
    }
    dedupe(&mut report);
    report.candidates.sort_by(|a, b| a.path.cmp(&b.path));
    report
}

/// 词法排除判断：路径等于排除目录或位于其下（按路径分量比较，`archive` 不影响 `archive-old`）。
pub fn is_excluded(snap: &Snapshot, path: &Path) -> bool {
    snap.exclude_paths
        .iter()
        .any(|excluded| path.starts_with(excluded))
}

/// 检查扫描根入口。根本身或其沿途目录被排除/带豁免标记时整棵根被剪枝。
fn discover_root(snap: &Snapshot, root: &Path, report: &mut DiscoveryReport) {
    match chain_prune(snap, root) {
        Ok(None) => {}
        Ok(Some(reason)) => return report.push(root, IssueKind::Pruned, reason),
        Err(reason) => return report.push(root, IssueKind::Error, reason),
    }
    let meta = match platform::symlink_meta_opt(root) {
        Ok(Some(meta)) => meta,
        Ok(None) => return report.push(root, IssueKind::Error, "扫描根不存在"),
        Err(err) => return report.push(root, IssueKind::Error, format!("无法访问扫描根: {err}")),
    };
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return report.push(
            root,
            IssueKind::Error,
            "扫描根不是普通目录（为链接或其他类型）",
        );
    }
    match platform::mount_id(root) {
        Ok(mount) => walk(snap, root, mount, report),
        Err(err) => report.push(
            root,
            IssueKind::Error,
            format!("无法核验扫描根挂载身份: {err}"),
        ),
    }
}

/// 从覆盖该入口的最外层配置根起，逐层检查排除与豁免标记（不向最外层根之外查找）。
fn chain_prune(snap: &Snapshot, root: &Path) -> Result<Option<String>, String> {
    let outer = snap
        .scan_roots
        .iter()
        .filter(|candidate| root.starts_with(candidate))
        .min_by_key(|candidate| candidate.components().count())
        .map(PathBuf::as_path)
        .unwrap_or(root);
    for node in root.ancestors().take_while(|node| node.starts_with(outer)) {
        if is_excluded(snap, node) {
            return Ok(Some("位于全局排除路径下".into()));
        }
        if marker_present(node, &snap.ignore_marker)? {
            return Ok(Some("沿途存在豁免标记".into()));
        }
    }
    Ok(None)
}

fn marker_present(dir: &Path, marker: &str) -> Result<bool, String> {
    platform::symlink_meta_opt(&dir.join(marker))
        .map(|meta| meta.is_some())
        .map_err(|err| format!("无法核实豁免标记 {}: {err}", dir.display()))
}

/// 遍历一个真实目录。调用前目录自身已通过入口与挂载检查。
fn walk(snap: &Snapshot, dir: &Path, mount: u64, report: &mut DiscoveryReport) {
    let entries = match read_entries(dir) {
        Ok(entries) => entries,
        Err(err) => return report.push(dir, IssueKind::Error, format!("读取目录失败: {err}")),
    };
    if marker_present_in(&entries, &snap.ignore_marker) {
        return report.push(dir, IssueKind::Pruned, "存在豁免标记，整棵子树受保护");
    }

    let types = project::detect(&entries);
    let decided = decide(snap, dir, mount, &entries, &types, report);
    let decided_paths: BTreeSet<PathBuf> = decided.iter().map(|c| c.path.clone()).collect();
    report.candidates.extend(decided);

    for entry in entries.iter().filter(|e| e.kind == EntryKind::Dir) {
        let child = dir.join(&entry.name);
        if decided_paths.contains(&child) {
            continue;
        }
        if snap.scan_roots.contains(&child) {
            report.push(&child, IssueKind::Pruned, "由独立扫描根处理");
            continue;
        }
        if is_excluded(snap, &child) {
            report.push(&child, IssueKind::Pruned, "位于全局排除路径下");
            continue;
        }
        match platform::mount_id(&child) {
            Ok(child_mount) if child_mount == mount => walk(snap, &child, child_mount, report),
            Ok(_) => report.push(&child, IssueKind::Pruned, "挂载边界，不进入"),
            Err(err) => report.push(&child, IssueKind::Error, format!("无法核验挂载身份: {err}")),
        }
    }
}

fn marker_present_in(entries: &[EntryInfo], marker: &str) -> bool {
    entries
        .iter()
        .any(|entry| entry.name == std::ffi::OsStr::new(marker))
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
    snap: &Snapshot,
    dir: &Path,
    mount: u64,
    entries: &[EntryInfo],
    types: &[ProjectType],
    report: &mut DiscoveryReport,
) -> Vec<Candidate> {
    let Some(project_id) = identity_of_dir(dir) else {
        report.push(
            dir,
            IssueKind::Error,
            "无法核验项目目录身份，本目录不产生候选",
        );
        return Vec::new();
    };
    let mut merged: BTreeMap<PathBuf, Merged> = BTreeMap::new();

    for project_type in types {
        let key = project::key_of(project_type);
        let view = project::project_view(project_type, dir);
        let label = view.type_name().to_owned();
        for rel in view.artifact_dirs() {
            let path = match resolve_builtin(snap, dir, rel, mount) {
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
                Level::Evidence => license::evidence_holds(key, &path, dir),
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
        if is_excluded(snap, &path) {
            report.push(&path, IssueKind::Pruned, "位于全局排除路径下");
            continue;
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
        let all_licensed = merged.suggestions.iter().all(|s| s.licensed);
        let has_suggestion = !merged.suggestions.is_empty();
        let owners_from_suggestions = unique_keys(merged.suggestions.iter().map(|s| s.key));

        if let Some((index, kind)) = merged.custom {
            if has_suggestion && !all_licensed && kind == MatchKind::Wild {
                report.push(
                    &path,
                    IssueKind::Unlicensed,
                    "内置未获默认许可，自定义仅通配命中，需精确名称授权",
                );
                continue;
            }
            let rule = &snap.custom_rules[index];
            let owners = if has_suggestion {
                owners_from_suggestions
            } else {
                unique_keys(identified.iter().copied())
            };
            out.push(Candidate {
                project_root: dir.to_path_buf(),
                path,
                source: Source::Custom,
                owners,
                type_label: rule.name.clone(),
                rule_idle: rule.idle,
                project_id,
                path_id,
            });
        } else if has_suggestion {
            if all_licensed {
                let label = merged
                    .suggestions
                    .first()
                    .map(|s| s.label.clone())
                    .unwrap_or_default();
                out.push(Candidate {
                    project_root: dir.to_path_buf(),
                    path,
                    source: Source::Builtin,
                    owners: owners_from_suggestions,
                    type_label: label,
                    rule_idle: None,
                    project_id,
                    path_id,
                });
            } else {
                report.push(
                    &path,
                    IssueKind::Unlicensed,
                    "内置建议未获默认许可，且无精确自定义规则授权",
                );
            }
        }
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

fn identity_of_dir(dir: &Path) -> Option<FileIdentity> {
    let meta = platform::symlink_meta_opt(dir).ok()??;
    platform::identity(&meta).ok()
}

/// 候选必须是真实目录；链接与非目录返回 `Ok(None)`。身份不可核验返回错误。
fn candidate_identity(path: &Path) -> Result<Option<FileIdentity>, String> {
    let meta =
        platform::symlink_meta_opt(path).map_err(|err| format!("无法读取候选元数据: {err}"))?;
    let Some(meta) = meta else {
        return Ok(None);
    };
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Ok(None);
    }
    platform::identity(&meta)
        .map(Some)
        .map_err(|err| format!("无法核验候选身份: {err}"))
}

/// 沿内置相对路径逐层确认：不跟随链接，不进入排除、挂载或带豁免标记的中间目录。
/// 返回 `Ok(None)` 表示路径不存在或不是目录（非候选）。
fn resolve_builtin(
    snap: &Snapshot,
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
        if !meta.is_dir() {
            return Ok(None);
        }
        if is_excluded(snap, &current) {
            return Err((IssueKind::Pruned, "内置路径位于全局排除路径下".into()));
        }
        let child_mount = platform::mount_id(&current)
            .map_err(|err| (IssueKind::Error, format!("无法核验内置路径挂载身份: {err}")))?;
        if child_mount != mount {
            return Err((IssueKind::Pruned, "内置路径跨越挂载边界".into()));
        }
        mount = child_mount;
        let is_intermediate = index + 1 < segments.len();
        if is_intermediate
            && marker_present(&current, &snap.ignore_marker)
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
