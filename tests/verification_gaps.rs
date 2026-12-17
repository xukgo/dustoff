#![cfg(target_os = "linux")]
//! 第一轮修复收尾的验证缺口用例：Node 两种映射分支、真实硬链接计量（R09）与发现阶段跨挂载剪枝。
//!
//! 全部文件位于临时沙箱；挂载用例通过 `unshare -Urm` 在私有挂载命名空间中执行，不修改宿主挂载表。

#[allow(dead_code, reason = "共享沙箱辅助函数，本测试二进制只使用其中一部分")]
mod common;
use common::*;
use std::fs::{self, File};
use std::path::Path;
use std::process::{Command, Output};

/// 写入带 `.cargo-lock` 与 `deps` 的 Cargo 产物目录（满足许可证据）。
fn cargo_project(root: &Path, name: &str) -> std::io::Result<()> {
    let project = root.join(name);
    fs::create_dir_all(project.join("target/debug/deps"))?;
    fs::write(project.join("Cargo.toml"), "[package]\nname = \"demo\"\n")?;
    File::create(project.join("target/debug/.cargo-lock"))?;
    Ok(())
}

/// 写入 Node 项目的证据：`node_modules` 与 v3 锁文件。
fn node_project_with_evidence(root: &Path, name: &str) -> std::io::Result<()> {
    let project = root.join(name);
    fs::create_dir_all(project.join("node_modules/left-pad"))?;
    fs::write(project.join("package.json"), "{\"name\":\"demo\"}")?;
    fs::write(
        project.join("node_modules/left-pad/index.js"),
        b"module.exports = 1;",
    )?;
    fs::write(
        project.join("node_modules/.package-lock.json"),
        "{\"lockfileVersion\":3,\"packages\":{}}",
    )?;
    Ok(())
}

fn run(sandbox: &Sandbox) -> std::io::Result<Output> {
    sandbox.dry_run()
}

#[test]
fn react_native_extra_paths_are_never_licensed_while_node_modules_is() -> TestResult {
    let sandbox = Sandbox::new()?;
    sandbox.write_config(&sandbox.default_config_body())?;
    let rn = sandbox.projects().join("rn");
    node_project_with_evidence(&sandbox.projects(), "rn")?;
    fs::create_dir_all(rn.join("ios/Pods"))?;
    fs::create_dir_all(rn.join("android/build"))?;
    fs::create_dir_all(rn.join(".expo"))?;
    fs::write(rn.join("ios/Pods/p.txt"), b"pod")?;
    fs::write(rn.join("android/build/out.bin"), b"build")?;
    fs::write(rn.join(".expo/state.json"), b"{}")?;
    age_tree(&sandbox.projects(), 10)?;

    let output = run(&sandbox)?;
    let (stdout, stderr) = text(&output);
    assert_eq!(code(&output), 0, "stdout: {stdout}\nstderr: {stderr}");
    let nm = candidate_row(&stdout, "rn/node_modules").unwrap_or_default();
    assert!(
        nm.starts_with("可清理"),
        "有证据的 node_modules 应可清理: {stdout}"
    );
    for needle in ["rn/android/build", "rn/ios/Pods", "rn/.expo"] {
        let row = candidate_row(&stdout, needle);
        assert!(
            !row.is_some_and(|row| row.starts_with("可清理")),
            "React Native 额外路径不得因上游建议而可清理（{needle}）: {stdout}"
        );
    }
    assert_eq!(fs::read(rn.join("android/build/out.bin"))?, b"build");
    Ok(())
}

#[test]
fn angular_cache_is_suggested_by_upstream_but_never_licensed() -> TestResult {
    let sandbox = Sandbox::new()?;
    sandbox.write_config(&sandbox.default_config_body())?;
    node_project_with_evidence(&sandbox.projects(), "ng")?;
    fs::create_dir_all(sandbox.projects().join("ng/.angular/cache"))?;
    fs::write(sandbox.projects().join("ng/.angular/cache/x.json"), b"{}")?;
    age_tree(&sandbox.projects(), 10)?;

    let output = run(&sandbox)?;
    let (stdout, stderr) = text(&output);
    assert_eq!(code(&output), 0, "stdout: {stdout}\nstderr: {stderr}");
    let row = candidate_row(&stdout, "ng/.angular");
    assert!(
        !row.is_some_and(|row| row.starts_with("可清理")),
        "{stdout}"
    );
    assert!(
        sandbox
            .projects()
            .join("ng/.angular/cache/x.json")
            .is_file()
    );
    Ok(())
}

