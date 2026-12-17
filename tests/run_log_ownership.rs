#![cfg(target_os = "linux")]
//! 运行日志归属清单与轮转（修订 R01）的端到端测试。
//!
//! 每个用例在独立临时沙箱中运行，子进程的 HOME 与 XDG 目录均指向沙箱。
//! 所有“他人文件”均放在沙箱内，验证其内容与字节在预演前后保持不变。

#[allow(dead_code, reason = "共享沙箱辅助函数，本测试二进制只使用其中一部分")]
mod common;
use common::*;
use serde_json::{Value, json};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::process::{Child, Command, Output, Stdio};
use std::time::UNIX_EPOCH;

const MANIFEST: &str = "dustoff-log-manifest.json";
const ACTIVE: &str = "dustoff.log";

/// 写入只含日志相关设置的配置：1 MB 上限、指定保留数量。
fn config_with(sandbox: &Sandbox, max_files: &str) -> TestResult {
    let body = format!(
        "scan_roots = [\"{{root}}/projects\"]\ndefault_idle_time = \"72h\"\n\
         [logging]\nlog_dir = \"{{root}}/logs\"\nmax_log_size_mb = 1\nmax_log_files = {max_files}\n"
    );
    sandbox.write_config(&body)?;
    Ok(())
}

/// 把活动日志补到超过 1 MB，使下一次写入必然轮转。活动日志由 Dustoff 登记，测试只扩展其长度。
fn grow_active(logs: &Path) -> TestResult {
    let mut file = OpenOptions::new().append(true).open(logs.join(ACTIVE))?;
    file.write_all(&vec![b'x'; 1_100_000])?;
    Ok(())
}

/// 已存在的 `dustoff.log.<seq>` 编号，升序。
fn rotated_seqs(logs: &Path) -> Result<Vec<u64>, Box<dyn std::error::Error>> {
    let mut seqs = Vec::new();
    for entry in fs::read_dir(logs)? {
        let name = entry?.file_name();
        let name = name.to_string_lossy();
        if let Some(rest) = name.strip_prefix("dustoff.log.")
            && let Ok(seq) = rest.parse::<u64>()
        {
            seqs.push(seq);
        }
    }
    seqs.sort_unstable();
    Ok(seqs)
}

fn manifest_value(logs: &Path) -> Result<Value, Box<dyn std::error::Error>> {
    let text = fs::read_to_string(logs.join(MANIFEST))?;
    Ok(serde_json::from_str(&text)?)
}

/// 清单中 `rotated` 记录的编号，升序。
fn manifest_rotated(logs: &Path) -> Result<Vec<u64>, Box<dyn std::error::Error>> {
    let value = manifest_value(logs)?;
    let mut seqs: Vec<u64> = value["rotated"]
        .as_array()
        .ok_or("rotated 不是数组")?
        .iter()
        .filter_map(|record| record["seq"].as_u64())
        .collect();
    seqs.sort_unstable();
    Ok(seqs)
}

/// 设备号与索引号，经不跟随链接的元数据读取。
fn identity(path: &Path) -> Result<(u64, u64), Box<dyn std::error::Error>> {
    let meta = fs::symlink_metadata(path)?;
    Ok((meta.dev(), meta.ino()))
}

/// 长度与修改时间（秒、纳秒）。
fn stamp(path: &Path) -> Result<(u64, u64, u32), Box<dyn std::error::Error>> {
    let meta = fs::symlink_metadata(path)?;
    let modified = meta.modified()?.duration_since(UNIX_EPOCH)?;
    Ok((meta.len(), modified.as_secs(), modified.subsec_nanos()))
}

fn spawn_dry_run(sandbox: &Sandbox) -> std::io::Result<Child> {
    Command::new(env!("CARGO_BIN_EXE_dustoff"))
        .env("HOME", sandbox.home())
        .env("XDG_CONFIG_HOME", sandbox.home().join(".config"))
        .arg("-c")
        .arg(sandbox.config())
        .args(["run", "--dry-run"])
        .current_dir(sandbox.root())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
}

/// 运行一次预演并要求退出码为 0；返回 stderr 文本供降级断言使用。
fn run_ok(sandbox: &Sandbox) -> Result<String, Box<dyn std::error::Error>> {
    let output: Output = sandbox.dry_run()?;
    let (stdout, stderr) = text(&output);
    assert_eq!(code(&output), 0, "stdout: {stdout}\nstderr: {stderr}");
    Ok(stderr)
}

fn init_with_one_run(sandbox: &Sandbox, max_files: &str) -> TestResult {
    config_with(sandbox, max_files)?;
    run_ok(sandbox)?;
    let logs = sandbox.log_dir();
    assert!(logs.join(ACTIVE).is_file(), "首次运行应创建活动日志");
    assert!(logs.join(MANIFEST).is_file(), "首次运行应建立清单");
    Ok(())
}

/// 轮转一次：补到超限后运行。
fn rotate_once(sandbox: &Sandbox) -> TestResult {
    grow_active(&sandbox.log_dir())?;
    run_ok(sandbox)?;
    Ok(())
}

/// 以清单格式写入一条轮转意图（模拟中断）。
fn write_pending(logs: &Path, seq: u64) -> TestResult {
    let old_id = identity(&logs.join(ACTIVE))?;
    let (len, mtime_s, mtime_ns) = stamp(&logs.join(ACTIVE))?;
    let mut value = manifest_value(logs)?;
    value["next_seq"] = json!(seq + 1);
    value["pending"] = json!({
        "seq": seq, "dev": old_id.0, "ino": old_id.1, "len": len,
        "mtime_s": mtime_s, "mtime_ns": mtime_ns,
        "token": value["active"]["token"].clone()
    });
    fs::write(logs.join(MANIFEST), serde_json::to_vec(&value)?)?;
    Ok(())
}

#[test]
fn r01_continuous_rotations_keep_only_the_newest_max_files() -> TestResult {
    let sandbox = Sandbox::new()?;
    init_with_one_run(&sandbox, "3")?;
    for _ in 0..5 {
        rotate_once(&sandbox)?;
    }
    let logs = sandbox.log_dir();
    assert_eq!(
        rotated_seqs(&logs)?,
        vec![3, 4, 5],
        "只保留最新 3 个已登记轮转文件"
    );
    assert_eq!(manifest_rotated(&logs)?, vec![3, 4, 5], "清单与目录一致");
    assert_eq!(manifest_value(&logs)?["next_seq"].as_u64(), Some(6));
    assert_eq!(
        manifest_value(&logs)?["active"]["ino"].as_u64(),
        Some(identity(&logs.join(ACTIVE))?.1),
        "活动日志由清单登记"
    );
    Ok(())
}

#[test]
fn r01_restarts_continue_the_persisted_sequence() -> TestResult {
    let sandbox = Sandbox::new()?;
    init_with_one_run(&sandbox, "5")?;
    rotate_once(&sandbox)?;
    let logs = sandbox.log_dir();
    assert_eq!(rotated_seqs(&logs)?, vec![1]);
    // 无超限的重启不得改变编号，也不得回绕。
    run_ok(&sandbox)?;
    run_ok(&sandbox)?;
    assert_eq!(rotated_seqs(&logs)?, vec![1]);
    assert_eq!(manifest_value(&logs)?["next_seq"].as_u64(), Some(2));
    rotate_once(&sandbox)?;
    assert_eq!(rotated_seqs(&logs)?, vec![1, 2], "重启后编号从清单继续");
    Ok(())
}

#[test]
fn r01_first_start_does_not_adopt_a_same_named_active_log() -> TestResult {
    let sandbox = Sandbox::new()?;
    config_with(&sandbox, "5")?;
    let logs = sandbox.log_dir();
    fs::create_dir_all(&logs)?;
    fs::write(logs.join(ACTIVE), b"user line\n")?;
    let stderr = run_ok(&sandbox)?;
    assert!(stderr.contains("运行日志不可用"), "{stderr}");
    assert_eq!(
        fs::read(logs.join(ACTIVE))?,
        b"user line\n",
        "不得追加用户文件"
    );
    assert!(
        !logs.join(MANIFEST).exists(),
        "无归属证据时不得建立清单认领"
    );
    assert!(rotated_seqs(&logs)?.is_empty());
    Ok(())
}

