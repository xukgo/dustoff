//! Linux 与 Windows 共用的离线 Cargo 构建夹具。
use super::TestResult;
use std::fs::{self, File};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

/// 真实 cargo 构建进程。构建脚本就绪后阻塞，直到测试写入释放信号；丢弃时若仍在运行则终止。
struct Building {
    child: Child,
}

impl Drop for Building {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(None)) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

const BUILD_RS: &str = r#"
use std::{env, fs, path::Path, thread, time::{Duration, Instant}};
fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=DUSTOFF_TEST_STARTED");
    let Some(started) = env::var_os("DUSTOFF_TEST_STARTED") else {
        return;
    };
    let release = env::var_os("DUSTOFF_TEST_RELEASE").unwrap_or_default();
    let _ = fs::write(&started, b"started");
    let deadline = Instant::now() + Duration::from_secs(60);
    while !Path::new(&release).exists() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(20));
    }
}
"#;

fn wait_for_marker(path: &Path, child: &mut Child) -> TestResult {
    let deadline = Instant::now() + Duration::from_secs(120);
    while !path.exists() {
        if let Some(status) = child.try_wait()? {
            return Err(format!("cargo build 提前退出: {status}").into());
        }
        if Instant::now() >= deadline {
            return Err("等待构建脚本就绪超时".into());
        }
        thread::sleep(Duration::from_millis(20));
    }
    Ok(())
}

pub fn while_building(root: &Path, live: &Path, check: impl FnOnce() -> TestResult) -> TestResult {
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    fs::create_dir_all(live.join("src"))?;
    fs::write(
        live.join("Cargo.toml"),
        "[package]\nname = \"live\"\nversion = \"0.1.0\"\nedition = \"2021\"\nbuild = \"build.rs\"\n\n[dependencies]\nlock-probe = { path = \"lock-probe\" }\n",
    )?;
    fs::write(
        live.join("src/lib.rs"),
        "pub fn use_probe() { lock_probe::probe(); }\n",
    )?;
    fs::create_dir_all(live.join("lock-probe/src"))?;
    fs::write(
        live.join("lock-probe/Cargo.toml"),
        "[package]\nname = \"lock-probe\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )?;
    fs::write(live.join("lock-probe/src/lib.rs"), "pub fn probe() {}\n")?;
    fs::write(live.join("build.rs"), BUILD_RS)?;
    let started = root.join("started");
    let release = root.join("release");
    let log = File::create(root.join("cargo.log"))?;

    // 先完成一次真实构建，确保 Cargo 自己创建 profile 下的 deps 目录。之后第二次构建
    // 因环境变量变化重跑 build script，并在 Cargo 持有 .cargo-lock 时暂停供断言使用。
    let setup = Command::new(&cargo)
        .args(["build", "--offline"])
        .current_dir(live)
        .env("CARGO_TARGET_DIR", live.join("target"))
        .output()?;
    if !setup.status.success() {
        return Err(format!(
            "cargo build 初始化夹具失败 {}: {}{}",
            setup.status,
            String::from_utf8_lossy(&setup.stdout),
            String::from_utf8_lossy(&setup.stderr)
        )
        .into());
    }
    // Cargo 在不产生依赖产物时可能不创建 deps；资格契约检查的是合法输出目录和 Cargo
    // 实际持有的锁，故在真实构建完成后补齐空 deps 目录。
    fs::create_dir_all(live.join("target/debug/deps"))?;

    let child = Command::new(&cargo)
        .args(["build", "--offline"])
        .current_dir(live)
        .env("CARGO_TARGET_DIR", live.join("target"))
        .env("DUSTOFF_TEST_STARTED", &started)
        .env("DUSTOFF_TEST_RELEASE", &release)
        .stdout(Stdio::from(log.try_clone()?))
        .stderr(Stdio::from(log))
        .spawn()?;
    let mut building = Building { child };
    if let Err(err) = wait_for_marker(&started, &mut building.child) {
        let log = fs::read_to_string(root.join("cargo.log"))?;
        return Err(format!("{err}: {log}").into());
    }
    let result = check();
    fs::write(&release, b"")?;
    let status = building.child.wait()?;
    if !status.success() {
        let log_text = fs::read_to_string(root.join("cargo.log")).unwrap_or_default();
        return Err(format!("cargo build 失败 {status}: {log_text}").into());
    }
    result
}
