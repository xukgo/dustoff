//! 命令分发与单轮/daemon 编排。
//!
//! 锁顺序：单实例锁 → 日志目录锁 → 真实模式的历史文件排他锁。释放按逆序进行。

mod audit;

use std::path::Path;
use std::time::{Duration, SystemTime};

use crate::cli::{Cli, Command};
use crate::config::{self, INSTANCE_LOCK_NAME, LOG_LOCK_NAME, LogOutput, Snapshot};
use crate::discovery::{self, IssueKind, Source as DiscoverySource};
use crate::display;
use crate::evaluate::{self, Outcome, ProtectedSet, SkipKind, Verdict};
use crate::execute::{self, BeforeModifyStop, ExecOutcome};
use crate::history::{self, Status};
use crate::lock::{self, Acquire};
use crate::mounts::{self, MountView};
use crate::report;
use crate::runlog::{self, ActiveLogSlot, RunLog};
use crate::shield::{AdmitError, Admitted};
use crate::signals::SignalWatcher;

/// 成功完成，或仅有正常跳过/无候选。
pub const EXIT_OK: u8 = 0;
/// 整体失败：配置无效、必要锁无法建立（非正常竞争）、运行文件保护无法建立、
/// 挂载快照无法取得（无法建立可信的绑定挂载保护判断，本轮未执行扫描）。
pub const EXIT_OVERALL: u8 = 1;
/// 局部失败：根不可访问、候选故障、审计路径不可表示等。
pub const EXIT_LOCAL: u8 = 2;

/// 按子命令分发，返回进程退出码。
pub fn dispatch(cli: Cli) -> u8 {
    let config = cli.config.as_deref();
    match cli.command {
        Command::Run { dry_run: true } => run_dry(config, cli.verbose),
        Command::Run { dry_run: false } => run_real(config, cli.verbose),
        Command::Daemon { dry_run } => run_daemon(config, dry_run, cli.verbose),
        Command::History { limit, all, json } => {
            history(config, if all { usize::MAX } else { limit }, json)
                .unwrap_or_else(command_error)
        }
        Command::Init { force } => match config::init(config, force) {
            Ok(path) => {
                println!(
                    "已生成配置 {}，请填写 scan_roots 并先执行 dustoff run --dry-run。",
                    display::show_path(&path)
                );
                EXIT_OK
            }
            Err(err) => command_error(err),
        },
    }
}

fn command_error(err: impl std::fmt::Display) -> u8 {
    eprintln!("ERROR {}", display::escape_control(&err.to_string()));
    EXIT_OVERALL
}

fn history(
    config: Option<&Path>,
    limit: usize,
    json: bool,
) -> Result<u8, Box<dyn std::error::Error>> {
    let snap = config::load(config)?;
    let result = crate::history::query(&snap.history_path, limit)
        .map_err(|err| format!("{}: {err}", display::show_path(&snap.history_path)))?;
    result.output(std::io::stdout().lock(), json)?;
    if result.damaged > 0 {
        eprintln!("WARN 历史中有 {} 条损坏记录，统计不完整。", result.damaged);
        Ok(EXIT_LOCAL)
    } else {
        Ok(EXIT_OK)
    }
}

enum LogSink<'a> {
    InstallOnce { verbose: bool },
    Slot(&'a ActiveLogSlot),
}

struct SlotClear<'a>(Option<&'a ActiveLogSlot>);

impl Drop for SlotClear<'_> {
    fn drop(&mut self) {
        if let Some(slot) = self.0 {
            slot.set(None);
        }
    }
}

fn admit_snapshot<'a>(snap: &'a Snapshot, mode_label: &str) -> Result<Admitted<'a>, u8> {
    match Admitted::admit(snap) {
        Ok(admitted) => Ok(admitted),
        Err(AdmitError::Boundary(reason)) => {
            eprintln!(
                "ERROR 无法建立排除边界，拒绝{mode_label}: {}",
                display::escape_control(&reason)
            );
            Err(EXIT_OVERALL)
        }
        Err(AdmitError::ScanRoot(reason)) => {
            eprintln!(
                "ERROR 配置无效 [scan_roots]: {}",
                display::escape_control(&reason)
            );
            Err(EXIT_OVERALL)
        }
    }
}

fn run_dry(config_path: Option<&Path>, verbose: bool) -> u8 {
    let snap = match config::load(config_path) {
        Ok(snap) => snap,
        Err(err) => return command_error(err),
    };
    let Ok(admitted) = admit_snapshot(&snap, "预演") else {
        return EXIT_OVERALL;
    };
    run_dry_with(&snap, admitted, LogSink::InstallOnce { verbose })
}