#[test]
fn r01_user_file_at_the_next_sequence_is_skipped_not_overwritten() -> TestResult {
    let sandbox = Sandbox::new()?;
    init_with_one_run(&sandbox, "5")?;
    rotate_once(&sandbox)?;
    let logs = sandbox.log_dir();
    fs::write(logs.join("dustoff.log.2"), b"user")?;
    rotate_once(&sandbox)?;
    assert_eq!(
        fs::read(logs.join("dustoff.log.2"))?,
        b"user",
        "用户文件不得被覆盖"
    );
    assert_eq!(rotated_seqs(&logs)?, vec![1, 2, 3]);
    assert_eq!(manifest_rotated(&logs)?, vec![1, 3], "被跳过的编号不登记");
    assert_eq!(manifest_value(&logs)?["next_seq"].as_u64(), Some(4));
    Ok(())
}

#[test]
fn r01_replaced_registered_rotated_file_is_never_deleted() -> TestResult {
    let sandbox = Sandbox::new()?;
    init_with_one_run(&sandbox, "1")?;
    rotate_once(&sandbox)?;
    let logs = sandbox.log_dir();
    fs::remove_file(logs.join("dustoff.log.1"))?;
    fs::write(logs.join("dustoff.log.1"), b"replacement")?;
    rotate_once(&sandbox)?;
    assert_eq!(
        fs::read(logs.join("dustoff.log.1"))?,
        b"replacement",
        "被替换的对象不得删除"
    );
    assert_eq!(manifest_rotated(&logs)?, vec![2], "失去证据的记录被移除");
    assert!(logs.join("dustoff.log.2").is_file());
    Ok(())
}

#[test]
fn r01_missing_manifest_with_active_log_degrades_and_changes_nothing() -> TestResult {
    let sandbox = Sandbox::new()?;
    init_with_one_run(&sandbox, "5")?;
    let logs = sandbox.log_dir();
    let active_before = fs::read(logs.join(ACTIVE))?;
    fs::remove_file(logs.join(MANIFEST))?;
    let stderr = run_ok(&sandbox)?;
    assert!(stderr.contains("运行日志不可用"), "{stderr}");
    assert_eq!(
        fs::read(logs.join(ACTIVE))?,
        active_before,
        "不得认领活动日志"
    );
    assert!(!logs.join(MANIFEST).exists(), "降级时不得重新建立清单");
    Ok(())
}

#[test]
fn r01_corrupt_manifest_degrades_and_is_preserved() -> TestResult {
    let sandbox = Sandbox::new()?;
    init_with_one_run(&sandbox, "5")?;
    let logs = sandbox.log_dir();
    fs::write(logs.join(MANIFEST), b"{ truncated")?;
    let active_before = fs::read(logs.join(ACTIVE))?;
    let stderr = run_ok(&sandbox)?;
    assert!(stderr.contains("运行日志不可用"), "{stderr}");
    assert_eq!(
        fs::read(logs.join(MANIFEST))?,
        b"{ truncated",
        "损坏清单原样保留"
    );
    assert_eq!(fs::read(logs.join(ACTIVE))?, active_before);
    Ok(())
}

#[test]
fn r01_unknown_version_and_path_fields_are_refused() -> TestResult {
    let sandbox = Sandbox::new()?;
    init_with_one_run(&sandbox, "5")?;
    let logs = sandbox.log_dir();
    let mut value = manifest_value(&logs)?;
    value["version"] = json!(3);
    fs::write(logs.join(MANIFEST), serde_json::to_vec(&value)?)?;
    let bytes_v2 = fs::read(logs.join(MANIFEST))?;
    let stderr = run_ok(&sandbox)?;
    assert!(stderr.contains("运行日志不可用"), "{stderr}");
    assert_eq!(fs::read(logs.join(MANIFEST))?, bytes_v2, "未知版本不得改写");

    // 含路径字段的清单：不得据以访问日志目录之外的文件。
    let outside = sandbox.root().join("outside.txt");
    fs::write(&outside, b"keep")?;
    let mut value = manifest_value(&logs)?;
    value["rotated"] = json!([{
        "seq": 1, "path": outside.display().to_string(), "dev": 0, "ino": 0,
        "len": 4, "mtime_s": 0, "mtime_ns": 0, "token": "0".repeat(32)
    }]);
    fs::write(logs.join(MANIFEST), serde_json::to_vec(&value)?)?;
    let stderr = run_ok(&sandbox)?;
    assert!(stderr.contains("运行日志不可用"), "{stderr}");
    assert_eq!(fs::read(&outside)?, b"keep", "清单不得引用外部路径");
    Ok(())
}

#[test]
fn r01_hard_linked_manifest_is_refused_without_touching_either_name() -> TestResult {
    let sandbox = Sandbox::new()?;
    init_with_one_run(&sandbox, "5")?;
    let logs = sandbox.log_dir();
    fs::hard_link(logs.join(MANIFEST), logs.join("alias.json"))?;
    let manifest_before = fs::read(logs.join(MANIFEST))?;
    let stderr = run_ok(&sandbox)?;
    assert!(stderr.contains("运行日志不可用"), "{stderr}");
    assert_eq!(fs::read(logs.join(MANIFEST))?, manifest_before);
    assert_eq!(fs::read(logs.join("alias.json"))?, manifest_before);
    Ok(())
}

#[test]
fn r01_rotated_file_gaining_a_second_link_is_kept_and_unregistered() -> TestResult {
    let sandbox = Sandbox::new()?;
    init_with_one_run(&sandbox, "1")?;
    rotate_once(&sandbox)?;
    let logs = sandbox.log_dir();
    let extra = sandbox.root().join("extra.log");
    fs::hard_link(logs.join("dustoff.log.1"), &extra)?;
    rotate_once(&sandbox)?;
    assert_eq!(
        fs::read(&extra)?,
        fs::read(logs.join("dustoff.log.1"))?,
        "两个名称均保留"
    );
    assert!(logs.join("dustoff.log.1").is_file(), "多链接对象不得删除");
    assert_eq!(manifest_rotated(&logs)?, vec![2]);
    Ok(())
}

#[test]
fn r01_leftover_manifest_temp_blocks_rotation_without_deletion() -> TestResult {
    let sandbox = Sandbox::new()?;
    init_with_one_run(&sandbox, "5")?;
    let logs = sandbox.log_dir();
    fs::write(logs.join("dustoff-log-manifest.json.tmp"), b"leftover")?;
    grow_active(&logs)?;
    let active_before = fs::read(logs.join(ACTIVE))?;
    let output = sandbox.dry_run()?;
    let (stdout, stderr) = text(&output);
    assert_eq!(code(&output), 0, "{stdout}\n{stderr}");
    assert!(stderr.contains("运行日志写入故障"), "{stderr}");
    assert_eq!(
        fs::read(logs.join("dustoff-log-manifest.json.tmp"))?,
        b"leftover"
    );
    assert_eq!(
        fs::read(logs.join(ACTIVE))?,
        active_before,
        "清单失败时不得改动活动日志"
    );
    assert!(rotated_seqs(&logs)?.is_empty());
    Ok(())
}

#[test]
fn r01_active_path_turned_into_a_directory_is_not_followed() -> TestResult {
    let sandbox = Sandbox::new()?;
    init_with_one_run(&sandbox, "5")?;
    let logs = sandbox.log_dir();
    fs::remove_file(logs.join(ACTIVE))?;
    fs::create_dir_all(logs.join(ACTIVE))?;
    fs::write(logs.join(ACTIVE).join("inner"), b"keep")?;
    let stderr = run_ok(&sandbox)?;
    assert!(stderr.contains("运行日志不可用"), "{stderr}");
    assert_eq!(fs::read(logs.join(ACTIVE).join("inner"))?, b"keep");
    Ok(())
}

