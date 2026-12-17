#![cfg(target_os = "linux")]
//! P6 daemon 调度、配置重载、轮次内字节比较与退出信号端到端测试。
//!
//! 全部在 TempDir 沙箱中运行，绝不触碰真实用户目录。通过文件/输出就绪轮询与
//! `kill` 系统信号协同进程，不依赖盲目固定休眠。

mod common;

use common::*;
use serde_json::Value;
use std::fs::{self, File};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

fn wait_until<F>(timeout: Duration, mut pred: F) -> Result<(), Box<dyn std::error::Error>>
where
    F: FnMut() -> bool,
{
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if pred() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    Err(format!("等待条件在 {:?} 内未满足", timeout).into())
}

fn send_signal(child: &Child, sig: &str) -> TestResult {
    let status = Command::new("kill")
        .arg(format!("-{sig}"))
        .arg(child.id().to_string())
        .status()?;
    assert!(status.success(), "kill -{sig} failed");
    Ok(())
}

fn wait_exit(
    mut child: Child,
    timeout: Duration,
) -> Result<std::process::Output, Box<dyn std::error::Error>> {
    let deadline = Instant::now() + timeout;
    loop {
        if child.try_wait()?.is_some() {
            return Ok(child.wait_with_output()?);
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            return Err(format!("子进程未在 {:?} 内退出", timeout).into());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

struct DaemonGuard(Option<Child>);

impl DaemonGuard {
    fn spawn(sandbox: &Sandbox, args: &[&str]) -> std::io::Result<Self> {
        let child = Command::new(env!("CARGO_BIN_EXE_dustoff"))
            .env("HOME", sandbox.home())
            .env("XDG_CONFIG_HOME", sandbox.home().join(".config"))
            .arg("-c")
            .arg(sandbox.config())
            .args(args)
            .current_dir(sandbox.root())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        Ok(Self(Some(child)))
    }

    fn take(&mut self) -> Result<Child, Box<dyn std::error::Error>> {
        self.0.take().ok_or_else(|| "daemon already taken".into())
    }
}

impl Drop for DaemonGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn count_lines(path: &Path) -> usize {
    fs::read_to_string(path)
        .map(|s| s.lines().count())
        .unwrap_or(0)
}

#[test]
fn daemon_runs_immediately_releases_locks_while_waiting_and_exits_on_sigterm_and_sigint()
-> TestResult {
    // 1) 真实 daemon 设为 24h 间隔：启动立即执行首轮，随后释放全部锁，收到 SIGTERM 立即退出 0。
    let sandbox = Sandbox::new()?;
    build_expired_projects(&sandbox)?;
    sandbox.write_config(&format!(
        "check_interval = \"24h\"\n{}",
        sandbox.default_config_body()
    ))?;

    let mut guard = DaemonGuard::spawn(&sandbox, &["daemon"])?;
    let history_path = sandbox.home().join(".local/share/dustoff/history.jsonl");
    wait_until(Duration::from_secs(5), || count_lines(&history_path) == 2)?;

    // 等待期内轮次锁已释放，独立 run --dry-run 可以立即完成而不报锁竞争。
    let dry = sandbox.dry_run()?;
    let (dry_out, dry_err) = text(&dry);
    assert_eq!(code(&dry), 0, "stdout={dry_out}\nstderr={dry_err}");
    assert!(!dry_err.contains("正忙"), "{dry_err}");
    assert!(candidate_row(&dry_out, "demo-rs/target").is_none());

    let child = guard.take()?;
    send_signal(&child, "TERM")?;
    let output = wait_exit(child, Duration::from_secs(5))?;
    assert_eq!(
        code(&output),
        0,
        "SIGTERM stdout={}\nstderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!sandbox.projects().join("demo-rs/target").exists());
    assert!(!sandbox.projects().join("demo-js/node_modules").exists());

    // 2) daemon --dry-run 同样立即首轮、不删不写历史，收到 SIGINT 退出 0。
    let sandbox2 = Sandbox::new()?;
    build_expired_projects(&sandbox2)?;
    sandbox2.write_config(
        "scan_roots = [\"{root}/projects\"]\n\
         check_interval = \"24h\"\n\
         default_idle_time = \"72h\"\n\
         [logging]\nlog_dir = \"{root}/logs\"\n",
    )?;
    let before = snapshot(&sandbox2.projects())?;

    let mut guard2 = DaemonGuard::spawn(&sandbox2, &["daemon", "--dry-run"])?;
    let log_path = sandbox2.log_dir().join("dustoff.log");
    wait_until(Duration::from_secs(5), || {
        fs::read_to_string(&log_path)
            .map(|s| s.contains("预演开始"))
            .unwrap_or(false)
    })?;
    let child2 = guard2.take()?;
    send_signal(&child2, "INT")?;
    let out2 = wait_exit(child2, Duration::from_secs(5))?;
    assert_eq!(code(&out2), 0);
    assert_eq!(snapshot(&sandbox2.projects())?, before);
    assert!(
        !sandbox2
            .home()
            .join(".local/share/dustoff/history.jsonl")
            .exists()
    );
    Ok(())
}

#[test]
fn daemon_invalid_reload_pauses_cleanup_then_recovers_on_valid_config() -> TestResult {
    let sandbox = Sandbox::new()?;
    let p1 = sandbox.projects().join("p1-rs");
    fs::create_dir_all(p1.join("target/debug/deps"))?;
    fs::write(p1.join("Cargo.toml"), "[package]\nname = \"p1\"\n")?;
    File::create(p1.join("target/debug/.cargo-lock"))?;
    fs::write(p1.join("target/debug/deps/a.rlib"), b"1")?;
    age_tree(&sandbox.projects(), 10)?;

    sandbox.write_config(
        "scan_roots = [\"{root}/projects\"]\n\
         check_interval = \"250ms\"\n\
         default_idle_time = \"72h\"\n\
         [logging]\nlog_dir = \"{root}/logs\"\n",
    )?;

    let mut guard = DaemonGuard::spawn(&sandbox, &["daemon"])?;
    let history_path = sandbox.home().join(".local/share/dustoff/history.jsonl");
    wait_until(Duration::from_secs(5), || count_lines(&history_path) >= 1)?;

    // 先写入非法配置，再放入两个合格候选 a-rs 与 b-rs：失败轮不得沿用旧配置清理。
    sandbox.write_config("invalid = [toml")?;
    for name in ["a-rs", "b-rs"] {
        let proj = sandbox.projects().join(name);
        fs::create_dir_all(proj.join("target/debug/deps"))?;
        fs::write(proj.join("Cargo.toml"), "[package]\n")?;
        File::create(proj.join("target/debug/.cargo-lock"))?;
        fs::write(proj.join("target/debug/deps/x.rlib"), b"payload")?;
    }
    age_tree(&sandbox.projects(), 10)?;

    // 经历多个唤醒周期确认仍未清理。
    std::thread::sleep(Duration::from_millis(800));
    assert!(sandbox.projects().join("a-rs/target").exists());
    assert!(sandbox.projects().join("b-rs/target").exists());

    // 恢复合法配置并排除 a-rs，验证保留 a-rs、清理 b-rs。
    sandbox.write_config(
        "scan_roots = [\"{root}/projects\"]\n\
         exclude_paths = [\"{root}/projects/a-rs\"]\n\
         check_interval = \"250ms\"\n\
         default_idle_time = \"72h\"\n\
         [logging]\nlog_dir = \"{root}/logs\"\n",
    )?;

    wait_until(Duration::from_secs(5), || {
        !sandbox.projects().join("b-rs/target").exists()
    })?;
    assert!(
        sandbox.projects().join("a-rs/target").exists(),
        "新配置的排除项须在恢复后生效"
    );

    let child = guard.take()?;
    send_signal(&child, "TERM")?;
    let out = wait_exit(child, Duration::from_secs(5))?;
    assert_eq!(code(&out), 0);
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("ERROR"),
        "配置重载失败须输出 ERROR: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(())
}

#[test]
fn daemon_dry_run_reload_never_switches_to_real_deletion() -> TestResult {
    let sandbox = Sandbox::new()?;
    build_expired_projects(&sandbox)?;
    sandbox.write_config(
        "scan_roots = [\"{root}/projects\"]\n\
         check_interval = \"200ms\"\n\
         default_idle_time = \"72h\"\n\
         [logging]\nlog_dir = \"{root}/logs\"\n",
    )?;
    let before = snapshot(&sandbox.projects())?;

    let mut guard = DaemonGuard::spawn(&sandbox, &["daemon", "--dry-run"])?;
    let log_path = sandbox.log_dir().join("dustoff.log");
    wait_until(Duration::from_secs(5), || {
        fs::read_to_string(&log_path)
            .map(|s| s.matches("预演开始").count() >= 2)
            .unwrap_or(false)
    })?;

    // 重载配置后依然保持预演，不清理也不写历史。
    sandbox.write_config(
        "scan_roots = [\"{root}/projects\"]\n\
         check_interval = \"150ms\"\n\
         default_idle_time = \"24h\"\n\
         [logging]\nlog_dir = \"{root}/logs\"\n",
    )?;
    wait_until(Duration::from_secs(5), || {
        fs::read_to_string(&log_path)
            .map(|s| s.matches("预演开始").count() >= 4)
            .unwrap_or(false)
    })?;

    let child = guard.take()?;
    send_signal(&child, "TERM")?;
    let out = wait_exit(child, Duration::from_secs(5))?;
    assert_eq!(code(&out), 0);
    assert_eq!(snapshot(&sandbox.projects())?, before);
    assert!(
        !sandbox
            .home()
            .join(".local/share/dustoff/history.jsonl")
            .exists()
    );
    Ok(())
}

#[test]
fn daemon_relative_config_atomic_replace_and_lock_contention_keep_scheduling() -> TestResult {
    let sandbox = Sandbox::new()?;
    build_expired_projects(&sandbox)?;
    sandbox.write_config(
        "scan_roots = [\"{root}/projects\"]\n\
         check_interval = \"250ms\"\n\
         default_idle_time = \"72h\"\n\
         [logging]\nlog_dir = \"{root}/logs\"\n",
    )?;

    let data_dir = sandbox.home().join(".local/share/dustoff");
    fs::create_dir_all(&data_dir)?;
    let held = HeldLock::acquire(&data_dir.join("dustoff.lock"))?;

    // 使用相对路径 -c conf/config.toml 启动 daemon。
    let child = Command::new(env!("CARGO_BIN_EXE_dustoff"))
        .env("HOME", sandbox.home())
        .env("XDG_CONFIG_HOME", sandbox.home().join(".config"))
        .args(["-c", "conf/config.toml", "daemon"])
        .current_dir(sandbox.root())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut guard = DaemonGuard(Some(child));

    // 首轮因单实例锁被占用而跳过，daemon 必须保持调度不退出。
    std::thread::sleep(Duration::from_millis(600));
    assert!(sandbox.projects().join("demo-rs/target").exists());

    // 释放锁，并以原子替换（同路径新 inode）覆盖相对位置的配置文件。
    drop(held);
    let tmp_cfg = sandbox.root().join("conf/config.toml.next");
    fs::write(
        &tmp_cfg,
        format!(
            "scan_roots = [\"{}/projects\"]\n\
             check_interval = \"24h\"\n\
             default_idle_time = \"72h\"\n\
             [logging]\nlog_dir = \"{}/logs\"\n",
            sandbox.root().display(),
            sandbox.root().display(),
        ),
    )?;
    fs::rename(&tmp_cfg, sandbox.config())?;

    let history_path = data_dir.join("history.jsonl");
    wait_until(Duration::from_secs(5), || count_lines(&history_path) == 2)?;
    assert!(!sandbox.projects().join("demo-rs/target").exists());
    assert!(!sandbox.projects().join("demo-js/node_modules").exists());

    let child = guard.take()?;
    send_signal(&child, "TERM")?;
    let out = wait_exit(child, Duration::from_secs(5))?;
    assert_eq!(code(&out), 0);
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("本轮跳过"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(())
}

#[test]
fn daemon_history_path_switch_between_rounds_uses_new_history_file() -> TestResult {
    let sandbox = Sandbox::new()?;
    let a = sandbox.projects().join("a-rs");
    fs::create_dir_all(a.join("target/debug/deps"))?;
    fs::write(a.join("Cargo.toml"), "[package]\n")?;
    File::create(a.join("target/debug/.cargo-lock"))?;
    fs::write(a.join("target/debug/deps/a.rlib"), b"1")?;
    age_tree(&sandbox.projects(), 10)?;

    let h1 = sandbox.root().join("hist/h1.jsonl");
    let h2 = sandbox.root().join("hist/h2.jsonl");
    fs::create_dir_all(sandbox.root().join("hist"))?;

    sandbox.write_config(
        "scan_roots = [\"{root}/projects\"]\n\
         check_interval = \"250ms\"\n\
         default_idle_time = \"72h\"\n\
         [logging]\n\
         log_dir = \"{root}/logs\"\n\
         history_file = \"{root}/hist/h1.jsonl\"\n",
    )?;

    let mut guard = DaemonGuard::spawn(&sandbox, &["daemon"])?;
    wait_until(Duration::from_secs(5), || count_lines(&h1) == 1)?;

    // 切换历史文件到 h2.jsonl 并新增过期项目 b-rs。
    sandbox.write_config(
        "scan_roots = [\"{root}/projects\"]\n\
         check_interval = \"250ms\"\n\
         default_idle_time = \"72h\"\n\
         [logging]\n\
         log_dir = \"{root}/logs\"\n\
         history_file = \"{root}/hist/h2.jsonl\"\n",
    )?;
    let b = sandbox.projects().join("b-rs");
    fs::create_dir_all(b.join("target/debug/deps"))?;
    fs::write(b.join("Cargo.toml"), "[package]\n")?;
    File::create(b.join("target/debug/.cargo-lock"))?;
    fs::write(b.join("target/debug/deps/b.rlib"), b"22")?;
    age_tree(&b, 10)?;

    wait_until(Duration::from_secs(5), || count_lines(&h2) == 1)?;
    let child = guard.take()?;
    send_signal(&child, "TERM")?;
    let out = wait_exit(child, Duration::from_secs(5))?;
    assert_eq!(code(&out), 0);

    // 仅从新配置查询 h2：只计 1 条且未改写 h1。
    assert_eq!(count_lines(&h1), 1);
    let hout = sandbox.dustoff(&["history", "--all", "--json"])?;
    assert_eq!(code(&hout), 0);
    let parsed: Value = serde_json::from_slice(&hout.stdout)?;
    assert_eq!(parsed["summary"]["total_records"], 1, "{parsed}");
    Ok(())
}

#[test]
fn daemon_does_not_intercept_sighup_and_only_registers_sigint_sigterm() -> TestResult {
    let sandbox = Sandbox::new()?;
    build_expired_projects(&sandbox)?;
    sandbox.write_config(
        "scan_roots = [\"{root}/projects\"]\n\
         check_interval = \"24h\"\n\
         default_idle_time = \"72h\"\n\
         [logging]\nlog_dir = \"{root}/logs\"\n",
    )?;

    let mut guard = DaemonGuard::spawn(&sandbox, &["daemon"])?;
    let history_path = sandbox.home().join(".local/share/dustoff/history.jsonl");
    wait_until(Duration::from_secs(5), || count_lines(&history_path) == 2)?;

    let child = guard.take()?;
    let status_path = format!("/proc/{}/status", child.id());
    let proc_status = fs::read_to_string(&status_path)?;
    let sig_cgt_hex = proc_status
        .lines()
        .find_map(|line| line.strip_prefix("SigCgt:"))
        .map(str::trim)
        .ok_or("missing SigCgt in /proc/<pid>/status")?;
    let sig_cgt = u64::from_str_radix(sig_cgt_hex, 16)?;
    assert_eq!(
        sig_cgt & (1 << 0),
        0,
        "SIGHUP (sig 1) 不得被捕获: {sig_cgt:#x}"
    );
    assert_ne!(
        sig_cgt & (1 << 1),
        0,
        "SIGINT (sig 2) 必须已注册: {sig_cgt:#x}"
    );
    assert_ne!(
        sig_cgt & (1 << 14),
        0,
        "SIGTERM (sig 15) 必须已注册: {sig_cgt:#x}"
    );

    send_signal(&child, "TERM")?;
    let out = wait_exit(child, Duration::from_secs(5))?;
    assert_eq!(code(&out), 0);
    Ok(())
}

#[test]
fn daemon_lock_contention_adopts_new_interval_and_identical_atomic_save_keeps_working() -> TestResult
{
    let sandbox = Sandbox::new()?;
    let p1 = sandbox.projects().join("p1-rs");
    fs::create_dir_all(p1.join("target/debug/deps"))?;
    fs::write(p1.join("Cargo.toml"), "[package]\n")?;
    File::create(p1.join("target/debug/.cargo-lock"))?;
    fs::write(p1.join("target/debug/deps/a.rlib"), b"1")?;
    age_tree(&sandbox.projects(), 10)?;

    let cfg_body = "scan_roots = [\"{root}/projects\"]\n\
         check_interval = \"200ms\"\n\
         default_idle_time = \"72h\"\n\
         [logging]\nlog_dir = \"{root}/logs\"\n";
    sandbox.write_config(cfg_body)?;

    let mut guard = DaemonGuard::spawn(&sandbox, &["daemon"])?;
    let history_path = sandbox.home().join(".local/share/dustoff/history.jsonl");
    wait_until(Duration::from_secs(5), || count_lines(&history_path) == 1)?;

    // 持锁期间改长 check_interval 到 24h：竞争轮不退且使用新 24h 间隔（不会紧接着再唤醒）。
    let data_dir = sandbox.home().join(".local/share/dustoff");
    let held = HeldLock::acquire(&data_dir.join("dustoff.lock"))?;
    sandbox.write_config(
        "scan_roots = [\"{root}/projects\"]\n\
         check_interval = \"24h\"\n\
         default_idle_time = \"72h\"\n\
         [logging]\nlog_dir = \"{root}/logs\"\n",
    )?;
    std::thread::sleep(Duration::from_millis(500));
    drop(held);

    // 新间隔为 24h，即使放入过期 p2 且释放锁，等待期间也不应提前唤醒清理。
    let p2 = sandbox.projects().join("p2-rs");
    fs::create_dir_all(p2.join("target/debug/deps"))?;
    fs::write(p2.join("Cargo.toml"), "[package]\n")?;
    File::create(p2.join("target/debug/.cargo-lock"))?;
    fs::write(p2.join("target/debug/deps/b.rlib"), b"2")?;
    age_tree(&p2, 10)?;
    std::thread::sleep(Duration::from_millis(450));
    assert!(
        p2.join("target").exists(),
        "重载成功后遇锁竞争亦须改用新 24h 间隔等待"
    );

    let child = guard.take()?;
    send_signal(&child, "TERM")?;
    let out = wait_exit(child, Duration::from_secs(5))?;
    assert_eq!(code(&out), 0);
    Ok(())
}
