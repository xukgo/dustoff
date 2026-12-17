//! 预演报告的文本渲染（标准输出）。诊断与告警走标准错误，不混入本报告。

use std::fmt::Write as _;

use crate::config::Snapshot;
use crate::discovery::{Issue, IssueKind};
use crate::display::{escape_control, show_path};
use crate::evaluate::{Outcome, Verdict, fmt_dur};

/// 人类可读的字节数（二进制单位，两位小数）。
pub fn fmt_bytes(bytes: u64) -> String {
    const UNITS: [(&str, u64); 3] = [("GiB", 1 << 30), ("MiB", 1 << 20), ("KiB", 1 << 10)];
    for (unit, size) in UNITS {
        if bytes >= size {
            return format!("{:.2} {unit}", bytes as f64 / size as f64);
        }
    }
    format!("{bytes} B")
}

/// 渲染完整预演报告。
pub fn render(snap: &Snapshot, outcomes: &[Outcome], issues: &[Issue]) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "dustoff 预演（--dry-run）：未删除任何文件，未写入历史");
    let _ = writeln!(out, "配置: {}", show_path(&snap.config_path));
    let _ = writeln!(out, "扫描根: {} 个", snap.scan_roots.len());
    out.push('\n');

    let summary = Summary::of(outcomes, issues);
    let _ = writeln!(out, "{}", summary_line(&summary, outcomes.len()));
    if summary.estimated.is_none() {
        let _ = writeln!(
            out,
            "注意: 预计释放量超出可表示范围，估算不完整，不代表精确释放量。"
        );
    }
    if summary.failed > 0 || summary.issue_errors > 0 {
        let _ = writeln!(
            out,
            "注意: 存在局部故障，本次扫描范围不完整，结果不代表全部候选。"
        );
    }
    out.push('\n');

    if outcomes.is_empty() {
        out.push_str("未发现候选。\n");
    } else {
        out.push_str(&candidate_table(outcomes));
    }

    let reasons = reason_lines(outcomes);
    if !reasons.is_empty() {
        out.push_str("\n跳过与保留原因:\n");
        for line in reasons {
            let _ = writeln!(out, "  {line}");
        }
    }

    let issue_lines = issue_lines(issues);
    if !issue_lines.is_empty() {
        out.push_str("\n发现过程事项:\n");
        for line in issue_lines {
            let _ = writeln!(out, "  {line}");
        }
    }
    out
}

#[derive(Default)]
struct Summary {
    eligible: usize,
    partial: usize,
    skipped: usize,
    failed: usize,
    issue_errors: usize,
    /// 预计可释放字节总数；`None` 表示跨候选求和溢出，估算不完整，不得展示为精确值。
    estimated: Option<u64>,
}

impl Summary {
    fn of(outcomes: &[Outcome], issues: &[Issue]) -> Self {
        let mut summary = Self {
            estimated: Some(0),
            ..Self::default()
        };
        for outcome in outcomes {
            match &outcome.verdict {
                Verdict::Eligible(plan) => {
                    summary.estimated = summary
                        .estimated
                        .and_then(|total| total.checked_add(plan.estimated_bytes));
                    if plan.is_partial() {
                        summary.partial += 1;
                    } else {
                        summary.eligible += 1;
                    }
                }
                Verdict::Skipped { .. } => summary.skipped += 1,
                Verdict::Failed { .. } => summary.failed += 1,
            }
        }
        summary.issue_errors = issues.iter().filter(|i| i.kind == IssueKind::Error).count();
        summary
    }
}

/// 汇总行。预计释放量溢出时以“估算不完整”表示，不展示回绕或饱和后的数值。
fn summary_line(summary: &Summary, candidates: usize) -> String {
    format!(
        "候选 {} 个 | 可清理 {} 个 | 选择性清理 {} 个 | 跳过 {} 个 | 故障 {} 个 | 预计可释放 {}",
        candidates,
        summary.eligible,
        summary.partial,
        summary.skipped,
        summary.failed,
        estimate_text(summary.estimated),
    )
}

fn estimate_text(estimated: Option<u64>) -> String {
    match estimated {
        Some(bytes) => fmt_bytes(bytes),
        None => "超出可表示范围（估算不完整）".into(),
    }
}

fn status_of(verdict: &Verdict) -> String {
    match verdict {
        Verdict::Eligible(plan) if plan.is_partial() => "选择性清理".into(),
        Verdict::Eligible(_) => "可清理".into(),
        Verdict::Skipped { kind, .. } => format!("跳过({})", kind.label()),
        Verdict::Failed { .. } => "故障".into(),
    }
}