#[test]
fn r01_interrupted_after_link_is_completed_on_next_start() -> TestResult {
    let sandbox = Sandbox::new()?;
    init_with_one_run(&sandbox, "5")?;
    let logs = sandbox.log_dir();
    let old_id = identity(&logs.join(ACTIVE))?;
    fs::hard_link(logs.join(ACTIVE), logs.join("dustoff.log.1"))?;
    write_pending(&logs, 1)?;
    run_ok(&sandbox)?;
    assert_eq!(
        identity(&logs.join("dustoff.log.1"))?,
        old_id,
        "轮转文件为原对象"
    );
    assert_ne!(
        identity(&logs.join(ACTIVE))?,
        old_id,
        "活动日志已换为新对象"
    );
    assert_eq!(manifest_rotated(&logs)?, vec![1]);
    assert!(manifest_value(&logs)?["pending"].is_null());
    Ok(())
}

#[test]
fn r01_interrupted_after_rename_is_committed_on_next_start() -> TestResult {
    let sandbox = Sandbox::new()?;
    init_with_one_run(&sandbox, "5")?;
    let logs = sandbox.log_dir();
    let old_id = identity(&logs.join(ACTIVE))?;
    // 意图必须先于改名落盘，改名后再中断即为本用例的场景。
    write_pending(&logs, 1)?;
    fs::rename(logs.join(ACTIVE), logs.join("dustoff.log.1"))?;
    run_ok(&sandbox)?;
    assert_eq!(identity(&logs.join("dustoff.log.1"))?, old_id);
    assert_eq!(manifest_rotated(&logs)?, vec![1]);
    assert!(logs.join(ACTIVE).is_file(), "应创建新的活动日志");
    Ok(())
}

#[test]
fn r01_interrupted_before_link_only_clears_the_intent() -> TestResult {
    let sandbox = Sandbox::new()?;
    init_with_one_run(&sandbox, "5")?;
    let logs = sandbox.log_dir();
    let old_id = identity(&logs.join(ACTIVE))?;
    write_pending(&logs, 1)?;
    run_ok(&sandbox)?;
    assert_eq!(
        identity(&logs.join(ACTIVE))?,
        old_id,
        "未开始的轮转不改动活动日志"
    );
    assert!(manifest_value(&logs)?["pending"].is_null());
    assert!(manifest_rotated(&logs)?.is_empty());
    Ok(())
}

#[test]
fn r01_interrupted_with_foreign_target_leaves_the_target_untouched() -> TestResult {
    let sandbox = Sandbox::new()?;
    init_with_one_run(&sandbox, "5")?;
    let logs = sandbox.log_dir();
    let old_id = identity(&logs.join(ACTIVE))?;
    fs::write(logs.join("dustoff.log.1"), b"foreign")?;
    write_pending(&logs, 1)?;
    run_ok(&sandbox)?;
    assert_eq!(fs::read(logs.join("dustoff.log.1"))?, b"foreign");
    assert_eq!(identity(&logs.join(ACTIVE))?, old_id);
    assert!(manifest_value(&logs)?["pending"].is_null());
    Ok(())
}

#[test]
fn r01_two_processes_on_one_log_directory_keep_the_manifest_consistent() -> TestResult {
    let sandbox = Sandbox::new()?;
    init_with_one_run(&sandbox, "5")?;
    let logs = sandbox.log_dir();
    grow_active(&logs)?;
    let mut first = spawn_dry_run(&sandbox)?;
    let mut second = spawn_dry_run(&sandbox)?;
    assert!(first.wait()?.success());
    assert!(second.wait()?.success());
    // 同一时刻至多一个进程取得日志目录锁；无论顺序如何，结果只能是一次轮转。
    assert_eq!(rotated_seqs(&logs)?, vec![1]);
    assert_eq!(manifest_rotated(&logs)?, vec![1]);
    let (len, mtime_s, mtime_ns) = stamp(&logs.join("dustoff.log.1"))?;
    let record = manifest_value(&logs)?["rotated"][0].clone();
    assert_eq!(record["len"].as_u64(), Some(len));
    assert_eq!(record["mtime_s"].as_u64(), Some(mtime_s));
    assert_eq!(record["mtime_ns"].as_u64(), Some(u64::from(mtime_ns)));
    Ok(())
}

#[test]
fn preview_keeps_config_history_and_unrelated_files_unchanged() -> TestResult {
    let sandbox = Sandbox::new()?;
    let history = sandbox.root().join("history.jsonl");
    let body = format!(
        "scan_roots = [\"{{root}}/projects\"]\ndefault_idle_time = \"72h\"\n\
         [logging]\nlog_dir = \"{{root}}/logs\"\nmax_log_size_mb = 1\nmax_log_files = 2\n\
         history_file = \"{}\"\n",
        history.display()
    );
    sandbox.write_config(&body)?;
    fs::write(&history, b"{\"history\":true}\n")?;
    let logs = sandbox.log_dir();
    fs::create_dir_all(&logs)?;
    fs::write(logs.join("notes.txt"), b"unrelated")?;
    let config_before = fs::read(sandbox.config())?;
    let history_before = fs::read(&history)?;
    run_ok(&sandbox)?;
    for _ in 0..3 {
        rotate_once(&sandbox)?;
    }
    assert_eq!(fs::read(sandbox.config())?, config_before, "配置内容不变");
    assert_eq!(fs::read(&history)?, history_before, "历史内容不变");
    assert_eq!(
        fs::read(logs.join("notes.txt"))?,
        b"unrelated",
        "无关文件不变"
    );
    Ok(())
}

#[test]
fn r08_extreme_max_log_files_is_accepted_without_probing() -> TestResult {
    let sandbox = Sandbox::new()?;
    init_with_one_run(&sandbox, "9223372036854775807")?;
    rotate_once(&sandbox)?;
    let logs = sandbox.log_dir();
    assert_eq!(
        rotated_seqs(&logs)?,
        vec![1],
        "极大保留数不得引起编号探测或额外文件"
    );
    Ok(())
}

#[test]
fn r01_symlinked_active_path_is_refused_and_target_untouched() -> TestResult {
    let sandbox = Sandbox::new()?;
    init_with_one_run(&sandbox, "5")?;
    let logs = sandbox.log_dir();
    let victim = sandbox.root().join("victim.txt");
    fs::write(&victim, b"keep")?;
    fs::remove_file(logs.join(ACTIVE))?;
    std::os::unix::fs::symlink(&victim, logs.join(ACTIVE))?;
    let stderr = run_ok(&sandbox)?;
    assert!(stderr.contains("运行日志不可用"), "{stderr}");
    assert_eq!(fs::read(&victim)?, b"keep", "符号链接目标不得被追加");
    Ok(())
}

#[test]
fn r01_symlinked_manifest_is_refused_and_target_untouched() -> TestResult {
    let sandbox = Sandbox::new()?;
    init_with_one_run(&sandbox, "5")?;
    let logs = sandbox.log_dir();
    let victim = sandbox.root().join("victim.json");
    fs::write(&victim, fs::read(logs.join(MANIFEST))?)?;
    let before = fs::read(&victim)?;
    fs::remove_file(logs.join(MANIFEST))?;
    std::os::unix::fs::symlink(&victim, logs.join(MANIFEST))?;
    let stderr = run_ok(&sandbox)?;
    assert!(stderr.contains("运行日志不可用"), "{stderr}");
    assert_eq!(fs::read(&victim)?, before, "符号链接目标不得被读写");
    Ok(())
}

#[test]
fn r01_registered_rotated_file_removed_by_user_is_forgotten() -> TestResult {
    let sandbox = Sandbox::new()?;
    init_with_one_run(&sandbox, "5")?;
    rotate_once(&sandbox)?;
    let logs = sandbox.log_dir();
    fs::remove_file(logs.join("dustoff.log.1"))?;
    run_ok(&sandbox)?;
    assert!(manifest_rotated(&logs)?.is_empty(), "已消失的登记被移除");
    assert!(logs.join(ACTIVE).is_file());
    Ok(())
}