#[test]
fn shared_hard_link_across_two_candidates_is_counted_once() -> TestResult {
    let sandbox = Sandbox::new()?;
    sandbox.write_config(&sandbox.default_config_body())?;
    let projects = sandbox.projects();
    cargo_project(&projects, "p1")?;
    cargo_project(&projects, "p2")?;
    let mib = 1024 * 1024;
    fs::write(
        projects.join("p1/target/debug/deps/own1.rlib"),
        vec![0u8; 2 * mib],
    )?;
    fs::write(
        projects.join("p2/target/debug/deps/own2.rlib"),
        vec![0u8; 3 * mib],
    )?;
    fs::write(
        projects.join("p1/target/debug/deps/shared.rlib"),
        vec![0u8; mib],
    )?;
    fs::hard_link(
        projects.join("p1/target/debug/deps/shared.rlib"),
        projects.join("p2/target/debug/deps/shared.rlib"),
    )?;
    age_tree(&projects, 10)?;

    let output = run(&sandbox)?;
    let (stdout, stderr) = text(&output);
    assert_eq!(code(&output), 0, "stdout: {stdout}\nstderr: {stderr}");
    assert!(
        candidate_row(&stdout, "p1/target")
            .unwrap_or_default()
            .starts_with("可清理"),
        "{stdout}"
    );
    assert!(
        candidate_row(&stdout, "p2/target")
            .unwrap_or_default()
            .starts_with("可清理"),
        "{stdout}"
    );
    // 共享对象只计一次：总量为 2 + 3 + 1 MiB，而非 2 + 3 + 1 + 1 MiB。
    assert!(
        stdout.contains("预计可释放 6.00 MiB"),
        "共享硬链接不得重复计量: {stdout}"
    );
    Ok(())
}

/// 在私有挂载命名空间中把 `src` 绑定挂载到 `dst`，再运行 dustoff。
fn dry_run_with_bind_mount(sandbox: &Sandbox, src: &Path, dst: &Path) -> std::io::Result<Output> {
    Command::new("unshare")
        .args([
            "-Urm",
            "sh",
            "-c",
            "mount --bind \"$1\" \"$2\" && shift 2 && exec \"$@\"",
            "sh",
        ])
        .arg(src)
        .arg(dst)
        .arg(env!("CARGO_BIN_EXE_dustoff"))
        .arg("-c")
        .arg(sandbox.config())
        .args(["run", "--dry-run"])
        .env("HOME", sandbox.home())
        .env("XDG_CONFIG_HOME", sandbox.home().join(".config"))
        .current_dir(sandbox.root())
        .output()
}

#[test]
fn discovery_does_not_descend_into_a_mounted_tree_but_finds_a_plain_control() -> TestResult {
    let sandbox = Sandbox::new()?;
    sandbox.write_config(&sandbox.default_config_body())?;
    let other = sandbox.root().join("other");
    fs::create_dir_all(&other)?;
    cargo_project(&other, "proj")?;
    fs::write(other.join("proj/target/debug/deps/x.rlib"), b"rlib")?;
    // 对照：与挂载树结构相同的普通目录必须出现候选，证明用例不是空转。
    cargo_project(&sandbox.projects(), "plain")?;
    fs::write(
        sandbox.projects().join("plain/target/debug/deps/x.rlib"),
        b"rlib",
    )?;
    age_tree(&other, 10)?;
    age_tree(&sandbox.projects(), 10)?;
    let mount_point = sandbox.projects().join("mnt");
    fs::create_dir_all(&mount_point)?;

    let output = dry_run_with_bind_mount(&sandbox, &other, &mount_point)?;
    let (stdout, stderr) = text(&output);
    assert_eq!(code(&output), 0, "stdout: {stdout}\nstderr: {stderr}");
    assert!(
        candidate_row(&stdout, "plain/target")
            .unwrap_or_default()
            .starts_with("可清理"),
        "对照候选必须出现: {stdout}"
    );
    assert!(
        candidate_row(&stdout, "mnt/proj/target").is_none(),
        "挂载边界内的候选不得被发现: {stdout}"
    );
    assert!(other.join("proj/target/debug/deps/x.rlib").is_file());
    Ok(())
}
