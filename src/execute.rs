//! 真实清理执行器：在持锁与临删复核后受限执行删除、属性重试及进度归并。
//!
//! 本模块不选择策略、不修改配置或日志，只按 [`ExecutionPlan`] 与 [`Guard`] 边界执行，
//! 并将已确认的移除进度与未知结果交回编排。

use std::collections::{BTreeMap, HashSet};
use std::ffi::OsStr;
use std::fs::{self, OpenOptions};
use std::path::Path;

use crate::evaluate::{BUILD_LOCK_NAMES, ExecutionPlan, PlannedDir, PreservedChild, PreservedKind};
use crate::history::{Status, audit::Outcome};
use crate::platform::{
    self, FileIdentity, LinkKind, LockProbe,
    delete::{
        DeleteOutcome, DirHandle, LeafExpectation, list_names, open_child_dir, pin_candidate,
        remove_empty_dir, remove_leaf, verify_dir,
    },
};
use crate::shield::{Cause, Gate, Guard};

/// 首次修改前配置复核或退出中断的原因（此时未对当前候选执行任何删除或属性修改）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BeforeModifyStop {
    ConfigChanged(String),
    ConfigUnreadable(String),
    Shutdown,
}

/// 单候选执行结果，明确区分未发生修改的停止与已进入删除后的审计结果。
#[derive(Debug)]
pub(crate) enum ExecOutcome {
    /// 未开始任何破坏性操作即因日志故障停止，不写入清理历史。
    LogFailedBeforeStart(String),
    /// 未开始任何破坏性操作即因新增豁免标记或身份变化跳过，不写入清理历史。
    SkippedBeforeStart(String),
    /// 未开始任何破坏性操作即因路径/边界无法核验停止，按局部故障退出 2，不写入清理历史。
    FailedBeforeStart(String),
    /// 临删复核完成、首次修改前因配置变化/配置不可读/退出请求停止，不写入清理历史。
    StoppedBeforeFirstModify(BeforeModifyStop),
    /// 已有明确审计状态（含已确认的锁拦截、成功、部分清理、失败或结果未知）。
    Recorded(Outcome),
}

struct State<'a> {
    guard: &'a Guard<'a>,
    candidate_path: &'a Path,
    log_ok: &'a dyn Fn() -> Result<(), String>,
    before_first_modify: &'a dyn Fn() -> Result<(), BeforeModifyStop>,
    deleted_links: BTreeMap<FileIdentity, u64>,
    attempted: bool,
    removed_entries: usize,
    reclaimed_bytes: u64,
    measurement_incomplete: bool,
    stop: Option<Stop>,
}

enum Stop {
    LogFailed(String),
    BeforeFirstModify(BeforeModifyStop),
    BusyLock(String),
    Marker(String),
    Error {
        reason: String,
        attribute_residual: bool,
    },
    Unknown {
        reason: String,
    },
}

#[cfg(test)]
pub(crate) fn execute_plan(
    guard: &Guard<'_>,
    plan: &ExecutionPlan,
    log_ok: &dyn Fn() -> Result<(), String>,
) -> ExecOutcome {
    execute_plan_with_gate(guard, plan, log_ok, &|| Ok(()))
}