#[test]
fn r01_moved_active_log_is_left_alone_and_a_new_one_is_registered() -> TestResult {
    let sandbox = Sandbox::new()?;
    init_with_one_run(&sandbox, "5")?;
    let logs = sandbox.log_dir();
    let old = identity(&logs.join(ACTIVE))?;
    fs::rename(logs.join(ACTIVE), logs.join("moved.txt"))?;
    let moved_before = fs::read(logs.join("moved.txt"))?;
    run_ok(&sandbox)?;
    assert_eq!(
        fs::read(logs.join("moved.txt"))?,
        moved_before,
        "用户移走的文件不得被改动"
    );
    assert_ne!(identity(&logs.join(ACTIVE))?, old, "应登记新的活动日志");
    Ok(())
}

#[test]
fn r01_lowering_max_log_files_trims_on_next_start() -> TestResult {
    let sandbox = Sandbox::new()?;
    init_with_one_run(&sandbox, "5")?;
    for _ in 0..3 {
        rotate_once(&sandbox)?;
    }
    let logs = sandbox.log_dir();
    assert_eq!(rotated_seqs(&logs)?, vec![1, 2, 3]);
    config_with(&sandbox, "1")?;
    run_ok(&sandbox)?;
    assert_eq!(rotated_seqs(&logs)?, vec![3], "调低保留数量后保留最新一个");
    assert_eq!(manifest_rotated(&logs)?, vec![3]);
    Ok(())
}

#[test]
fn r01_large_reduction_of_max_log_files_removes_only_the_owned_oldest() -> TestResult {
    let sandbox = Sandbox::new()?;
    init_with_one_run(&sandbox, "50")?;
    for _ in 0..30 {
        rotate_once(&sandbox)?;
    }
    let logs = sandbox.log_dir();
    fs::write(logs.join("notes.txt"), b"unrelated")?;
    assert_eq!(rotated_seqs(&logs)?.len(), 30);
    config_with(&sandbox, "1")?;
    run_ok(&sandbox)?;
    assert_eq!(
        rotated_seqs(&logs)?,
        vec![30],
        "只保留最新一个已登记轮转文件"
    );
    assert_eq!(manifest_rotated(&logs)?, vec![30], "清单与目录一致");
    assert_eq!(
        fs::read(logs.join("notes.txt"))?,
        b"unrelated",
        "无关文件不变"
    );
    Ok(())
}

#[test]
fn r01_mismatched_record_in_the_middle_is_settled_without_deletion() -> TestResult {
    let sandbox = Sandbox::new()?;
    init_with_one_run(&sandbox, "10")?;
    for _ in 0..6 {
        rotate_once(&sandbox)?;
    }
    let logs = sandbox.log_dir();
    fs::remove_file(logs.join("dustoff.log.3"))?;
    fs::write(logs.join("dustoff.log.3"), b"replacement")?;
    config_with(&sandbox, "2")?;
    run_ok(&sandbox)?;
    assert_eq!(
        fs::read(logs.join("dustoff.log.3"))?,
        b"replacement",
        "被替换的对象不得删除"
    );
    assert_eq!(
        rotated_seqs(&logs)?,
        vec![3, 5, 6],
        "前缀中的其他已登记文件被清退"
    );
    assert_eq!(
        manifest_rotated(&logs)?,
        vec![5, 6],
        "清单只保留仍归属的记录"
    );
    Ok(())
}

#[test]
fn r01_large_manifest_is_parsed_and_stale_records_are_dropped() -> TestResult {
    let sandbox = Sandbox::new()?;
    init_with_one_run(&sandbox, "5")?;
    let logs = sandbox.log_dir();
    let mut value = manifest_value(&logs)?;
    let records: Vec<Value> = (1..=20_000u64)
        .map(|seq| json!({"seq": seq, "dev": 1, "ino": seq + 1000, "len": 10, "mtime_s": 1, "mtime_ns": 0, "token": "0".repeat(32)}))
        .collect();
    value["next_seq"] = json!(20_001);
    value["rotated"] = json!(records);
    fs::write(logs.join(MANIFEST), serde_json::to_vec(&value)?)?;
    let stderr = run_ok(&sandbox)?;
    assert!(!stderr.contains("运行日志不可用"), "{stderr}");
    assert!(
        manifest_rotated(&logs)?.is_empty(),
        "登记的文件均不存在，记录全部移除"
    );
    assert!(logs.join(ACTIVE).is_file());
    Ok(())
}

#[test]
fn r01_oversized_non_json_manifest_is_refused_and_left_unchanged() -> TestResult {
    let sandbox = Sandbox::new()?;
    init_with_one_run(&sandbox, "5")?;
    let logs = sandbox.log_dir();
    let manifest = logs.join(MANIFEST);
    fs::remove_file(&manifest)?;
    let size = 32u64 * 1024 * 1024;
    fs::File::create(&manifest)?.set_len(size)?;
    let stderr = run_ok(&sandbox)?;
    assert!(stderr.contains("运行日志不可用"), "{stderr}");
    assert_eq!(fs::metadata(&manifest)?.len(), size, "超大清单原样保留");
    Ok(())
}

#[test]
fn r01_max_log_files_outside_the_representable_range_is_a_config_error() -> TestResult {
    let sandbox = Sandbox::new()?;
    let beyond = (usize::MAX as u128 + 1).to_string();
    for value in ["0".to_string(), "-1".to_string(), beyond] {
        config_with(&sandbox, &value)?;
        let output = sandbox.dry_run()?;
        let (stdout, stderr) = text(&output);
        assert_eq!(
            code(&output),
            1,
            "{value}: stdout: {stdout}\nstderr: {stderr}"
        );
        assert!(
            !sandbox.log_dir().exists(),
            "配置错误时不得创建日志目录（{value}）"
        );
    }
    // 上界恰为 usize::MAX 时可接受，且不得因取值大而分配或枚举。
    config_with(&sandbox, &usize::MAX.to_string())?;
    run_ok(&sandbox)?;
    Ok(())
}

#[test]
fn r01_deep_nesting_in_a_typed_field_fails_at_the_first_mismatch() -> TestResult {
    let sandbox = Sandbox::new()?;
    init_with_one_run(&sandbox, "5")?;
    let logs = sandbox.log_dir();
    // 类型不符的深层嵌套：在 `pending` 处即失败，不得递归进入其内部。
    let nested = format!(
        "{{\"format\":\"dustoff-log-manifest\",\"version\":2,\"next_seq\":2,\"active\":null,\"pending\":{}{}, \"rotated\":[]}}",
        "[".repeat(100_000),
        "]".repeat(100_000)
    );
    fs::write(logs.join(MANIFEST), nested.as_bytes())?;
    let before = fs::read(logs.join(MANIFEST))?;
    let stderr = run_ok(&sandbox)?;
    assert!(stderr.contains("运行日志不可用"), "{stderr}");
    assert_eq!(fs::read(logs.join(MANIFEST))?, before, "无效清单原样保留");
    Ok(())
}

// ---------------------------------------------------------------------------
// L-01：归属令牌与归属头（清单版本 2）
// ---------------------------------------------------------------------------

const TOKEN: &str = "0123456789abcdef0123456789abcdef";
const OTHER: &str = "fedcba9876543210fedcba9876543210";
const LOCK: &str = "dustoff-log.lock";

fn header_for(token: &str) -> String {
    format!("#dustoff-log-owner v1 {token}\n")
}

/// 活动日志文件前 55 字节（固定长度归属头）。
fn first_line(path: &Path) -> Result<String, Box<dyn std::error::Error>> {
    let bytes = fs::read(path)?;
    let end = bytes.iter().position(|b| *b == b'\n').ok_or("没有换行")?;
    Ok(String::from_utf8(bytes[..=end].to_vec())?)
}

fn manifest_token(logs: &Path, field: &str) -> Result<String, Box<dyn std::error::Error>> {
    Ok(manifest_value(logs)?[field]["token"]
        .as_str()
        .ok_or("令牌缺失")?
        .to_owned())
}