fn candidate_table(outcomes: &[Outcome]) -> String {
    let headers = ["状态", "预计释放", "闲置", "阈值", "来源", "类型", "路径"];
    let mut rows: Vec<[String; 7]> = Vec::with_capacity(outcomes.len());
    for outcome in outcomes {
        let candidate = &outcome.candidate;
        let (bytes, idle, threshold) = match &outcome.verdict {
            Verdict::Eligible(plan) => (
                fmt_bytes(plan.estimated_bytes),
                fmt_dur(plan.idle),
                fmt_dur(plan.threshold),
            ),
            _ => ("-".into(), "-".into(), "-".into()),
        };
        rows.push([
            status_of(&outcome.verdict),
            bytes,
            idle,
            threshold,
            candidate.source.label().into(),
            candidate.type_label.clone(),
            show_path(&candidate.path).to_string(),
        ]);
    }
    let mut widths = headers.map(display_width);
    for row in &rows {
        for (index, cell) in row.iter().enumerate() {
            widths[index] = widths[index].max(display_width(cell));
        }
    }
    let mut out = String::new();
    push_row(&mut out, &headers.map(str::to_owned), &widths);
    for row in &rows {
        push_row(&mut out, row, &widths);
    }
    out
}

fn push_row<const N: usize>(out: &mut String, cells: &[String; N], widths: &[usize; N]) {
    let mut line = String::new();
    for (index, cell) in cells.iter().enumerate() {
        if index + 1 == N {
            line.push_str(cell);
        } else {
            let pad = widths[index].saturating_sub(display_width(cell));
            line.push_str(cell);
            line.push_str(&" ".repeat(pad + 2));
        }
    }
    let _ = writeln!(out, "{}", line.trim_end());
}

/// 近似显示宽度：CJK 等宽字符计为 2 列。
fn display_width(text: &str) -> usize {
    text.chars().map(|c| if c.is_ascii() { 1 } else { 2 }).sum()
}

fn reason_lines(outcomes: &[Outcome]) -> Vec<String> {
    let mut lines = Vec::new();
    for outcome in outcomes {
        let path = show_path(&outcome.candidate.path);
        match &outcome.verdict {
            Verdict::Skipped { kind, reason } => {
                lines.push(format!(
                    "跳过  {path}  [{}] {}",
                    kind.label(),
                    escape_control(reason)
                ));
            }
            Verdict::Failed { reason } => {
                lines.push(format!("故障  {path}  {}", escape_control(reason)));
            }
            Verdict::Eligible(plan) => {
                for (kept, why) in &plan.preserved {
                    lines.push(format!("保留  {}  [{why}] 位于 {path} 内", show_path(kept)));
                }
            }
        }
    }
    lines
}

fn issue_lines(issues: &[Issue]) -> Vec<String> {
    issues
        .iter()
        .map(|issue| {
            let tag = match issue.kind {
                IssueKind::Pruned => "剪枝",
                IssueKind::Unlicensed => "未许可",
                IssueKind::Error => "故障",
            };
            format!(
                "[{tag}] {}  {}",
                show_path(&issue.path),
                escape_control(&issue.reason)
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytes_are_humanized_with_binary_units() {
        assert_eq!(fmt_bytes(512), "512 B");
        assert_eq!(fmt_bytes(2048), "2.00 KiB");
        assert_eq!(fmt_bytes(3 << 30), "3.00 GiB");
    }

    fn eligible(estimated_bytes: u64) -> crate::evaluate::Outcome {
        use crate::discovery::{Candidate, Source};
        use crate::evaluate::{Outcome, Plan, Verdict};
        use std::path::PathBuf;
        use std::time::Duration;
        Outcome {
            candidate: Candidate {
                project_root: PathBuf::from("/p"),
                path: PathBuf::from("/p/target"),
                source: Source::Builtin,
                owners: vec!["cargo"],
                type_label: "Cargo".into(),
                rule_idle: None,
                project_id: crate::platform::FileIdentity { dev: 1, ino: 1 },
                path_id: crate::platform::FileIdentity { dev: 1, ino: 2 },
            },
            verdict: Verdict::Eligible(Plan {
                idle: Duration::from_secs(1),
                threshold: Duration::from_secs(1),
                estimated_bytes,
                preserved: Vec::new(),
            }),
        }
    }

    #[test]
    fn cross_candidate_total_near_u64_max_is_reported_as_incomplete() {
        let outcomes = [eligible(u64::MAX - 1), eligible(1), eligible(1)];
        let summary = Summary::of(&outcomes, &[]);
        assert_eq!(summary.estimated, None, "溢出后不得回绕或饱和为精确数值");
        let text = summary_line(&summary, outcomes.len());
        assert!(text.contains("估算不完整"), "{text}");
        assert!(!text.contains(&fmt_bytes(u64::MAX)), "{text}");
    }

    #[test]
    fn cross_candidate_total_at_u64_max_is_still_exact() {
        let outcomes = [eligible(u64::MAX - 1), eligible(1)];
        let summary = Summary::of(&outcomes, &[]);
        assert_eq!(summary.estimated, Some(u64::MAX), "恰好可表示时仍为精确值");
    }
}