pub(crate) fn execute_plan_with_gate(
    guard: &Guard<'_>,
    plan: &ExecutionPlan,
    log_ok: &dyn Fn() -> Result<(), String>,
    before_first_modify: &dyn Fn() -> Result<(), BeforeModifyStop>,
) -> ExecOutcome {
    if let Err(err) = log_ok() {
        return ExecOutcome::LogFailedBeforeStart(err);
    }

    let (anchor, cand_dir) = match pin_candidate(&plan.candidate.path, plan.tree.id, plan.mount) {
        Ok(pinned) => pinned,
        Err(reason) => return ExecOutcome::FailedBeforeStart(reason),
    };

    let mut state = State {
        guard,
        candidate_path: &plan.candidate.path,
        log_ok,
        before_first_modify,
        deleted_links: BTreeMap::new(),
        attempted: false,
        removed_entries: 0,
        reclaimed_bytes: 0,
        measurement_incomplete: false,
        stop: None,
    };

    state.execute_dir(&plan.candidate.path, &cand_dir, &plan.tree);
    drop(cand_dir);

    if state.stop.is_none() && !plan.tree.preserve_self {
        if let Err(err) = (state.log_ok)() {
            state.stop = Some(Stop::LogFailed(err));
        } else if let Err(stop) = check_outer_boundary(state.guard, state.candidate_path) {
            state.stop = Some(stop);
        } else if !state.attempted
            && let Err(err) = (state.before_first_modify)()
        {
            state.stop = Some(Stop::BeforeFirstModify(err));
        } else if let Some(parent) = anchor.parent() {
            state.attempted = true;
            match remove_empty_dir(parent, anchor.candidate_name(), plan.tree.id, plan.mount) {
                DeleteOutcome::Removed { .. } => {
                    state.removed_entries += 1;
                }
                DeleteOutcome::NotRemoved { reason, .. } => {
                    state.stop = Some(Stop::Error {
                        reason,
                        attribute_residual: false,
                    });
                }
                DeleteOutcome::Unknown {
                    reason,
                    attribute_residual,
                } => {
                    state.measurement_incomplete = true;
                    state.stop = Some(Stop::Unknown {
                        reason: format_unknown(&reason, attribute_residual),
                    });
                }
            }
        } else {
            state.stop = Some(Stop::Error {
                reason: "缺少候选父目录句柄，无法安全移除候选根".into(),
                attribute_residual: false,
            });
        }
    }

    finish_state(state, plan.tree.preserve_self)
}

fn finish_state(state: State<'_>, preserve_self: bool) -> ExecOutcome {
    match state.stop {
        None => ExecOutcome::Recorded(Outcome {
            status: if preserve_self {
                Status::Cleaned
            } else {
                Status::Deleted
            },
            reclaimed_bytes: state.reclaimed_bytes,
            error: None,
            measurement_incomplete: state.measurement_incomplete,
        }),
        Some(Stop::Unknown { reason }) => ExecOutcome::Recorded(Outcome {
            status: Status::Unknown,
            reclaimed_bytes: state.reclaimed_bytes,
            error: Some(reason),
            measurement_incomplete: true,
        }),
        Some(Stop::LogFailed(reason)) => {
            if state.removed_entries == 0 {
                ExecOutcome::LogFailedBeforeStart(reason)
            } else {
                ExecOutcome::Recorded(Outcome {
                    status: Status::Partial,
                    reclaimed_bytes: state.reclaimed_bytes,
                    error: Some(format!("运行日志写入故障，停止后续删除: {reason}")),
                    measurement_incomplete: state.measurement_incomplete,
                })
            }
        }
        Some(Stop::BeforeFirstModify(err)) => ExecOutcome::StoppedBeforeFirstModify(err),
        Some(Stop::BusyLock(reason)) => {
            if state.removed_entries == 0 {
                ExecOutcome::Recorded(Outcome {
                    status: Status::SkippedLocked,
                    reclaimed_bytes: 0,
                    error: None,
                    measurement_incomplete: false,
                })
            } else {
                ExecOutcome::Recorded(Outcome {
                    status: Status::Partial,
                    reclaimed_bytes: state.reclaimed_bytes,
                    error: Some(reason),
                    measurement_incomplete: state.measurement_incomplete,
                })
            }
        }
        Some(Stop::Marker(reason)) => {
            if state.removed_entries == 0 {
                ExecOutcome::SkippedBeforeStart(reason)
            } else {
                ExecOutcome::Recorded(Outcome {
                    status: Status::Partial,
                    reclaimed_bytes: state.reclaimed_bytes,
                    error: Some(reason),
                    measurement_incomplete: state.measurement_incomplete,
                })
            }
        }
        Some(Stop::Error {
            reason,
            attribute_residual,
        }) => {
            let reason = if attribute_residual {
                format!("{reason}（警告：原只读属性可能残留）")
            } else {
                reason
            };
            if state.removed_entries > 0 {
                ExecOutcome::Recorded(Outcome {
                    status: Status::Partial,
                    reclaimed_bytes: state.reclaimed_bytes,
                    error: Some(reason),
                    measurement_incomplete: state.measurement_incomplete,
                })
            } else if state.attempted {
                ExecOutcome::Recorded(Outcome {
                    status: Status::Failed,
                    reclaimed_bytes: 0,
                    error: Some(reason),
                    measurement_incomplete: false,
                })
            } else {
                ExecOutcome::FailedBeforeStart(reason)
            }
        }
    }
}