/// 写入合法的版本 2 清单：登记 `active` 的令牌与该路径当前对象的身份。
fn write_v2_manifest(logs: &Path, token: &str, with_identity: bool) -> TestResult {
    let mut active = json!({ "token": token });
    if with_identity {
        let (dev, ino) = identity(&logs.join(ACTIVE))?;
        active = json!({ "token": token, "dev": dev, "ino": ino });
    }
    let value = json!({
        "format": "dustoff-log-manifest", "version": 2, "next_seq": 1,
        "active": active, "pending": null, "rotated": []
    });
    fs::write(logs.join(MANIFEST), serde_json::to_vec_pretty(&value)?)?;
    Ok(())
}

/// 目录内全部普通文件的名称与字节（排除运行时创建的日志目录锁）。
fn snapshot(
    logs: &Path,
) -> Result<std::collections::BTreeMap<String, Vec<u8>>, Box<dyn std::error::Error>> {
    let mut out = std::collections::BTreeMap::new();
    for entry in fs::read_dir(logs)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name != LOCK && entry.file_type()?.is_file() {
            out.insert(name, fs::read(entry.path())?);
        }
    }
    Ok(out)
}

/// 预演降级：退出码 0、报告运行日志不可用，且日志目录内所有文件字节不变。
fn assert_degraded_untouched(sandbox: &Sandbox, label: &str) -> TestResult {
    let logs = sandbox.log_dir();
    let before = snapshot(&logs)?;
    let rotated_before = rotated_seqs(&logs)?;
    let stderr = run_ok(sandbox)?;
    assert!(stderr.contains("运行日志不可用"), "{label}: {stderr}");
    assert_eq!(
        snapshot(&logs)?,
        before,
        "{label}: 任何文件都不得被追加、移动或删除"
    );
    assert_eq!(
        rotated_seqs(&logs)?,
        rotated_before,
        "{label}: 不得新增或移除轮转文件"
    );
    Ok(())
}

#[test]
fn l01_normal_lifecycle_has_headers_matching_the_manifest() -> TestResult {
    let sandbox = Sandbox::new()?;
    init_with_one_run(&sandbox, "5")?;
    let logs = sandbox.log_dir();
    let first = manifest_token(&logs, "active")?;
    assert_eq!(first.len(), 32);
    assert_eq!(first_line(&logs.join(ACTIVE))?, header_for(&first));
    let after_first_run = fs::metadata(logs.join(ACTIVE))?.len();
    run_ok(&sandbox)?; // 重启：继续追加，不重写归属头
    assert_eq!(first_line(&logs.join(ACTIVE))?, header_for(&first));
    assert!(
        fs::metadata(logs.join(ACTIVE))?.len() > after_first_run,
        "重启后继续追加"
    );
    rotate_once(&sandbox)?;
    let sealed = manifest_value(&logs)?["rotated"][0]["token"]
        .as_str()
        .ok_or("轮转记录缺令牌")?
        .to_owned();
    assert_eq!(sealed, first, "封存记录沿用被封存对象的令牌");
    assert_eq!(first_line(&logs.join("dustoff.log.1"))?, header_for(&first));
    let second = manifest_token(&logs, "active")?;
    assert_ne!(second, first, "每个新建的活动日志拥有独立令牌");
    assert_eq!(first_line(&logs.join(ACTIVE))?, header_for(&second));
    Ok(())
}

#[test]
fn l01_two_fresh_directories_get_different_tokens() -> TestResult {
    let (first, second) = (Sandbox::new()?, Sandbox::new()?);
    init_with_one_run(&first, "5")?;
    init_with_one_run(&second, "5")?;
    assert_ne!(
        manifest_token(&first.log_dir(), "active")?,
        manifest_token(&second.log_dir(), "active")?
    );
    Ok(())
}

#[test]
fn l01_same_identity_but_foreign_or_damaged_header_is_never_adopted() -> TestResult {
    let small = b"user notes\n".to_vec();
    let large = vec![b'U'; 1_500_000];
    let good = header_for(OTHER);
    let cases: Vec<(&str, Vec<u8>)> = vec![
        ("无归属头的小文件", small.clone()),
        ("无归属头的大文件", large.clone()),
        ("令牌不符的小文件", [good.as_bytes(), b"body\n"].concat()),
        ("令牌不符的大文件", [good.as_bytes(), &large].concat()),
        ("归属头截断", good.as_bytes()[..30].to_vec()),
        (
            "归属头令牌含非法字符",
            header_for(&"z".repeat(32)).into_bytes(),
        ),
        ("归属头未知版本", good.replace("v1", "v2").into_bytes()),
        ("归属头缺少换行", good.replace('\n', " ").into_bytes()),
    ];
    for (label, bytes) in cases {
        let sandbox = Sandbox::new()?;
        config_with(&sandbox, "5")?;
        let logs = sandbox.log_dir();
        fs::create_dir_all(&logs)?;
        fs::write(logs.join(ACTIVE), &bytes)?;
        write_v2_manifest(&logs, TOKEN, true)?;
        assert_degraded_untouched(&sandbox, label)?;
        assert_eq!(fs::read(logs.join(ACTIVE))?, bytes, "{label}");
    }
    Ok(())
}

#[test]
fn l01_replacement_with_a_different_inode_is_never_adopted() -> TestResult {
    let sandbox = Sandbox::new()?;
    init_with_one_run(&sandbox, "5")?;
    let logs = sandbox.log_dir();
    fs::remove_file(logs.join(ACTIVE))?;
    fs::write(logs.join(ACTIVE), b"user replacement\n")?;
    assert_degraded_untouched(&sandbox, "同名替换")?;
    Ok(())
}

#[test]
fn l01_valid_header_with_a_different_identity_is_never_adopted() -> TestResult {
    for field in ["ino", "dev"] {
        let sandbox = Sandbox::new()?;
        init_with_one_run(&sandbox, "5")?;
        let logs = sandbox.log_dir();
        let mut value = manifest_value(&logs)?;
        let current = value["active"][field].as_u64().ok_or("缺少身份")?;
        value["active"][field] = json!(current + 1);
        fs::write(logs.join(MANIFEST), serde_json::to_vec(&value)?)?;
        assert_degraded_untouched(&sandbox, field)?;
    }
    Ok(())
}

#[test]
fn l01_valid_header_with_an_extra_hard_link_is_never_appended() -> TestResult {
    let sandbox = Sandbox::new()?;
    init_with_one_run(&sandbox, "5")?;
    let logs = sandbox.log_dir();
    fs::hard_link(logs.join(ACTIVE), logs.join("alias.txt"))?;
    assert_degraded_untouched(&sandbox, "硬链接")?;
    assert_eq!(
        fs::read(logs.join("alias.txt"))?,
        fs::read(logs.join(ACTIVE))?
    );
    Ok(())
}

#[test]
fn l01_pending_recovery_with_a_mismatching_token_touches_nothing() -> TestResult {
    let sandbox = Sandbox::new()?;
    init_with_one_run(&sandbox, "5")?;
    let logs = sandbox.log_dir();
    fs::hard_link(logs.join(ACTIVE), logs.join("dustoff.log.1"))?;
    write_pending(&logs, 1)?;
    let mut value = manifest_value(&logs)?;
    value["pending"]["token"] = json!(OTHER);
    fs::write(logs.join(MANIFEST), serde_json::to_vec(&value)?)?;
    assert_degraded_untouched(&sandbox, "意图令牌不符")?;
    assert!(
        manifest_value(&logs)?["pending"].is_object(),
        "意图保持原样，留待人工处理"
    );
    Ok(())
}