/// 单次预演执行体（由 `run --dry-run` 与 `daemon --dry-run` 共用）：取锁 → 日志 → 保护集合 → 发现 → 评估 → 报告。
fn run_dry_with(snap: &Snapshot, admitted: Admitted<'_>, log_sink: LogSink<'_>) -> u8 {
    // 副作用之前核验运行文件位置（修复 L-02）：冲突时不创建任何锁或日志文件。
    if let Err(reason) = snap.check_run_file_conflicts() {
        eprintln!(
            "ERROR 运行文件路径冲突，拒绝预演（未创建任何锁或日志文件）: {}",
            display::escape_control(&reason)
        );
        return EXIT_OVERALL;
    }

    let instance_lock = match lock::acquire_exclusive(&snap.data_dir, INSTANCE_LOCK_NAME) {
        Ok(Acquire::Held(guard)) => guard,
        Ok(Acquire::Busy) => {
            eprintln!("WARN 另一 dustoff 实例正在运行（默认数据目录已被锁定），本轮跳过。");
            return EXIT_OK;
        }
        Err(err) => {
            eprintln!(
                "ERROR 无法取得单实例锁: {}",
                display::escape_control(&err.to_string())
            );
            return EXIT_OVERALL;
        }
    };

    let log_lock = match lock::acquire_exclusive(&snap.log_dir, LOG_LOCK_NAME) {
        Ok(Acquire::Held(guard)) => guard,
        Ok(Acquire::Busy) => {
            eprintln!("WARN 日志目录正被另一轮次使用，本轮跳过。");
            return EXIT_OK;
        }
        Err(err) => {
            eprintln!(
                "ERROR 无法取得日志目录锁: {}",
                display::escape_control(&err.to_string())
            );
            return EXIT_OVERALL;
        }
    };

    let runlog = if snap.log_output == LogOutput::Stdout {
        None
    } else {
        match RunLog::open(
            &snap.log_dir,
            snap.log_max_bytes,
            snap.log_max_files,
            &snap.reserved_non_log_files(),
        ) {
            Ok(log) => Some(log),
            Err(err) => {
                eprintln!(
                    "WARN 运行日志不可用，本次预演继续（不影响结果判定）: {}",
                    display::escape_control(&err.to_string())
                );
                None
            }
        }
    };
    let _slot_clear = match log_sink {
        LogSink::InstallOnce { verbose } => {
            let installed = if snap.log_output == LogOutput::Stdout {
                runlog::install_stdout(verbose)
            } else {
                runlog::install(runlog.as_ref(), verbose)
            };
            if installed.is_err() {
                eprintln!("WARN 诊断订阅者已存在，本次运行日志输出可能不完整。");
            }
            SlotClear(None)
        }
        LogSink::Slot(slot) => {
            slot.set(runlog.clone());
            SlotClear(Some(slot))
        }
    };

    let protected = match ProtectedSet::build(snap) {
        Ok(set) => set,
        Err(reason) => {
            eprintln!(
                "ERROR 无法建立运行文件保护，拒绝预演: {}",
                display::escape_control(&reason.to_string())
            );
            return EXIT_OVERALL;
        }
    };

    tracing::info!(
        scan_roots = snap.scan_roots.len(),
        "预演开始（dry-run，不修改产物，不写历史）"
    );
    let round = scan_round(admitted, &protected, mounts::load(), SystemTime::now());
    // 先输出报告，再写运行日志：日志写入（含轮转）发生在报告之后，输出被阻塞时不影响报告的完整性。
    print!("{}", round.stdout);
    log_outcomes(&round.outcomes, &round.issues);
    if let Some(log) = &runlog
        && let Some(reason) = log.failure()
    {
        eprintln!(
            "WARN 运行日志写入故障（预演结果不受影响）: {}",
            display::escape_control(&reason.to_string())
        );
    }
    drop(_slot_clear);
    drop(runlog);
    drop(log_lock);
    drop(instance_lock);
    round.code
}

#[derive(Default)]
struct RealSummary {
    deleted: usize,
    cleaned: usize,
    partial: usize,
    failed: usize,
    unknown: usize,
    skipped_locked: usize,
    skipped: usize,
    local_failed: bool,
    incomplete: bool,
    reclaimed_bytes: u128,
}

impl RealSummary {
    fn record_history(&mut self, rec: &history::audit::Outcome) {
        self.reclaimed_bytes += u128::from(rec.reclaimed_bytes);
        self.incomplete |= rec.measurement_incomplete || rec.status == Status::Unknown;
        match rec.status {
            Status::Deleted => self.deleted += 1,
            Status::Cleaned => self.cleaned += 1,
            Status::Partial => {
                self.partial += 1;
                self.local_failed = true;
            }
            Status::Failed => {
                self.failed += 1;
                self.local_failed = true;
            }
            Status::Unknown => {
                self.unknown += 1;
                self.local_failed = true;
            }
            Status::SkippedLocked => self.skipped_locked += 1,
        }
    }

    fn text(&self) -> String {
        let succeeded = self.deleted + self.cleaned;
        let size = u64::try_from(self.reclaimed_bytes)
            .map(report::fmt_bytes)
            .unwrap_or_else(|_| format!("{} B", self.reclaimed_bytes));
        format!(
            "成功 {succeeded}（整删 {} / 选择性 {}） | 部分清理 {} | 失败 {} | 结果未知 {} | 锁拦截 {} | 跳过 {} | 释放 {}",
            self.deleted,
            self.cleaned,
            self.partial,
            self.failed,
            self.unknown,
            self.skipped_locked,
            self.skipped,
            size
        )
    }
}