fn format_unknown(reason: &str, attribute_residual: bool) -> String {
    if attribute_residual {
        format!("{reason}（警告：已清除只读位但删除结果未知，存在属性残留风险）")
    } else {
        reason.to_owned()
    }
}

impl State<'_> {
    fn execute_dir(&mut self, dir_path: &Path, dir_handle: &DirHandle, plan: &PlannedDir) {
        for (sub_name, sub_plan) in &plan.dirs {
            if self.stop.is_some() {
                return;
            }
            if let Err(stop) = self.verify_dir_boundary(dir_path, dir_handle, plan) {
                self.stop = Some(stop);
                return;
            }
            let sub_handle = match open_child_dir(dir_handle, sub_name, sub_plan.id, sub_plan.mount)
            {
                Ok(handle) => handle,
                Err(reason) => {
                    self.stop = Some(Stop::Error {
                        reason,
                        attribute_residual: false,
                    });
                    return;
                }
            };
            let sub_path = dir_path.join(sub_name);
            self.execute_dir(&sub_path, &sub_handle, sub_plan);
            drop(sub_handle);

            if self.stop.is_some() {
                return;
            }
            if !sub_plan.preserve_self {
                if let Err(stop) = self.verify_dir_boundary(dir_path, dir_handle, plan) {
                    self.stop = Some(stop);
                    return;
                }
                if !self.attempted
                    && let Err(err) = (self.before_first_modify)()
                {
                    self.stop = Some(Stop::BeforeFirstModify(err));
                    return;
                }
                self.attempted = true;
                match remove_empty_dir(dir_handle, sub_name, sub_plan.id, sub_plan.mount) {
                    DeleteOutcome::Removed { .. } => {
                        self.removed_entries += 1;
                    }
                    DeleteOutcome::NotRemoved { reason, .. } => {
                        self.stop = Some(Stop::Error {
                            reason,
                            attribute_residual: false,
                        });
                        return;
                    }
                    DeleteOutcome::Unknown {
                        reason,
                        attribute_residual,
                    } => {
                        self.measurement_incomplete = true;
                        self.stop = Some(Stop::Unknown {
                            reason: format_unknown(&reason, attribute_residual),
                        });
                        return;
                    }
                }
            }
        }

        for leaf in &plan.leaves {
            if self.stop.is_some() {
                return;
            }
            if let Err(stop) = self.verify_dir_boundary(dir_path, dir_handle, plan) {
                self.stop = Some(stop);
                return;
            }
            let expected_nlink_now = if leaf.is_symlink {
                1
            } else {
                let deleted = self.deleted_links.get(&leaf.id).copied().unwrap_or(0);
                match leaf.nlink.checked_sub(deleted) {
                    Some(n) if n > 0 => n,
                    _ => {
                        self.stop = Some(Stop::Error {
                            reason: format!(
                                "文件 {} 剩余链接数与预期矛盾，停止操作",
                                crate::display::show_path(Path::new(&leaf.name))
                            ),
                            attribute_residual: false,
                        });
                        return;
                    }
                }
            };
            let expect = LeafExpectation {
                id: leaf.id,
                nlink_now: expected_nlink_now,
                len: leaf.len,
                is_symlink: leaf.is_symlink,
            };
            if !self.attempted
                && let Err(err) = (self.before_first_modify)()
            {
                self.stop = Some(Stop::BeforeFirstModify(err));
                return;
            }
            self.attempted = true;
            let mut retry_ok = || -> Result<(), String> {
                self.verify_dir_boundary(dir_path, dir_handle, plan)
                    .map_err(|stop| match stop {
                        Stop::LogFailed(r)
                        | Stop::BusyLock(r)
                        | Stop::Marker(r)
                        | Stop::Unknown { reason: r }
                        | Stop::Error { reason: r, .. } => r,
                        Stop::BeforeFirstModify(BeforeModifyStop::ConfigChanged(r))
                        | Stop::BeforeFirstModify(BeforeModifyStop::ConfigUnreadable(r)) => r,
                        Stop::BeforeFirstModify(BeforeModifyStop::Shutdown) => {
                            "收到退出请求，停止操作".into()
                        }
                    })
            };
            let outcome = remove_leaf(dir_handle, &leaf.name, &expect, plan.mount, &mut retry_ok);
            match outcome {
                DeleteOutcome::Removed {
                    reclaimed_bytes, ..
                } => {
                    self.removed_entries += 1;
                    self.reclaimed_bytes = self.reclaimed_bytes.saturating_add(reclaimed_bytes);
                    if !leaf.is_symlink {
                        *self.deleted_links.entry(leaf.id).or_insert(0) += 1;
                    }
                }
                DeleteOutcome::NotRemoved {
                    reason,
                    read_only_restored,
                } => {
                    self.stop = Some(Stop::Error {
                        reason: match read_only_restored {
                            Some(true) => format!("{reason}（已恢复原只读属性）"),
                            Some(false) => {
                                format!("{reason}（警告：原只读属性未能恢复，存在属性残留风险）")
                            }
                            None => reason,
                        },
                        attribute_residual: false,
                    });
                    return;
                }
                DeleteOutcome::Unknown {
                    reason,
                    attribute_residual,
                } => {
                    self.measurement_incomplete = true;
                    self.stop = Some(Stop::Unknown {
                        reason: format_unknown(&reason, attribute_residual),
                    });
                    return;
                }
            }
        }
    }

    fn verify_dir_boundary(
        &self,
        dir_path: &Path,
        dir_handle: &DirHandle,
        plan: &PlannedDir,
    ) -> Result<(), Stop> {
        (self.log_ok)().map_err(Stop::LogFailed)?;
        verify_dir(dir_handle, plan.id, plan.mount).map_err(|reason| Stop::Error {
            reason,
            attribute_residual: false,
        })?;
        check_outer_boundary(self.guard, self.candidate_path)?;
        verify_preserved_children(self.guard, dir_path, &plan.preserved_children)?;
        check_current_entries(self.guard, dir_path, dir_handle, plan)
    }
}