#[test]
fn l01_sealed_file_with_a_mismatching_token_is_never_retired() -> TestResult {
    let sandbox = Sandbox::new()?;
    init_with_one_run(&sandbox, "5")?;
    rotate_once(&sandbox)?;
    rotate_once(&sandbox)?;
    let logs = sandbox.log_dir();
    let mut value = manifest_value(&logs)?;
    value["rotated"][0]["token"] = json!(OTHER);
    fs::write(logs.join(MANIFEST), serde_json::to_vec(&value)?)?;
    let first_before = fs::read(logs.join("dustoff.log.1"))?;
    config_with(&sandbox, "1")?; // 保留数量降到 1，原本会清退最旧的已登记文件
    run_ok(&sandbox)?;
    assert_eq!(
        fs::read(logs.join("dustoff.log.1"))?,
        first_before,
        "令牌不符的封存文件不得删除"
    );
    assert_eq!(manifest_rotated(&logs)?, vec![2], "只移除登记，不删除文件");
    Ok(())
}

#[test]
fn l01_version_one_manifest_and_old_logs_are_kept_untouched() -> TestResult {
    let sandbox = Sandbox::new()?;
    config_with(&sandbox, "5")?;
    let logs = sandbox.log_dir();
    fs::create_dir_all(&logs)?;
    fs::write(logs.join(ACTIVE), b"old active\n")?;
    fs::write(logs.join("dustoff.log.1"), b"old rotated\n")?;
    let (dev, ino) = identity(&logs.join(ACTIVE))?;
    let (rdev, rino) = identity(&logs.join("dustoff.log.1"))?;
    let (len, mtime_s, mtime_ns) = stamp(&logs.join("dustoff.log.1"))?;
    let v1 = json!({
        "format": "dustoff-log-manifest", "version": 1, "next_seq": 2,
        "active": {"dev": dev, "ino": ino}, "pending": null,
        "rotated": [{"seq": 1, "dev": rdev, "ino": rino, "len": len,
                     "mtime_s": mtime_s, "mtime_ns": mtime_ns}]
    });
    fs::write(logs.join(MANIFEST), serde_json::to_vec_pretty(&v1)?)?;
    let before = snapshot(&logs)?;
    let stderr = run_ok(&sandbox)?;
    assert!(stderr.contains("版本 1"), "{stderr}");
    assert!(stderr.contains("不自动迁移"), "{stderr}");
    assert!(stderr.contains("人工处理"), "{stderr}");
    assert_eq!(snapshot(&logs)?, before, "版本 1 清单与旧日志原样保留");
    Ok(())
}

#[test]
fn l01_interrupted_creation_recovers_only_with_a_matching_header() -> TestResult {
    // (a) 只有创建意图，文件尚未创建：下次启动创建新的活动日志与新令牌。
    let sandbox = Sandbox::new()?;
    init_with_one_run(&sandbox, "5")?;
    let logs = sandbox.log_dir();
    let stale = manifest_token(&logs, "active")?;
    fs::remove_file(logs.join(ACTIVE))?;
    write_v2_manifest(&logs, &stale, false)?;
    run_ok(&sandbox)?;
    let fresh = manifest_token(&logs, "active")?;
    assert_ne!(fresh, stale, "未发布的意图令牌不再沿用");
    assert_eq!(first_line(&logs.join(ACTIVE))?, header_for(&fresh));

    // (b) 意图在，文件已创建且归属头相符：完成登记并继续追加。
    let sandbox = Sandbox::new()?;
    init_with_one_run(&sandbox, "5")?;
    let logs = sandbox.log_dir();
    let token = manifest_token(&logs, "active")?;
    let identity_before = identity(&logs.join(ACTIVE))?;
    write_v2_manifest(&logs, &token, false)?;
    run_ok(&sandbox)?;
    assert_eq!(
        identity(&logs.join(ACTIVE))?,
        identity_before,
        "沿用同一文件"
    );
    assert_eq!(
        manifest_value(&logs)?["active"]["ino"].as_u64(),
        Some(identity_before.1)
    );

    // (c) 意图在，文件为空（头未写完）：无法证明，降级且不动文件。
    let sandbox = Sandbox::new()?;
    init_with_one_run(&sandbox, "5")?;
    let logs = sandbox.log_dir();
    let token = manifest_token(&logs, "active")?;
    fs::write(logs.join(ACTIVE), b"")?;
    write_v2_manifest(&logs, &token, false)?;
    assert_degraded_untouched(&sandbox, "归属头未写完")?;

    // (d) 意图在，文件头令牌属于别人：降级且不动文件。
    let sandbox = Sandbox::new()?;
    init_with_one_run(&sandbox, "5")?;
    let logs = sandbox.log_dir();
    let token = manifest_token(&logs, "active")?;
    fs::write(logs.join(ACTIVE), header_for(OTHER))?;
    write_v2_manifest(&logs, &token, false)?;
    assert_degraded_untouched(&sandbox, "令牌属于他人")?;
    Ok(())
}

// ---------------------------------------------------------------------------
// L-12：pending 恢复在解除活动名称之前核验全部适用证据
// ---------------------------------------------------------------------------

/// 中断现场：pending 已持久化，`dustoff.log.1` 与活动名称指向同一对象（双链接）。
fn interrupted_with_two_names(sandbox: &Sandbox) -> Result<(u64, u64), Box<dyn std::error::Error>> {
    init_with_one_run(sandbox, "5")?;
    let logs = sandbox.log_dir();
    let id = identity(&logs.join(ACTIVE))?;
    fs::hard_link(logs.join(ACTIVE), logs.join("dustoff.log.1"))?;
    write_pending(&logs, 1)?;
    Ok(id)
}

/// 恢复被拒绝：活动名称仍是原对象，轮转名称仍在，pending 保持原样，没有新的活动日志，文件字节不变。
fn assert_recovery_refused(sandbox: &Sandbox, id: (u64, u64), label: &str) -> TestResult {
    let logs = sandbox.log_dir();
    assert_degraded_untouched(sandbox, label)?;
    assert_eq!(
        identity(&logs.join(ACTIVE))?,
        id,
        "{label}: 活动名称不得被移除或替换"
    );
    assert_eq!(identity(&logs.join("dustoff.log.1"))?, id, "{label}");
    assert!(
        manifest_value(&logs)?["pending"].is_object(),
        "{label}: 现场保留"
    );
    assert!(
        manifest_rotated(&logs)?.is_empty(),
        "{label}: 不得提交封存记录"
    );
    Ok(())
}

#[test]
fn l12_pending_recovery_refuses_a_changed_length() -> TestResult {
    let sandbox = Sandbox::new()?;
    let id = interrupted_with_two_names(&sandbox)?;
    let logs = sandbox.log_dir();
    OpenOptions::new()
        .append(true)
        .open(logs.join(ACTIVE))?
        .write_all(b"changed")?;
    assert_recovery_refused(&sandbox, id, "长度变化")
}

#[test]
fn l12_pending_recovery_refuses_a_changed_mtime_with_equal_content() -> TestResult {
    let sandbox = Sandbox::new()?;
    let id = interrupted_with_two_names(&sandbox)?;
    let logs = sandbox.log_dir();
    let file = OpenOptions::new().write(true).open(logs.join(ACTIVE))?;
    file.set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(3600))?;
    drop(file);
    assert_recovery_refused(&sandbox, id, "等长内容但修改时间变化")
}

#[test]
fn l12_pending_recovery_refuses_an_unexpected_link_count() -> TestResult {
    let sandbox = Sandbox::new()?;
    let id = interrupted_with_two_names(&sandbox)?;
    let logs = sandbox.log_dir();
    fs::hard_link(logs.join(ACTIVE), logs.join("extra.txt"))?;
    assert_recovery_refused(&sandbox, id, "链接数为 3")
}

