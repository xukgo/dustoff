//! 命令分发与单轮编排。
//!
//! 当前开放预演、初始化和只读历史查询。真实清理与调度保持关闭。
//! 锁顺序：单实例锁 → 日志目录锁 → （真实模式的历史锁，P4 起接通）。释放按逆序进行。

#[cfg_attr(
    not(test),
    allow(dead_code, reason = "P4 三锁编排仅用已知结果验证，真实清理入口仍关闭")
)]
mod audit;

use std::path::Path;
use std::time::SystemTime;

use crate::cli::{Cli, Command};
use crate::config::{self, INSTANCE_LOCK_NAME, LOG_LOCK_NAME};
use crate::discovery::{self, IssueKind};
use crate::display;
use crate::evaluate::{self, Outcome, ProtectedSet, Verdict};
use crate::lock::{self, Acquire};
use crate::mounts::{self, MountView};
use crate::report;
use crate::runlog::{self, RunLog};
use crate::shield::{AdmitError, Admitted};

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
        Command::Run { dry_run: false } => not_wired("run（真实清理）", "P5"),
        Command::Daemon { .. } => not_wired("daemon", "P6"),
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

fn not_wired(command: &str, phase: &str) -> u8 {
    eprintln!(
        "ERROR {command} 尚未接通（计划阶段 {}），本次未执行任何操作。",
        display::escape_control(phase)
    );
    EXIT_OVERALL
}

/// 单次预演：取锁 → 日志 → 保护集合 → 发现 → 评估 → 报告。
fn run_dry(config_path: Option<&Path>, verbose: bool) -> u8 {
    let snap = match config::load(config_path) {
        Ok(snap) => snap,
        Err(err) => {
            eprintln!("ERROR {}", display::escape_control(&err.to_string()));
            return EXIT_OVERALL;
        }
    };
    // 配置准入：排除边界与扫描根在任何副作用之前核验，失败是整体失败。通过后的 `Admitted` 只能经挂载快照得到可用的保护依据。
    let admitted = match Admitted::admit(&snap) {
        Ok(admitted) => admitted,
        Err(AdmitError::Boundary(reason)) => {
            eprintln!(
                "ERROR 无法建立排除边界，拒绝预演: {}",
                display::escape_control(&reason)
            );
            return EXIT_OVERALL;
        }
        Err(AdmitError::ScanRoot(reason)) => {
            eprintln!(
                "ERROR 配置无效 [scan_roots]: {}",
                display::escape_control(&reason)
            );
            return EXIT_OVERALL;
        }
    };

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

    let runlog = match RunLog::open(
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
    };
    if runlog::install(runlog.as_ref(), verbose).is_err() {
        eprintln!("WARN 诊断订阅者已存在，本次运行日志输出可能不完整。");
    }

    let protected = match ProtectedSet::build(&snap) {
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
    drop(log_lock);
    drop(instance_lock);
    round.code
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