fn history_source(source: DiscoverySource) -> history::Source {
    match source {
        DiscoverySource::Builtin => history::Source::Kondo,
        DiscoverySource::Custom => history::Source::Custom,
    }
}

fn run_real(config_path: Option<&Path>, verbose: bool) -> u8 {
    let snap = match config::load(config_path) {
        Ok(snap) => snap,
        Err(err) => return command_error(err),
    };
    if snap.log_output == LogOutput::Stdout {
        return command_error(
            "配置无效 [logging.output]: 真实清理需要文件运行日志，请使用 output = \"file\""
                .to_owned(),
        );
    }
    let Ok(admitted) = admit_snapshot(&snap, "清理") else {
        return EXIT_OVERALL;
    };
    run_real_with(
        &snap,
        admitted,
        LogSink::InstallOnce { verbose },
        &|| false,
        false,
    )
}

fn verify_daemon_config_bytes(snap: &Snapshot) -> Result<(), BeforeModifyStop> {
    match config::read_raw_bytes(&snap.config_path) {
        Ok(bytes) if bytes == snap.raw_bytes => Ok(()),
        Ok(_) => Err(BeforeModifyStop::ConfigChanged(format!(
            "配置 {} 在本轮期间内容发生变化，放弃当前及后续候选",
            display::show_path(&snap.config_path)
        ))),
        Err(err) => Err(BeforeModifyStop::ConfigUnreadable(format!(
            "轮次内配置 {} 不可读或已丢失（{}），按全局授权不明停止本轮后续删除",
            display::show_path(&snap.config_path),
            err
        ))),
    }
}