fn check_outer_boundary(guard: &Guard<'_>, candidate_path: &Path) -> Result<(), Stop> {
    match guard.gate(candidate_path) {
        Gate::Open => {}
        Gate::Pruned(hit) if hit.cause == Cause::Marker => {
            return Err(Stop::Marker(format!("沿途新增{}", hit.why)));
        }
        Gate::Pruned(hit) => {
            return Err(Stop::Error {
                reason: format!("沿途保护范围变化（{}）", hit.why),
                attribute_residual: false,
            });
        }
        Gate::Missing => {
            return Err(Stop::Error {
                reason: "候选或祖先目录已不存在".into(),
                attribute_residual: false,
            });
        }
        Gate::Unverifiable(reason) => {
            return Err(Stop::Error {
                reason,
                attribute_residual: false,
            });
        }
    }
    match guard.protection(candidate_path) {
        Ok(None) => Ok(()),
        Ok(Some(hit)) if hit.cause == Cause::Marker => {
            Err(Stop::Marker(format!("候选{}", hit.why)))
        }
        Ok(Some(hit)) => Err(Stop::Error {
            reason: format!("候选保护范围变化（{}）", hit.why),
            attribute_residual: false,
        }),
        Err(err) => Err(Stop::Error {
            reason: format!("无法复核候选保护边界: {err}"),
            attribute_residual: false,
        }),
    }
}