#[test]
fn l12_refused_recovery_is_stable_across_restarts() -> TestResult {
    let sandbox = Sandbox::new()?;
    let id = interrupted_with_two_names(&sandbox)?;
    let logs = sandbox.log_dir();
    OpenOptions::new()
        .append(true)
        .open(logs.join(ACTIVE))?
        .write_all(b"changed")?;
    for round in 0..3 {
        assert_recovery_refused(&sandbox, id, &format!("第 {round} 次重启"))?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// L-08：历史文件（含末端链接）不得与已登记或未来的运行日志对象重合
// ---------------------------------------------------------------------------

fn config_with_history(sandbox: &Sandbox, max_files: &str, history: &Path) -> TestResult {
    let body = format!(
        "scan_roots = [\"{{root}}/projects\"]\ndefault_idle_time = \"72h\"\n\
         [logging]\nlog_dir = \"{{root}}/logs\"\nmax_log_size_mb = 1\nmax_log_files = {max_files}\n\
         history_file = \"{}\"\n",
        history.display()
    );
    sandbox.write_config(&body)?;
    Ok(())
}

/// 两次轮转后得到已登记的 `.1`、`.2`（保留数 2）。
fn two_registered_rotations(sandbox: &Sandbox) -> TestResult {
    init_with_one_run(sandbox, "2")?;
    rotate_once(sandbox)?;
    rotate_once(sandbox)?;
    assert_eq!(manifest_rotated(&sandbox.log_dir())?, vec![1, 2]);
    Ok(())
}

/// 冲突被拒绝：退出码 1，日志目录内所有文件字节不变，已登记文件仍在。
fn assert_history_conflict_refused(sandbox: &Sandbox, label: &str) -> TestResult {
    let logs = sandbox.log_dir();
    let before = snapshot(&logs)?;
    let rotated_before = rotated_seqs(&logs)?;
    let output = sandbox.dry_run()?;
    let (stdout, stderr) = text(&output);
    assert_eq!(code(&output), 1, "{label}: {stdout}{stderr}");
    assert!(stderr.contains("运行文件路径冲突"), "{label}: {stderr}");
    assert_eq!(snapshot(&logs)?, before, "{label}: 日志目录与清单不得变化");
    assert_eq!(
        rotated_seqs(&logs)?,
        rotated_before,
        "{label}: 已登记文件不得被清退"
    );
    Ok(())
}

#[test]
fn l08_history_leaf_link_to_a_registered_rotated_log_is_refused_and_nothing_changes() -> TestResult
{
    let sandbox = Sandbox::new()?;
    two_registered_rotations(&sandbox)?;
    let logs = sandbox.log_dir();
    let outside = sandbox.root().join("elsewhere");
    fs::create_dir_all(&outside)?;
    let history = outside.join("history.jsonl");
    std::os::unix::fs::symlink(logs.join("dustoff.log.1"), &history)?;
    // 调低保留数：若不拒绝，本次启动会清退最旧的 .1。
    config_with_history(&sandbox, "1", &history)?;
    for round in 0..2 {
        assert_history_conflict_refused(&sandbox, &format!("第 {round} 次"))?;
        assert_eq!(
            fs::read_link(&history)?,
            logs.join("dustoff.log.1"),
            "历史链接不得改变"
        );
        assert!(history.exists(), "历史链接不得悬空");
    }
    Ok(())
}

#[test]
fn l08_link_chains_and_multi_level_parent_aliases_are_refused() -> TestResult {
    let sandbox = Sandbox::new()?;
    two_registered_rotations(&sandbox)?;
    let logs = sandbox.log_dir();
    let root = sandbox.root();
    std::os::unix::fs::symlink(&logs, root.join("alias1"))?;
    std::os::unix::fs::symlink(root.join("alias1"), root.join("alias2"))?;
    std::os::unix::fs::symlink(logs.join("dustoff.log.1"), root.join("link1"))?;
    std::os::unix::fs::symlink(root.join("link1"), root.join("link2"))?;
    let cases = [
        (
            "多级父目录别名指向已登记文件",
            root.join("alias2/dustoff.log.1"),
        ),
        (
            "多级父目录别名指向未来编号",
            root.join("alias2/dustoff.log.9"),
        ),
        ("多级末端链接链", root.join("link2")),
        ("多级别名下的活动日志", root.join("alias2/dustoff.log")),
    ];
    for (label, history) in cases {
        config_with_history(&sandbox, "1", &history)?;
        assert_history_conflict_refused(&sandbox, label)?;
    }
    Ok(())
}

#[test]
fn l08_link_to_an_unregistered_run_named_file_is_refused_conservatively() -> TestResult {
    let sandbox = Sandbox::new()?;
    two_registered_rotations(&sandbox)?;
    let logs = sandbox.log_dir();
    fs::write(logs.join("dustoff.log.9"), b"user file\n")?;
    let history = sandbox.root().join("history.jsonl");
    std::os::unix::fs::symlink(logs.join("dustoff.log.9"), &history)?;
    config_with_history(&sandbox, "1", &history)?;
    assert_history_conflict_refused(&sandbox, "未登记同名文件")?;
    assert_eq!(fs::read(logs.join("dustoff.log.9"))?, b"user file\n");
    Ok(())
}

#[test]
fn l08_independent_history_link_is_accepted_and_untouched() -> TestResult {
    let sandbox = Sandbox::new()?;
    two_registered_rotations(&sandbox)?;
    let real = sandbox.root().join("real-history.jsonl");
    fs::write(&real, b"{\"h\":1}\n")?;
    let history = sandbox.root().join("history.jsonl");
    std::os::unix::fs::symlink(&real, &history)?;
    config_with_history(&sandbox, "1", &history)?;
    run_ok(&sandbox)?;
    assert_eq!(fs::read(&real)?, b"{\"h\":1}\n", "预演不写历史");
    assert_eq!(fs::read_link(&history)?, real);
    assert_eq!(
        manifest_rotated(&sandbox.log_dir())?,
        vec![2],
        "正常按保留数清退"
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// L-13：运行期间清单被替换，轮转不得覆盖（第四轮）。
// ---------------------------------------------------------------------------

/// 端到端复现：预演扫描大量项目，运行日志在报告输出之后写入并轮转。读取到第一个输出字节时
/// 发现阶段已结束、日志与清单已创建而进程阻塞在输出上；此时按 `tamper` 改动清单，再放行进程，
/// 返回 (退出码, 标准错误)。
fn run_with_manifest_tampered(
    sandbox: &Sandbox,
    tamper: impl FnOnce(&Path) -> TestResult,
) -> Result<(i32, String), Box<dyn std::error::Error>> {
    use std::io::Read;
    // 足够多的项目（长目录名）使日志超过 1 MB 上限，输出超过管道容量。
    for index in 0..5000 {
        let project = sandbox
            .projects()
            .join(format!("{index}{}", "p".repeat(100)));
        fs::create_dir_all(project.join("target/debug/deps"))?;
        fs::write(project.join("Cargo.toml"), b"")?;
        fs::write(project.join("target/debug/.cargo-lock"), b"")?;
    }
    config_with(sandbox, "5")?;
    let mut child = Command::new(env!("CARGO_BIN_EXE_dustoff"))
        .env("HOME", sandbox.home())
        .env("XDG_CONFIG_HOME", sandbox.home().join(".config"))
        .arg("-c")
        .arg(sandbox.config())
        .args(["run", "--dry-run"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut stdout = child.stdout.take().ok_or("没有标准输出")?;
    let mut first = [0u8; 1];
    stdout.read_exact(&mut first)?;
    let logs = sandbox.log_dir();
    assert!(
        fs::read(logs.join(ACTIVE))?.starts_with(b"#dustoff-log-owner "),
        "此时运行日志应已创建"
    );
    tamper(&logs)?;
    let mut rest = Vec::new();
    stdout.read_to_end(&mut rest)?;
    let mut stderr = String::new();
    child
        .stderr
        .take()
        .ok_or("没有标准错误")?
        .read_to_string(&mut stderr)?;
    let status = child.wait()?;
    Ok((status.code().unwrap_or(-1), stderr))
}

#[test]
fn l13_manifest_replaced_while_running_is_not_overwritten_by_rotation() -> TestResult {
    let sandbox = Sandbox::new()?;
    let saved = sandbox.root().join("manifest.saved");
    let saved_in = saved.clone();
    let (exit, stderr) = run_with_manifest_tampered(&sandbox, move |logs| {
        fs::rename(logs.join(MANIFEST), &saved_in)?;
        fs::write(logs.join(MANIFEST), b"different")?;
        Ok(())
    })?;
    let logs = sandbox.log_dir();
    // 预演结果不受日志故障影响（退出 0），但必须告警；他人的文件原样保留，没有发生轮转。
    assert_eq!(exit, 0, "{stderr}");
    assert!(
        stderr.contains("运行日志写入故障") && stderr.contains("清单"),
        "{stderr}"
    );
    assert_eq!(fs::read(logs.join(MANIFEST))?, b"different");
    assert!(saved.exists(), "原清单未被触碰");
    assert!(rotated_seqs(&logs)?.is_empty(), "不得产生轮转文件");
    assert!(!logs.join("dustoff-log-manifest.json.tmp").exists());
    Ok(())
}

#[test]
fn l13_manifest_moved_away_or_rewritten_while_running_is_never_recreated_or_replaced() -> TestResult
{
    for variant in ["moved", "truncated"] {
        let sandbox = Sandbox::new()?;
        let saved = sandbox.root().join("manifest.saved");
        let (exit, stderr) = run_with_manifest_tampered(&sandbox, |logs| {
            match variant {
                "moved" => fs::rename(logs.join(MANIFEST), &saved)?,
                _ => fs::write(logs.join(MANIFEST), b"{")?,
            }
            Ok(())
        })?;
        let logs = sandbox.log_dir();
        assert_eq!(exit, 0, "{variant}: {stderr}");
        assert!(stderr.contains("运行日志写入故障"), "{variant}: {stderr}");
        assert!(
            rotated_seqs(&logs)?.is_empty(),
            "{variant}: 不得产生轮转文件"
        );
        match variant {
            "moved" => assert!(!logs.join(MANIFEST).exists(), "不得在原位重建清单"),
            _ => assert_eq!(fs::read(logs.join(MANIFEST))?, b"{"),
        }
    }
    Ok(())
}

#[test]
fn l13_without_interference_the_same_scenario_rotates_and_updates_the_manifest() -> TestResult {
    // 正向对照：没有外部改动时，同一场景发生轮转，清单登记它。
    let sandbox = Sandbox::new()?;
    let (exit, stderr) = run_with_manifest_tampered(&sandbox, |_| Ok(()))?;
    let logs = sandbox.log_dir();
    assert_eq!(exit, 0, "{stderr}");
    assert!(!stderr.contains("运行日志写入故障"), "{stderr}");
    assert_eq!(rotated_seqs(&logs)?, manifest_rotated(&logs)?);
    assert!(!rotated_seqs(&logs)?.is_empty(), "输出量应触发至少一次轮转");
    Ok(())
}

/// 只向指定日志路径的第一次目标调用注入 EIO，并核对实际命中的系统调用。
fn fail_log_call(sandbox: &Sandbox, name: &str, syscall: &str) -> TestResult {
    let trace = sandbox.root().join("fault.trace");
    let output = Command::new("strace")
        .args(["-yy", "-P"])
        .arg(sandbox.log_dir().join(name))
        .arg("-e")
        .arg(format!("trace={syscall}"))
        .arg("-e")
        .arg(format!("inject={syscall}:error=EIO:when=1"))
        .arg("-o")
        .arg(&trace)
        .arg(env!("CARGO_BIN_EXE_dustoff"))
        .env("HOME", sandbox.home())
        .env("XDG_CONFIG_HOME", sandbox.home().join(".config"))
        .arg("-c")
        .arg(sandbox.config())
        .args(["run", "--dry-run"])
        .current_dir(sandbox.root())
        .output()?;
    let (out, err) = text(&output);
    let calls = fs::read_to_string(trace)?;
    assert_eq!(code(&output), 0, "{out}{err}{calls}");
    assert!(
        calls.lines().any(|line| line.starts_with(syscall)
            && line.contains(name)
            && line.contains("EIO")
            && line.contains("INJECTED")),
        "{calls}"
    );
    assert!(
        err.contains("运行日志") && err.contains("os error 5"),
        "{err}"
    );
    assert!(out.contains("候选 0 个"), "{out}");
    Ok(())
}

#[test]
fn log_sync_failure_leaves_only_the_claim_for_recovery() -> TestResult {
    let sandbox = Sandbox::new()?;
    config_with(&sandbox, "2")?;
    let logs = sandbox.log_dir();
    fail_log_call(&sandbox, ACTIVE, "fsync")?;
    let claim = manifest_value(&logs)?;
    assert!(claim["active"]["ino"].is_null());
    let header = fs::read(logs.join(ACTIVE))?;
    assert_eq!(header.len(), 55);
    assert!(!run_ok(&sandbox)?.contains("运行日志不可用"));
    let recovered = manifest_value(&logs)?;
    assert_eq!(claim["active"]["token"], recovered["active"]["token"]);
    assert_eq!(recovered["active"]["ino"], identity(&logs.join(ACTIVE))?.1);
    let bytes = fs::read(logs.join(ACTIVE))?;
    assert!(bytes.starts_with(&header) && bytes.len() > header.len());
    Ok(())
}

#[test]
fn log_append_failure_does_not_change_the_registered_log() -> TestResult {
    let sandbox = Sandbox::new()?;
    init_with_one_run(&sandbox, "2")?;
    let before = snapshot(&sandbox.log_dir())?;
    fail_log_call(&sandbox, ACTIVE, "write")?;
    assert_eq!(snapshot(&sandbox.log_dir())?, before);
    Ok(())
}

#[test]
fn failed_retirement_retains_file_and_record_until_next_start() -> TestResult {
    let sandbox = Sandbox::new()?;
    init_with_one_run(&sandbox, "2")?;
    rotate_once(&sandbox)?;
    rotate_once(&sandbox)?;
    let logs = sandbox.log_dir();
    assert_eq!(manifest_rotated(&logs)?, vec![1, 2]);
    let before = snapshot(&logs)?;
    config_with(&sandbox, "1")?;
    fail_log_call(&sandbox, "dustoff.log.1", "unlink")?;
    assert_eq!(snapshot(&logs)?, before);
    run_ok(&sandbox)?;
    assert_eq!(manifest_rotated(&logs)?, vec![2]);
    assert_eq!(rotated_seqs(&logs)?, vec![2]);
    Ok(())
}

#[test]
fn a_manifest_copied_with_its_active_log_to_another_device_is_refused() -> TestResult {
    let sandbox = Sandbox::new()?;
    init_with_one_run(&sandbox, "2")?;
    let logs = sandbox.log_dir();
    let other = sandbox.root().join("other");
    fs::create_dir(&other)?;
    sandbox.write_config(
        "scan_roots = [\"{root}/projects\"]\n[logging]\nlog_dir = \"{root}/other\"\n",
    )?;
    // 挂载仅对该测试子进程可见。复用真实令牌和内容，在不同设备上重新建立文件。
    let output = Command::new("unshare")
        .args([
            "-Urm",
            "sh",
            "-ec",
            r#"
        mount -t tmpfs tmpfs "$1"
        test "$(stat -c %d "$1")" != "$(stat -c %d "$2")"
        cp -p "$2/dustoff.log" "$2/dustoff-log-manifest.json" "$1/"
        "$3" -c "$4" run --dry-run
        cmp "$1/dustoff.log" "$2/dustoff.log"
        cmp "$1/dustoff-log-manifest.json" "$2/dustoff-log-manifest.json"
        "#,
            "sh",
        ])
        .arg(&other)
        .arg(&logs)
        .arg(env!("CARGO_BIN_EXE_dustoff"))
        .arg(sandbox.config())
        .env("HOME", sandbox.home())
        .env("XDG_CONFIG_HOME", sandbox.home().join(".config"))
        .current_dir(sandbox.root())
        .output()?;
    let (out, err) = text(&output);
    assert_eq!(code(&output), 0, "{out}{err}");
    assert!(
        err.contains("运行日志不可用") && err.contains("活动日志已不再是清单登记的对象"),
        "{err}"
    );
    assert!(out.contains("候选 0 个"), "{out}");
    Ok(())
}