fn run_real_with(
    snap: &Snapshot,
    admitted: Admitted<'_>,
    log_sink: LogSink<'_>,
    quit: &dyn Fn() -> bool,
    check_config: bool,
) -> u8 {
    let mut round = match audit::Round::open(snap) {
        Ok(round) => round,
        Err(audit::Error::Busy(which)) => {
            eprintln!("WARN {which}正忙，本轮跳过。");
            return EXIT_OK;
        }
        Err(err) => return command_error(err),
    };
    let slot_clear = match log_sink {
        LogSink::InstallOnce { verbose } => {
            if runlog::install(Some(round.log()), verbose).is_err() {
                eprintln!("WARN 诊断订阅者已存在，本次运行日志输出可能不完整。");
            }
            SlotClear(None)
        }
        LogSink::Slot(slot) => {
            slot.set(Some(round.log().clone()));
            SlotClear(Some(slot))
        }
    };

    let protected = match ProtectedSet::build(snap) {
        Ok(set) => set,
        Err(reason) => {
            tracing::error!(
                "无法建立运行文件保护，拒绝清理: {}",
                display::escape_control(&reason)
            );
            return EXIT_OVERALL;
        }
    };

    tracing::info!(scan_roots = snap.scan_roots.len(), "真实清理开始（run）");
    let view = match mounts::load() {
        Ok(view) => view,
        Err(reason) => {
            tracing::error!(
                "无法取得挂载快照，无法建立绑定挂载保护判断，本轮未执行扫描: {}",
                display::escape_control(&reason)
            );
            return EXIT_OVERALL;
        }
    };
    let guard = admitted.prepare(&view);
    let found = discovery::discover(&guard);
    let outcomes = evaluate::evaluate_all(&guard, found.candidates, &protected, SystemTime::now());
    for issue in &found.issues {
        tracing::info!(
            path = %display::show_path(&issue.path),
            reason = %display::escape_control(&issue.reason),
            "发现事项"
        );
    }

    let mut summary = RealSummary {
        local_failed: found.issues.iter().any(|i| i.kind == IssueKind::Error),
        ..RealSummary::default()
    };

    for outcome in outcomes {
        if quit() {
            tracing::info!("收到退出请求，本轮停止启动后续清理候选");
            break;
        }
        let shown = display::show_path(&outcome.candidate.path);
        match outcome.verdict {
            Verdict::Failed { reason } => {
                tracing::warn!(path = %shown, reason = %display::escape_control(&reason), "候选局部故障");
                summary.local_failed = true;
            }
            Verdict::Skipped {
                kind: SkipKind::Overlap,
                reason,
            } => {
                tracing::warn!(path = %shown, skip = SkipKind::Overlap.label(), reason = %display::escape_control(&reason), "候选跳过");
                summary.skipped += 1;
            }
            Verdict::Skipped {
                kind: SkipKind::Locked,
                reason,
            } => {
                let (Some(project_root), Some(artifact_path)) = (
                    outcome.candidate.project_root.to_str(),
                    outcome.candidate.path.to_str(),
                ) else {
                    tracing::warn!(path = %shown, "审计路径无法无损表示为 Unicode，跳过该候选");
                    summary.local_failed = true;
                    continue;
                };
                tracing::info!(path = %shown, skip = SkipKind::Locked.label(), reason = %display::escape_control(&reason), "候选跳过");
                let subject = history::audit::Subject {
                    project_root,
                    artifact_path,
                    project_type: &outcome.candidate.type_label,
                    source: history_source(outcome.candidate.source),
                    idle: std::time::Duration::ZERO,
                };
                if let Err(err) = round.locked(&subject) {
                    eprintln!("ERROR {}", display::escape_control(&err.to_string()));
                    return EXIT_OVERALL;
                }
                summary.skipped_locked += 1;
            }
            Verdict::Skipped { kind, reason } => {
                tracing::info!(path = %shown, skip = kind.label(), reason = %display::escape_control(&reason), "候选跳过");
                summary.skipped += 1;
            }
            Verdict::Eligible(initial_plan) => {
                let (Some(project_root), Some(artifact_path)) = (
                    outcome.candidate.project_root.to_str(),
                    outcome.candidate.path.to_str(),
                ) else {
                    tracing::warn!(path = %shown, "审计路径无法无损表示为 Unicode，跳过该候选");
                    summary.local_failed = true;
                    continue;
                };
                let mut subject = history::audit::Subject {
                    project_root,
                    artifact_path,
                    project_type: &outcome.candidate.type_label,
                    source: history_source(outcome.candidate.source),
                    idle: initial_plan.idle,
                };
                let before_first_modify = || -> Result<(), BeforeModifyStop> {
                    if quit() {
                        return Err(BeforeModifyStop::Shutdown);
                    }
                    if check_config {
                        verify_daemon_config_bytes(snap)?;
                    }
                    Ok(())
                };
                let step = round.run_candidate(&mut subject, |log_ok| {
                    match evaluate::prepare_execution(
                        &guard,
                        &outcome.candidate,
                        &protected,
                        SystemTime::now(),
                    ) {
                        evaluate::ExecutionPrep::Ready(exec_plan) => (
                            execute::execute_plan_with_gate(
                                &guard,
                                &exec_plan,
                                log_ok,
                                &before_first_modify,
                            ),
                            Some(exec_plan.idle),
                        ),
                        evaluate::ExecutionPrep::Skipped {
                            kind: SkipKind::Locked,
                            ..
                        } => (
                            ExecOutcome::Recorded(history::audit::Outcome {
                                status: Status::SkippedLocked,
                                reclaimed_bytes: 0,
                                error: None,
                                measurement_incomplete: false,
                            }),
                            None,
                        ),
                        evaluate::ExecutionPrep::Skipped { reason, .. } => {
                            (ExecOutcome::SkippedBeforeStart(reason), None)
                        }
                        evaluate::ExecutionPrep::Failed { reason } => {
                            (ExecOutcome::FailedBeforeStart(reason), None)
                        }
                    }
                });
                match step {
                    Err(err) => {
                        eprintln!("ERROR {}", display::escape_control(&err.to_string()));
                        return EXIT_OVERALL;
                    }
                    Ok(audit::CandidateStep::Skipped(reason)) => {
                        tracing::info!(path = %shown, reason = %display::escape_control(&reason), "临删复核跳过");
                        summary.skipped += 1;
                    }
                    Ok(audit::CandidateStep::FailedNoRecord(reason)) => {
                        tracing::warn!(path = %shown, reason = %display::escape_control(&reason), "临删复核局部故障");
                        summary.local_failed = true;
                    }
                    Ok(audit::CandidateStep::StoppedBeforeFirstModify(
                        BeforeModifyStop::ConfigChanged(reason),
                    )) => {
                        tracing::warn!(path = %shown, reason = %display::escape_control(&reason), "轮次内配置变化");
                        break;
                    }
                    Ok(audit::CandidateStep::StoppedBeforeFirstModify(
                        BeforeModifyStop::ConfigUnreadable(reason),
                    )) => {
                        tracing::error!(path = %shown, reason = %display::escape_control(&reason), "轮次内配置失效");
                        summary.local_failed = true;
                        break;
                    }
                    Ok(audit::CandidateStep::StoppedBeforeFirstModify(
                        BeforeModifyStop::Shutdown,
                    )) => {
                        tracing::info!(path = %shown, "收到退出请求，停止启动当前及后续候选");
                        break;
                    }
                    Ok(audit::CandidateStep::Recorded(rec)) => {
                        if let Some(err) = &rec.error {
                            tracing::warn!(
                                path = %shown,
                                status = ?rec.status,
                                reason = %display::escape_control(err),
                                "候选清理结果"
                            );
                        }
                        summary.record_history(&rec);
                    }
                }
            }
        }
    }

    let summary_text = summary.text();
    println!("dustoff 清理汇总: {summary_text}");
    if summary.incomplete {
        println!("注意: 存在结果未知或计量缺口，累计释放量仅为已确认下界。");
    }
    if summary.local_failed {
        println!("注意: 本轮存在局部故障，详情见日志与历史记录。");
    }
    drop(slot_clear);
    if let Err(err) = round.finish(&summary_text) {
        eprintln!("ERROR {}", display::escape_control(&err.to_string()));
        return EXIT_OVERALL;
    }
    if summary.local_failed {
        EXIT_LOCAL
    } else {
        EXIT_OK
    }
}