fn verify_preserved_children(
    guard: &Guard<'_>,
    dir_path: &Path,
    preserved: &[PreservedChild],
) -> Result<(), Stop> {
    for child in preserved {
        let path = dir_path.join(&child.name);
        let shown = crate::display::show_path(&path);
        match child.kind {
            PreservedKind::Excluded => match guard.protection_within_candidate(&path) {
                Ok(Some(hit)) if hit.cause == Cause::Excluded => {}
                Ok(Some(hit)) if hit.cause == Cause::Marker => {
                    return Err(Stop::Marker(format!("候选内部{shown}命中{}", hit.why)));
                }
                Ok(_) => {
                    return Err(Stop::Error {
                        reason: format!("保留排除路径 {shown} 状态发生变化，停止操作"),
                        attribute_residual: false,
                    });
                }
                Err(err) => {
                    return Err(Stop::Error {
                        reason: format!("无法复核保留排除路径 {shown}: {err}"),
                        attribute_residual: false,
                    });
                }
            },
            PreservedKind::ScanRoot => {
                let ok_root = guard.is_scan_root(&path).map_err(|err| Stop::Error {
                    reason: format!("无法复核独立扫描根 {shown}: {err}"),
                    attribute_residual: false,
                })?;
                let id_ok = platform::identity_at(&path)
                    .map(|id| Some(id) == child.id)
                    .unwrap_or(false);
                if !ok_root || !id_ok {
                    return Err(Stop::Error {
                        reason: format!("独立扫描根 {shown} 身份发生变化，停止操作"),
                        attribute_residual: false,
                    });
                }
            }
            PreservedKind::MountBoundary(expected_mount) => {
                let id_ok = platform::identity_at(&path)
                    .map(|id| Some(id) == child.id)
                    .unwrap_or(false);
                let mount_ok = platform::mount_id(&path)
                    .map(|m| m == expected_mount)
                    .unwrap_or(false);
                if !id_ok || !mount_ok {
                    return Err(Stop::Error {
                        reason: format!("保留挂载边界 {shown} 身份或挂载发生变化，停止操作"),
                        attribute_residual: false,
                    });
                }
            }
            PreservedKind::JunctionOrMountPoint => {
                let kind_ok = platform::link_kind_at(&path)
                    .map(|k| k == Some(LinkKind::MountPoint))
                    .unwrap_or(false);
                let id_ok = platform::identity_at(&path)
                    .map(|id| Some(id) == child.id)
                    .unwrap_or(false);
                let target_ok = fs::read_link(&path)
                    .map(|t| Some(t) == child.junction_target)
                    .unwrap_or(false);
                if !kind_ok || !id_ok || !target_ok {
                    return Err(Stop::Error {
                        reason: format!("保留挂载点或 Junction {shown} 类型、身份或映射发生变化"),
                        attribute_residual: false,
                    });
                }
            }
            #[cfg(windows)]
            PreservedKind::ReadonlyMultiHardlink => {
                let id_ok = platform::identity_at(&path)
                    .map(|id| Some(id) == child.id)
                    .unwrap_or(false);
                if !id_ok {
                    return Err(Stop::Error {
                        reason: format!("保留文件 {shown} 身份发生变化，停止操作"),
                        attribute_residual: false,
                    });
                }
            }
            PreservedKind::RunFile => {
                let id_ok = platform::identity_at(&path)
                    .map(|id| Some(id) == child.id)
                    .unwrap_or(false);
                if !id_ok {
                    return Err(Stop::Error {
                        reason: format!("保留文件 {shown} 身份发生变化，停止操作"),
                        attribute_residual: false,
                    });
                }
            }
        }
    }
    Ok(())
}

