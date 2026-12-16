//! 命令分发与单轮编排。
//!
//! 当前接通范围：`run --dry-run`（P1–P3）。其余命令返回“尚未接通”的失败，不进入清理流程。
//! 锁顺序：单实例锁 → 日志目录锁 → （真实模式的历史锁，P4 起接通）。释放按逆序进行。

use std::path::Path;
use std::time::SystemTime;

use crate::cli::{Cli, Command};
use crate::config::{self, INSTANCE_LOCK_NAME, LOG_LOCK_NAME};
use crate::discovery::{self, IssueKind};
use crate::evaluate::{self, Outcome, ProtectedSet, Verdict};
use crate::lock::{self, Acquire};
use crate::report;
use crate::runlog::{self, RunLog};

/// 成功完成，或仅有正常跳过/无候选。
pub const EXIT_OK: u8 = 0;
/// 整体失败：配置无效、必要锁无法建立（非正常竞争）、运行文件保护无法建立。
pub const EXIT_OVERALL: u8 = 1;
/// 局部失败：根不可访问、候选故障、审计路径不可表示等。
pub const EXIT_LOCAL: u8 = 2;

/// 按子命令分发，返回进程退出码。
pub fn dispatch(cli: Cli) -> u8 {
    let config = cli.config.as_deref();
    match cli.command {
        Command::Run { dry_run: true } => run_dry(config, cli.verbose),
        Command::Run { dry_run: false } => not_wired("run（真实清理）", "P5"),
        Command::Daemon { .. } => not_wired("daemon", "P6"),
        Command::History { .. } => not_wired("history", "P4"),
        Command::Init { .. } => not_wired("init", "P4"),
    }
}

fn not_wired(command: &str, phase: &str) -> u8 {
    eprintln!("ERROR {command} 尚未接通（计划阶段 {phase}），本次未执行任何操作。");
    EXIT_OVERALL
}

/// 单次预演：取锁 → 日志 → 保护集合 → 发现 → 评估 → 报告。
fn run_dry(config_path: Option<&Path>, verbose: bool) -> u8 {
    let snap = match config::load(config_path) {
        Ok(snap) => snap,
        Err(err) => {
            eprintln!("ERROR {err}");
            return EXIT_OVERALL;
        }
    };

    let instance_lock = match lock::acquire_exclusive(&snap.data_dir, INSTANCE_LOCK_NAME) {
        Ok(Acquire::Held(guard)) => guard,
        Ok(Acquire::Busy) => {
            eprintln!("WARN 另一 dustoff 实例正在运行（默认数据目录已被锁定），本轮跳过。");
            return EXIT_OK;
        }
        Err(err) => {
            eprintln!("ERROR 无法取得单实例锁: {err}");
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
            eprintln!("ERROR 无法取得日志目录锁: {err}");
            return EXIT_OVERALL;
        }
    };

    let runlog = match RunLog::open(&snap.log_dir, snap.log_max_bytes, snap.log_max_files) {
        Ok(log) => Some(log),
        Err(err) => {
            eprintln!("WARN 运行日志不可用，本次预演继续（不影响结果判定）: {err}");
            None
        }
    };
    if runlog::install(runlog.as_ref(), verbose).is_err() {
        eprintln!("WARN 诊断订阅者已存在，本次运行日志输出可能不完整。");
    }

    let protected = match ProtectedSet::build(&snap) {
        Ok(set) => set,
        Err(reason) => {
            eprintln!("ERROR 无法建立运行文件保护，拒绝预演: {reason}");
            return EXIT_OVERALL;
        }
    };

    tracing::info!(
        scan_roots = snap.scan_roots.len(),
        "预演开始（dry-run，不修改产物，不写历史）"
    );
    let found = discovery::discover(&snap);
    let outcomes = evaluate::evaluate_all(&snap, found.candidates, &protected, SystemTime::now());
    print!("{}", report::render(&snap, &outcomes, &found.issues));

    log_outcomes(&outcomes, &found.issues);
    if let Some(log) = &runlog
        && let Some(reason) = log.failure()
    {
        eprintln!("WARN 运行日志写入故障（预演结果不受影响）: {reason}");
    }
    let code = exit_code(&outcomes, &found.issues);
    drop(log_lock);
    drop(instance_lock);
    code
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
        let path = outcome.candidate.path.display();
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
            Verdict::Skipped { kind, reason } => {
                tracing::info!(path = %path, skip = kind.label(), reason = %reason, "候选跳过");
            }
            Verdict::Failed { reason } => {
                tracing::warn!(path = %path, reason = %reason, "候选局部故障");
            }
        }
    }
    for issue in issues {
        tracing::info!(path = %issue.path.display(), reason = %issue.reason, "发现事项");
    }
}