fn run_daemon(config_path: Option<&Path>, dry_run: bool, verbose: bool) -> u8 {
    let fixed_path = match config::resolve_config_path(config_path) {
        Ok(path) => path,
        Err(err) => return command_error(err),
    };
    let initial_snap = match config::load_fixed(&fixed_path) {
        Ok(snap) => snap,
        Err(err) => return command_error(err),
    };
    if initial_snap.log_output == LogOutput::Stdout {
        return command_error(
            "配置无效 [logging.output]: daemon 当前要求文件运行日志，请使用 output = \"file\""
                .to_owned(),
        );
    }
    let mode_label = if dry_run { "预演" } else { "清理" };
    if admit_snapshot(&initial_snap, mode_label).is_err() {
        return EXIT_OVERALL;
    }
    let signals = match SignalWatcher::install() {
        Ok(watcher) => watcher,
        Err(err) => return command_error(format!("无法注册退出信号处理器: {err}")),
    };
    let slot = ActiveLogSlot::new();
    if runlog::install_slot(&slot, verbose).is_err() {
        eprintln!("WARN 诊断订阅者已存在，daemon 运行日志输出可能不完整。");
    }

    let mut next_snap = Some(initial_snap);
    let mut last_interval = Duration::ZERO;
    if let Some(ref s) = next_snap {
        last_interval = s.check_interval;
    }

    loop {
        if signals.is_quit() {
            break;
        }
        let snap = match next_snap.take() {
            Some(snap) => snap,
            None => match config::load_fixed(&fixed_path) {
                Ok(loaded) => loaded,
                Err(err) => {
                    eprintln!("ERROR {}", display::escape_control(&err.to_string()));
                    if signals.wait_interval(last_interval) {
                        break;
                    }
                    continue;
                }
            },
        };
        if snap.log_output == LogOutput::Stdout {
            eprintln!(
                "ERROR 配置无效 [logging.output]: daemon 当前要求文件运行日志，请使用 output = \"file\""
            );
            if signals.wait_interval(last_interval) {
                break;
            }
            continue;
        }
        let Ok(admitted) = admit_snapshot(&snap, mode_label) else {
            if signals.wait_interval(last_interval) {
                break;
            }
            continue;
        };
        last_interval = snap.check_interval;
        if signals.is_quit() {
            break;
        }

        if dry_run {
            let _ = run_dry_with(&snap, admitted, LogSink::Slot(&slot));
        } else {
            let _ = run_real_with(
                &snap,
                admitted,
                LogSink::Slot(&slot),
                &|| signals.is_quit(),
                true,
            );
        }

        if signals.wait_interval(last_interval) {
            break;
        }
    }

    EXIT_OK
}

/// 一轮扫描的最终呈现：标准输出与退出码。终端诊断不在这里：它们只经 `tracing` 发出，
/// 由终端层与运行日志层各输出一次（见 [`runlog::subscriber`]），避免同一故障重复打印。
struct Round {
    stdout: String,
    code: u8,
    /// 供写入运行日志的明细；整体失败时为空。
    outcomes: Vec<Outcome>,
    issues: Vec<discovery::Issue>,
}

/// 发现、评估与报告。`mounts` 是本轮挂载快照的读取结果（单轮只读取一次，由调用方传入以便验证故障传播）。
///
/// 快照无法取得是整体性故障：没有它就无法建立绑定挂载保护判断，任何扫描根都不能判定，
/// 因此不执行任何扫描、不输出候选报告（不得呈现为“未发现候选”），退出码为整体失败。
/// 其余故障按影响范围由发现与评估结果汇总（见 [`exit_code`]）。
#[deny(
    clippy::print_stderr,
    clippy::print_stdout,
    reason = "终端诊断的唯一出口是 tracing 订阅者（终端层与运行日志层各输出一次）；报告文本由返回值交给调用方输出"
)]
fn scan_round(
    admitted: Admitted<'_>,
    protected: &ProtectedSet,
    mounts: Result<MountView, String>,
    now: SystemTime,
) -> Round {
    let view = match mounts {
        Ok(view) => view,
        Err(reason) => {
            // 唯一出口：`tracing`。终端层（默认 WARN 及以上）与运行日志层各输出一次；不另行打印。
            tracing::error!(
                "无法取得挂载快照，无法建立绑定挂载保护判断，本轮未执行扫描: {}",
                display::escape_control(&reason)
            );
            return Round {
                stdout: String::new(),
                code: EXIT_OVERALL,
                outcomes: Vec::new(),
                issues: Vec::new(),
            };
        }
    };
    let guard = admitted.prepare(&view);
    let found = discovery::discover(&guard);
    let outcomes = evaluate::evaluate_all(&guard, found.candidates, protected, now);
    Round {
        stdout: report::render(guard.config(), &outcomes, &found.issues),
        code: exit_code(&outcomes, &found.issues),
        outcomes,
        issues: found.issues,
    }
}