fn check_current_entries(
    guard: &Guard<'_>,
    dir_path: &Path,
    dir_handle: &DirHandle,
    plan: &PlannedDir,
) -> Result<(), Stop> {
    let names = list_names(dir_handle).map_err(|err| Stop::Error {
        reason: format!("无法复核目录项 {}: {err}", dir_path.display()),
        attribute_residual: false,
    })?;
    let mut known: HashSet<&OsStr> = HashSet::new();
    for (name, _) in &plan.dirs {
        known.insert(name.as_os_str());
    }
    for leaf in &plan.leaves {
        known.insert(leaf.name.as_os_str());
    }
    for child in &plan.preserved_children {
        known.insert(child.name.as_os_str());
    }

    for name in &names {
        if guard.config().is_marker_name(name) {
            return Err(Stop::Marker(format!(
                "目录 {} 内新增豁免标记",
                dir_path.display()
            )));
        }
        if !known.contains(name.as_os_str()) {
            let entry_path = dir_path.join(name);
            if BUILD_LOCK_NAMES.iter().any(|lock| name == OsStr::new(lock)) {
                let mut opts = OpenOptions::new();
                opts.read(true);
                match platform::open_no_follow(&entry_path, opts)
                    .and_then(|file| platform::probe_exclusive(&file))
                {
                    Ok(LockProbe::Busy) => {
                        return Err(Stop::BusyLock(format!(
                            "出现被占用的构建锁 {}",
                            entry_path.display()
                        )));
                    }
                    Ok(LockProbe::Free) => {}
                    Err(err) => {
                        return Err(Stop::Error {
                            reason: format!("新增构建锁探测失败 {}: {err}", entry_path.display()),
                            attribute_residual: false,
                        });
                    }
                }
            }
            return Err(Stop::Error {
                reason: format!("目录内新增未计划条目 {}，停止删除", entry_path.display()),
                attribute_residual: false,
            });
        }
    }

    // 检查已计划却尚未执行的构建锁是否被外部进程新近占用。
    for leaf in &plan.leaves {
        if !leaf.is_symlink
            && BUILD_LOCK_NAMES
                .iter()
                .any(|lock| leaf.name == OsStr::new(lock))
        {
            let entry_path = dir_path.join(&leaf.name);
            if !names.iter().any(|n| n == &leaf.name) {
                continue;
            }
            let mut opts = OpenOptions::new();
            opts.read(true);
            match platform::open_no_follow(&entry_path, opts)
                .and_then(|file| platform::probe_exclusive(&file))
            {
                Ok(LockProbe::Busy) => {
                    return Err(Stop::BusyLock(format!(
                        "构建锁被新近占用 {}",
                        entry_path.display()
                    )));
                }
                Ok(LockProbe::Free) => {}
                Err(err) => {
                    return Err(Stop::Error {
                        reason: format!("构建锁复核失败 {}: {err}", entry_path.display()),
                        attribute_residual: false,
                    });
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Snapshot;
    use crate::discovery;
    use crate::evaluate::{self, ExecutionPrep, ProtectedSet};
    use crate::shield::{Admitted, Guard};
    use std::fs::File;
    use std::io;
    use std::path::PathBuf;
    use std::time::{Duration, SystemTime};

    fn setup_cargo_fixture(
        root: &Path,
        extra_files: &[&str],
    ) -> Result<(Snapshot, tempfile::TempDir), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir_in(root)?;
        let projects = dir.path().join("projects");
        let logs = dir.path().join("logs");
        let home = dir.path().join("home");
        let data = dir.path().join("data");
        fs::create_dir_all(&logs)?;
        fs::create_dir_all(&home)?;
        fs::create_dir_all(&data)?;
        let proj = projects.join("demo");
        fs::create_dir_all(proj.join("target/debug/deps"))?;
        fs::write(proj.join("Cargo.toml"), "[package]\nname = \"demo\"\n")?;
        File::create(proj.join("target/debug/.cargo-lock"))?;
        for rel in extra_files {
            let full = proj.join("target").join(rel);
            if let Some(parent) = full.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(&full, b"payload")?;
        }
        age_dir(&projects, 10)?;

        let cfg = format!(
            "scan_roots = [\"{}\"]\ndefault_idle_time = \"72h\"\n[logging]\nlog_dir = \"{}\"\nhistory_file = \"{}\"\n",
            projects.display().to_string().replace('\\', "/"),
            logs.display().to_string().replace('\\', "/"),
            data.join("history.jsonl")
                .display()
                .to_string()
                .replace('\\', "/"),
        );
        let cfg_path = dir.path().join("config.toml");
        fs::write(&cfg_path, &cfg)?;
        let snap = crate::config::parse_snapshot(&cfg, cfg_path, Some(&home), data)?;
        Ok((snap, dir))
    }

    fn age_dir(root: &Path, days: u64) -> io::Result<()> {
        let when = SystemTime::now() - Duration::from_secs(days * 86_400);
        let mut stack = vec![root.to_path_buf()];
        let mut all = Vec::new();
        while let Some(cur) = stack.pop() {
            all.push(cur.clone());
            for entry in fs::read_dir(&cur)? {
                let p = entry?.path();
                if fs::symlink_metadata(&p)?.is_dir() {
                    stack.push(p);
                } else {
                    all.push(p);
                }
            }
        }
        all.sort_by_key(|p| std::cmp::Reverse(p.components().count()));
        for p in all {
            if !fs::symlink_metadata(&p)?.file_type().is_symlink() {
                let mut opts = OpenOptions::new();
                #[cfg(windows)]
                {
                    use std::os::windows::fs::OpenOptionsExt;
                    opts.access_mode(0x0100).custom_flags(0x0200_0000);
                }
                #[cfg(not(windows))]
                opts.read(true);
                if let Ok(f) = opts.open(&p) {
                    let _ = f.set_modified(when);
                }
            }
        }
        Ok(())
    }

    fn make_guard<'a>(snap: &'a Snapshot) -> Result<Guard<'a>, Box<dyn std::error::Error>> {
        let admitted = Admitted::admit(snap).map_err(|err| format!("{err:?}"))?;
        let view = crate::mounts::load()?;
        Ok(admitted.prepare(&view))
    }

    fn first_ready_plan<'a>(
        guard: &'a Guard<'a>,
    ) -> Result<Box<ExecutionPlan>, Box<dyn std::error::Error>> {
        let report = discovery::discover(guard);
        let cand = report
            .candidates
            .into_iter()
            .next()
            .ok_or("expected one candidate")?;
        match evaluate::prepare_execution(guard, &cand, &ProtectedSet::default(), SystemTime::now())
        {
            ExecutionPrep::Ready(plan) => Ok(plan),
            ExecutionPrep::Skipped { kind, reason } => {
                Err(format!("expected Ready plan, got Skipped({kind:?}): {reason}").into())
            }
            ExecutionPrep::Failed { reason } => {
                Err(format!("expected Ready plan, got Failed: {reason}").into())
            }
        }
    }

    #[test]
    fn log_failure_before_start_and_mid_delete_behaves_per_contract()
    -> Result<(), Box<dyn std::error::Error>> {
        let base = tempfile::tempdir()?;
        let (snap, _guard_dir) = setup_cargo_fixture(base.path(), &["a.bin", "b.bin"])?;
        let guard = make_guard(&snap)?;
        let plan = first_ready_plan(&guard)?;

        let target = plan.candidate.path.clone();
        let before_a = target.join("a.bin").exists();
        assert!(before_a);
        let out = execute_plan(&guard, &plan, &|| Err("disk offline".into()));
        assert!(
            matches!(out, ExecOutcome::LogFailedBeforeStart(_)),
            "{out:?}"
        );
        assert!(target.join("a.bin").exists() && target.join("b.bin").exists());

        // 中途日志故障：至少删除 a.bin 后再令 log_ok 失败 -> 记为 Partial 且 b.bin 仍在。
        let out2 = execute_plan(&guard, &plan, &|| {
            if target.join("a.bin").exists() {
                Ok(())
            } else {
                Err("injected log failure".into())
            }
        });
        match out2 {
            ExecOutcome::Recorded(rec) => {
                assert_eq!(rec.status, Status::Partial, "{rec:?}");
                assert!(rec.error.is_some(), "{rec:?}");
                assert!(target.join("b.bin").exists());
            }
            other => return Err(format!("expected Recorded Partial, got {other:?}").into()),
        }
        Ok(())
    }

    #[test]
    fn unexpected_new_entry_and_new_marker_stop_execution() -> Result<(), Box<dyn std::error::Error>>
    {
        let base = tempfile::tempdir()?;
        // 1) 未计划条目在开删前注入 -> FailedBeforeStart
        let (snap1, _d1) = setup_cargo_fixture(base.path(), &["a.bin"])?;
        let guard1 = make_guard(&snap1)?;
        let plan1 = first_ready_plan(&guard1)?;
        let surprise = plan1.candidate.path.join("surprise.tmp");
        fs::write(&surprise, b"new")?;
        let out1 = execute_plan(&guard1, &plan1, &|| Ok(()));
        assert!(
            matches!(out1, ExecOutcome::FailedBeforeStart(_)),
            "{out1:?}"
        );
        assert!(plan1.candidate.path.join("a.bin").exists());
        assert!(surprise.exists());

        // 2) .noclean 标记在开删前注入 -> SkippedBeforeStart
        let (snap2, _d2) = setup_cargo_fixture(base.path(), &["a.bin"])?;
        let guard2 = make_guard(&snap2)?;
        let plan2 = first_ready_plan(&guard2)?;
        fs::write(plan2.candidate.path.join(".noclean"), b"")?;
        let out2 = execute_plan(&guard2, &plan2, &|| Ok(()));
        assert!(
            matches!(out2, ExecOutcome::SkippedBeforeStart(_)),
            "{out2:?}"
        );
        assert!(plan2.candidate.path.join("a.bin").exists());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn symlink_swap_after_planning_refuses_and_keeps_target_intact()
    -> Result<(), Box<dyn std::error::Error>> {
        let base = tempfile::tempdir()?;
        let (snap, dir) = setup_cargo_fixture(base.path(), &["debug/victim.bin"])?;
        let sentinel = dir.path().join("outside_sentinel.txt");
        fs::write(&sentinel, b"do-not-delete")?;
        let guard = make_guard(&snap)?;
        let plan = first_ready_plan(&guard)?;

        let victim = plan.candidate.path.join("debug/victim.bin");
        fs::remove_file(&victim)?;
        std::os::unix::fs::symlink(&sentinel, &victim)?;

        let out = execute_plan(&guard, &plan, &|| Ok(()));
        match out {
            ExecOutcome::FailedBeforeStart(_) => {}
            ExecOutcome::Recorded(rec) => assert!(
                matches!(rec.status, Status::Failed | Status::Partial),
                "{rec:?}"
            ),
            other => return Err(format!("unexpected outcome: {other:?}").into()),
        }
        assert_eq!(fs::read(&sentinel)?, b"do-not-delete");
        assert!(victim.symlink_metadata()?.file_type().is_symlink());
        let _: PathBuf = sentinel;
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn junction_target_change_between_planning_and_execution_is_refused()
    -> Result<(), Box<dyn std::error::Error>> {
        fn mk_junction(link: &Path, target: &Path) -> io::Result<()> {
            let link: PathBuf = link.components().collect();
            let target: PathBuf = target.components().collect();
            let out = std::process::Command::new("cmd")
                .args(["/D", "/C", "mklink", "/J"])
                .arg(&link)
                .arg(&target)
                .output()?;
            if out.status.success() {
                Ok(())
            } else {
                Err(io::Error::other(format!(
                    "mklink /J failed: {}",
                    String::from_utf8_lossy(&out.stderr)
                )))
            }
        }

        let base = tempfile::tempdir()?;
        let (snap, dir) = setup_cargo_fixture(base.path(), &["a.bin"])?;
        let sentinel_a = dir.path().join("sentinel_a");
        let sentinel_b = dir.path().join("sentinel_b");
        fs::create_dir_all(&sentinel_a)?;
        fs::create_dir_all(&sentinel_b)?;
        fs::write(sentinel_a.join("keep_a.txt"), b"a")?;
        fs::write(sentinel_b.join("keep_b.txt"), b"b")?;

        let junction = dir.path().join("projects/demo/target/cache");
        mk_junction(&junction, &sentinel_a)?;
        age_dir(&dir.path().join("projects"), 10)?;

        let guard = make_guard(&snap)?;
        let plan = first_ready_plan(&guard)?;

        // 重建 Junction 指向不同目标目录：虽名称一致，映射目标变化必须触发停止且不动双方哨兵。
        fs::remove_dir(&junction)?;
        mk_junction(&junction, &sentinel_b)?;

        let out = execute_plan(&guard, &plan, &|| Ok(()));
        assert!(matches!(out, ExecOutcome::FailedBeforeStart(_)), "{out:?}");
        assert!(dir.path().join("projects/demo/target/a.bin").exists());
        assert_eq!(fs::read(sentinel_a.join("keep_a.txt"))?, b"a");
        assert_eq!(fs::read(sentinel_b.join("keep_b.txt"))?, b"b");
        Ok(())
    }

    #[test]
    fn before_first_modify_stops_cleanly_without_deleting_anything()
    -> Result<(), Box<dyn std::error::Error>> {
        let base = tempfile::tempdir()?;
        let (snap, _dir) = setup_cargo_fixture(base.path(), &["a.bin", "b.bin"])?;
        let guard = make_guard(&snap)?;
        let plan = first_ready_plan(&guard)?;

        for expected in [
            BeforeModifyStop::ConfigChanged("changed".into()),
            BeforeModifyStop::ConfigUnreadable("missing".into()),
            BeforeModifyStop::Shutdown,
        ] {
            let out = execute_plan_with_gate(&guard, &plan, &|| Ok(()), &|| Err(expected.clone()));
            match out {
                ExecOutcome::StoppedBeforeFirstModify(actual) => assert_eq!(actual, expected),
                other => {
                    return Err(format!("expected StoppedBeforeFirstModify, got {other:?}").into());
                }
            }
            assert!(plan.candidate.path.join("a.bin").exists());
            assert!(plan.candidate.path.join("b.bin").exists());
        }
        Ok(())
    }
}