fn exit_code(outcomes: &[Outcome], issues: &[discovery::Issue]) -> u8 {
    let candidate_failed = outcomes
        .iter()
        .any(|outcome| matches!(outcome.verdict, Verdict::Failed { .. }));
    let discovery_failed = issues.iter().any(|issue| issue.kind == IssueKind::Error);
    if candidate_failed || discovery_failed {
        EXIT_LOCAL
    } else {
        EXIT_OK
    }
}

fn log_outcomes(outcomes: &[Outcome], issues: &[discovery::Issue]) {
    for outcome in outcomes {
        let path = display::show_path(&outcome.candidate.path);
        match &outcome.verdict {
            Verdict::Eligible(plan) => {
                tracing::info!(
                    path = %path,
                    idle_seconds = plan.idle.as_secs(),
                    estimated_bytes = plan.estimated_bytes,
                    partial = plan.is_partial(),
                    "候选合格（预演）"
                );
            }
            Verdict::Skipped {
                kind: SkipKind::Overlap,
                reason,
            } => {
                tracing::warn!(path = %path, skip = SkipKind::Overlap.label(), reason = %display::escape_control(reason), "候选跳过");
            }
            Verdict::Skipped { kind, reason } => {
                tracing::info!(path = %path, skip = kind.label(), reason = %display::escape_control(reason), "候选跳过");
            }
            Verdict::Failed { reason } => {
                tracing::warn!(path = %path, reason = %display::escape_control(reason), "候选局部故障");
            }
        }
    }
    for issue in issues {
        tracing::info!(path = %display::show_path(&issue.path), reason = %display::escape_control(&issue.reason), "发现事项");
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    //! 挂载快照故障从发现到最终退出码与报告的传播（修复 L-15）。
    //!
    //! 这些用例以进程内合成快照驱动 `scan_round`（真实的编排、发现、评估与报告渲染），
    //! 验证故障范围没有在模块交接时丢失。它们不是真实 procfs 故障的验证：
    //! 本项目不覆盖 `/proc/self/mountinfo`（相关操作此前被自动权限审查拒绝，不重试）。

    use super::*;
    use crate::config::Snapshot;
    use crate::testkit::{TestResult, project, snapshot, view};
    use std::path::PathBuf;

    fn round(snap: &Snapshot, mounts: Result<MountView, String>) -> Result<Round, String> {
        let protected = ProtectedSet::build(snap)?;
        let admitted = Admitted::admit(snap).map_err(|err| format!("{err:?}"))?;
        Ok(scan_round(admitted, &protected, mounts, SystemTime::now()))
    }

    fn two_projects() -> Result<(tempfile::TempDir, PathBuf, PathBuf), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let (p1, p2) = (dir.path().join("p1"), dir.path().join("p2"));
        project(&p1)?;
        project(&p2)?;
        Ok((dir, p1, p2))
    }

    /// 终端写入端的内存替身：与生产路径使用同一个订阅者构造函数（[`runlog::subscriber`]）。
    #[derive(Clone, Default)]
    struct Terminal(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

    impl std::io::Write for Terminal {
        fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
            self.0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .extend_from_slice(data);
            Ok(data.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl Terminal {
        fn text(&self) -> String {
            let bytes = self
                .0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            String::from_utf8_lossy(&bytes).into_owned()
        }
    }

    /// 一轮的全部可观察结果：返回值、实际终端诊断、运行日志文件内容（日志不可用时为 `None`）。
    struct Seen {
        round: Round,
        terminal: String,
        log: Option<String>,
    }

    /// 在与 `run_dry` 相同的订阅者（终端层 + 运行日志层）之下执行一轮并写出日志明细。
    fn observe(
        snap: &Snapshot,
        mounts: Result<MountView, String>,
        verbose: bool,
        with_log: bool,
    ) -> Result<Seen, Box<dyn std::error::Error>> {
        // 避免多线程并发调用 `with_default` 时触发 tracing 全局调用点兴趣缓存竞争。
        static OBSERVE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _trace_guard = OBSERVE_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let logs = tempfile::tempdir()?;
        let runlog = with_log
            .then(|| RunLog::open(logs.path(), 1 << 20, 3, &[]))
            .transpose()?;
        let terminal = Terminal::default();
        let writer = terminal.clone();
        let subscriber = runlog::subscriber(runlog.as_ref(), verbose, move || writer.clone());
        let round = tracing::subscriber::with_default(subscriber, || {
            let round = round(snap, mounts)?;
            log_outcomes(&round.outcomes, &round.issues);
            Ok::<_, String>(round)
        })?;
        drop(runlog);
        let log = with_log
            .then(|| std::fs::read_to_string(logs.path().join("dustoff.log")))
            .transpose()?;
        Ok(Seen {
            round,
            terminal: terminal.text(),
            log,
        })
    }

    const WHOLE: &str = "本轮未执行扫描";

    fn count(text: &str, needle: &str) -> usize {
        text.matches(needle).count()
    }

    fn assert_not_scanned(seen: &Seen, reason: &str, what: &str) {
        assert_eq!(seen.round.code, EXIT_OVERALL, "{what}: 整体失败退出码为 1");
        assert_eq!(
            seen.round.stdout, "",
            "{what}: 未执行扫描时不得输出候选报告"
        );
        // 终端：该整体故障恰好出现一次，带原始原因，不呈现为“未发现候选”或局部故障。
        assert_eq!(count(&seen.terminal, WHOLE), 1, "{what}: {}", seen.terminal);
        assert_eq!(
            count(&seen.terminal, reason),
            1,
            "{what}: {}",
            seen.terminal
        );
        assert!(seen.terminal.contains("ERROR"), "{what}: {}", seen.terminal);
        for wrong in ["未发现候选", "局部故障", "扫描范围不完整"] {
            assert!(!seen.terminal.contains(wrong), "{what}: {}", seen.terminal);
        }
        // 运行日志：有且只有一次对应的故障事件。
        if let Some(log) = &seen.log {
            assert_eq!(count(log, WHOLE), 1, "{what}: {log}");
            assert_eq!(count(log, reason), 1, "{what}: {log}");
        }
    }

    #[test]
    fn an_unreadable_snapshot_is_an_overall_failure_and_nothing_is_scanned() -> TestResult {
        let (_dir, p1, p2) = two_projects()?;
        let reason = "读取 /proc/self/mountinfo 失败: 模拟的 EIO";
        for (verbose, with_log) in [(false, true), (true, true), (false, false), (true, false)] {
            let snap = snapshot(&[&p1, &p2], &[])?;
            let seen = observe(&snap, Err(reason.into()), verbose, with_log)?;
            assert_not_scanned(&seen, reason, &format!("verbose={verbose} log={with_log}"));
            assert_eq!(seen.log.is_some(), with_log);
        }
        Ok(())
    }

    #[test]
    fn an_unparseable_snapshot_is_an_overall_failure_and_nothing_is_scanned() -> TestResult {
        let (_dir, p1, _p2) = two_projects()?;
        // 第四轮报告的截断记录：缺少来源与超级块选项。
        let parse = MountView::parse(b"1 0 8:1 / / rw - ext4")
            .err()
            .ok_or("应解析失败")?;
        for verbose in [false, true] {
            let snap = snapshot(&[&p1], &[])?;
            let seen = observe(&snap, Err(parse.clone()), verbose, true)?;
            assert_not_scanned(&seen, &parse, &format!("verbose={verbose}"));
        }
        Ok(())
    }

    #[test]
    fn healthy_scans_print_no_overall_failure_and_a_local_failure_is_not_duplicated() -> TestResult
    {
        // 正向对照：没有候选的正常运行，终端没有诊断，日志没有故障事件。
        let dir = tempfile::tempdir()?;
        let empty = dir.path().join("empty");
        std::fs::create_dir_all(&empty)?;
        let snap = snapshot(&[&empty], &[])?;
        let seen = observe(&snap, view(dir.path(), ""), false, true)?;
        assert_eq!(seen.round.code, EXIT_OK);
        assert_eq!(seen.terminal, "");
        assert!(!seen.log.as_deref().unwrap_or_default().contains("ERROR"));

        // 单个根失败、另一个根正常：局部故障，退出码 2，不含整体故障文字；
        // 每个事项在日志中一次、在 verbose 终端中一次。
        let (dir, p1, p2) = two_projects()?;
        let id = crate::platform::mount_id(&p1)?;
        let extra = format!("999999 {id} 9:9 /x {} rw - ext4 x rw\n", p1.display());
        for verbose in [false, true] {
            let snap = snapshot(&[&p1, &p2], &[])?;
            let seen = observe(&snap, view(dir.path(), &extra), verbose, true)?;
            assert_eq!(seen.round.code, EXIT_LOCAL, "{}", seen.round.stdout);
            let log = seen.log.as_deref().unwrap_or_default();
            assert_eq!(count(log, "无法核验绑定挂载别名"), 1, "{log}");
            assert_eq!(count(log, WHOLE), 0);
            assert_eq!(count(&seen.terminal, WHOLE), 0);
            assert_eq!(
                count(&seen.terminal, "无法核验绑定挂载别名"),
                usize::from(verbose),
                "{}",
                seen.terminal
            );
        }
        Ok(())
    }

    #[test]
    fn overall_failure_takes_priority_over_what_a_scan_would_have_reported() -> TestResult {
        // 如果扫描了，这个不存在的根会是局部故障（2）；整体失败优先，且不依据候选数量或报告内容推断。
        let dir = tempfile::tempdir()?;
        let missing = dir.path().join("missing");
        let snap = snapshot(&[&missing], &[])?;
        let local = round(&snap, view(dir.path(), ""))?;
        assert_eq!(local.code, EXIT_LOCAL, "{}", local.stdout);
        let overall = round(&snap, Err("模拟".into()))?;
        assert_eq!(overall.code, EXIT_OVERALL);
        Ok(())
    }

    #[test]
    fn one_unmappable_root_is_a_local_failure_and_the_other_root_is_still_reported() -> TestResult {
        let (dir, p1, p2) = two_projects()?;
        let snap = snapshot(&[&p1, &p2], &[])?;
        let id = crate::platform::mount_id(&p1)?;
        // 快照声称 p1 位于另一个挂载，与内核实际报告的挂载 ID 不一致。
        let extra = format!("999999 {id} 9:9 /x {} rw - ext4 x rw\n", p1.display());
        let outcome = round(&snap, view(dir.path(), &extra))?;
        assert_eq!(outcome.code, EXIT_LOCAL, "{}", outcome.stdout);
        assert!(outcome.stdout.contains("候选 1 个"), "{}", outcome.stdout);
        assert!(outcome.stdout.contains("p2"), "{}", outcome.stdout);
        assert!(
            outcome.stdout.contains("无法核验绑定挂载别名"),
            "{}",
            outcome.stdout
        );
        assert!(
            outcome.stdout.contains("扫描范围不完整"),
            "{}",
            outcome.stdout
        );
        Ok(())
    }

    /// L-19 的 Linux 反向保护：没有任何别名（同设备的其他挂载为零）时，快照与实际观察的挂载 ID 不一致
    /// 仍然是该根的局部故障，不得因为“没有别名”而跳过核对；另一个根的结果保留。
    #[test]
    fn a_mount_id_mismatch_is_a_local_failure_even_when_there_are_no_aliases() -> TestResult {
        let (dir, p1, p2) = two_projects()?;
        let snap = snapshot(&[&p1, &p2], &[])?;
        // 设备号 7:7 与根挂载（9:9）不同：p1 没有任何别名，但快照的挂载 ID 与实际观察不符。
        let id = crate::platform::mount_id(&p1)?;
        let extra = format!("999999 {id} 7:7 /x {} rw - ext4 x rw\n", p1.display());
        let outcome = round(&snap, view(dir.path(), &extra))?;
        assert_eq!(outcome.code, EXIT_LOCAL, "{}", outcome.stdout);
        assert!(outcome.stdout.contains("候选 1 个"), "{}", outcome.stdout);
        assert!(outcome.stdout.contains("p2"), "{}", outcome.stdout);
        assert!(
            outcome.stdout.contains("挂载信息与实际观察不一致"),
            "{}",
            outcome.stdout
        );
        Ok(())
    }

    #[test]
    fn healthy_roots_without_candidates_and_fully_pruned_roots_succeed() -> TestResult {
        let dir = tempfile::tempdir()?;
        let empty = dir.path().join("empty");
        let marked = dir.path().join("marked");
        std::fs::create_dir_all(&empty)?;
        std::fs::create_dir_all(&marked)?;
        std::fs::write(marked.join(".noclean"), b"")?;

        let snap = snapshot(&[&empty], &[])?;
        let outcome = round(&snap, view(dir.path(), ""))?;
        assert_eq!(outcome.code, EXIT_OK);
        assert!(outcome.stdout.contains("未发现候选"), "{}", outcome.stdout);

        // 全部根按策略剪枝：正常结果，不是故障。
        let snap = snapshot(&[&marked], &[])?;
        let outcome = round(&snap, view(dir.path(), ""))?;
        assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stdout);
        assert!(outcome.stdout.contains("沿途存在豁免标记") || outcome.stdout.contains("豁免标记"));
        Ok(())
    }

    #[test]
    fn a_confirmed_protection_through_an_alias_is_a_normal_pruning() -> TestResult {
        let (dir, p1, p2) = two_projects()?;
        let guard = dir.path().join("guard");
        std::fs::create_dir_all(guard.join("alias"))?;
        let snap = snapshot(&[&p1, &p2], &[&guard])?;
        let line = crate::testkit::bind(dir.path(), 7, &p1, &guard.join("alias"));
        let outcome = round(&snap, view(dir.path(), &line))?;
        assert_eq!(outcome.code, EXIT_OK, "{}", outcome.stdout);
        assert!(outcome.stdout.contains("候选 1 个"), "{}", outcome.stdout);
        assert!(
            outcome.stdout.contains("经绑定挂载的另一入口"),
            "{}",
            outcome.stdout
        );
        Ok(())
    }

    #[test]
    fn the_exit_code_follows_the_scope_of_each_fault_not_the_candidate_count() {
        let pruned = discovery::Issue {
            path: PathBuf::from("/x"),
            kind: IssueKind::Pruned,
            reason: String::new(),
        };
        let error = discovery::Issue {
            kind: IssueKind::Error,
            ..pruned.clone()
        };
        assert_eq!(exit_code(&[], &[]), EXIT_OK);
        assert_eq!(exit_code(&[], std::slice::from_ref(&pruned)), EXIT_OK);
        assert_eq!(exit_code(&[], &[pruned, error]), EXIT_LOCAL);
    }
}
