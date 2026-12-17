#![cfg(target_os = "linux")]
//! 访问边界的系统调用轨迹测试（第三轮复审 L-11，及 L-03 的访问顺序要求）。
//!
//! 以 `strace -f -e trace=%file` 记录 `dustoff run --dry-run` 对文件系统路径的真实访问顺序，
//! 断言外层保护（豁免标记、全局排除、链接）未通过时没有探测其下的子路径。这与“最终没有产生候选”不同：
//! 候选结果相同的两种实现，访问边界可以完全不同。
//!
//! 前置条件：`strace` 可用且允许跟踪自己的子进程。缺失时用例失败（不静默跳过），避免空通过。
//! 每个用例都包含一个正向对照，证明轨迹解析器确实能看到被访问的路径。

#[allow(dead_code, reason = "共享沙箱辅助函数，本测试二进制只使用其中一部分")]
mod common;
use common::*;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// 运行预演并返回 (输出, 按时间顺序访问的路径)。路径取自每行系统调用的第一个带引号参数。
fn trace(sandbox: &Sandbox) -> Result<(Output, Vec<PathBuf>), Box<dyn std::error::Error>> {
    let log = sandbox.root().join("access.strace");
    let output = Command::new("strace")
        .arg("-f")
        .args(["-e", "trace=%file", "-o"])
        .arg(&log)
        .arg(env!("CARGO_BIN_EXE_dustoff"))
        .env("HOME", sandbox.home())
        .env("XDG_CONFIG_HOME", sandbox.home().join(".config"))
        .arg("-c")
        .arg(sandbox.config())
        .args(["run", "--dry-run"])
        .current_dir(sandbox.root())
        .output()
        .map_err(|err| format!("无法运行 strace（须安装并允许跟踪子进程）: {err}"))?;
    let text = fs::read_to_string(&log).map_err(|err| format!("strace 没有产生轨迹: {err}"))?;
    let paths = text
        .lines()
        .filter_map(|line| line.split('"').nth(1))
        .map(PathBuf::from)
        .collect();
    Ok((output, paths))
}

/// 访问了 `dir` 之下（不含 `dir` 自身）的路径。
fn beneath<'a>(paths: &'a [PathBuf], dir: &Path) -> Vec<&'a PathBuf> {
    paths
        .iter()
        .filter(|path| path.starts_with(dir) && path.as_path() != dir)
        .collect()
}

fn index_of(paths: &[PathBuf], target: &Path) -> Option<usize> {
    paths.iter().position(|path| path == target)
}

/// real/proj/target/debug/{deps/blob,.cargo-lock} 与 Cargo.toml，全部回拨 10 天。
fn layout(sandbox: &Sandbox) -> TestResult {
    let proj = sandbox.root().join("real/proj");
    fs::create_dir_all(proj.join("target/debug/deps"))?;
    fs::write(proj.join("Cargo.toml"), "[package]\nname = \"demo\"\n")?;
    fs::write(proj.join("target/debug/.cargo-lock"), b"")?;
    fs::write(proj.join("target/debug/deps/blob"), b"123456")?;
    age_tree(&sandbox.root().join("real"), 10)?;
    Ok(())
}

fn config(sandbox: &Sandbox, roots: &[PathBuf], excludes: &[PathBuf], extra: &str) -> TestResult {
    let list = |items: &[PathBuf]| {
        items
            .iter()
            .map(|path| format!("\"{}\"", path.display()))
            .collect::<Vec<_>>()
            .join(", ")
    };
    sandbox.write_config(&format!(
        "scan_roots = [{}]\nexclude_paths = [{}]\n{extra}[logging]\nlog_dir = \"{{root}}/logs\"\n",
        list(roots),
        list(excludes)
    ))?;
    Ok(())
}

/// 外层标记之下不得出现任何访问；标记本身必须被查询过（对照）。
fn assert_marker_stops_the_probe(marker: &str, extra: &str, reversed: bool) -> TestResult {
    let sandbox = Sandbox::new()?;
    layout(&sandbox)?;
    let real = sandbox.root().join("real");
    fs::write(real.join(marker), b"")?;
    let deep = real.join("proj/target/debug/deps");
    let roots = if reversed {
        vec![deep, real.clone()]
    } else {
        vec![real.clone(), deep]
    };
    config(&sandbox, &roots, &[], extra)?;
    let (output, paths) = trace(&sandbox)?;
    let (stdout, stderr) = text(&output);
    assert!(
        index_of(&paths, &real.join(marker)).is_some(),
        "对照：标记必须被查询过 {marker}: {paths:?}"
    );
    let probed: Vec<_> = beneath(&paths, &real)
        .into_iter()
        // 默认标记始终有效，自定义标记之外对 `.noclean` 的查询也是合法的标记检查。
        .filter(|path| {
            path.as_path() != real.join(marker) && path.as_path() != real.join(".noclean")
        })
        .collect();
    assert!(
        probed.is_empty(),
        "外层标记生效后不得探测其下路径（reversed={reversed}, marker={marker}）: {probed:?}"
    );
    assert!(stdout.contains("候选 0 个"), "{stdout}{stderr}");
    assert_eq!(code(&output), 0, "{stdout}{stderr}");
    Ok(())
}

#[test]
fn outer_default_marker_stops_probing_of_a_separately_listed_deep_root_in_both_orders() -> TestResult
{
    for reversed in [false, true] {
        assert_marker_stops_the_probe(".noclean", "", reversed)?;
    }
    Ok(())
}

#[test]
fn outer_custom_marker_and_the_always_valid_default_marker_both_stop_probing() -> TestResult {
    for reversed in [false, true] {
        assert_marker_stops_the_probe(".keep", "ignore_marker = \".keep\"\n", reversed)?;
        // 配置了自定义标记后，默认标记仍然有效。
        assert_marker_stops_the_probe(".noclean", "ignore_marker = \".keep\"\n", reversed)?;
    }
    Ok(())
}

#[test]
fn excluded_ancestor_is_decided_without_touching_anything_beneath_it() -> TestResult {
    let sandbox = Sandbox::new()?;
    layout(&sandbox)?;
    let real = sandbox.root().join("real");
    let deep = real.join("proj/target/debug/deps");
    config(&sandbox, &[deep], std::slice::from_ref(&real), "")?;
    let (output, paths) = trace(&sandbox)?;
    let (stdout, stderr) = text(&output);
    let probed = beneath(&paths, &real);
    assert!(
        probed.is_empty(),
        "被排除祖先之下不得有任何访问: {probed:?}"
    );
    assert!(stdout.contains("位于全局排除路径下"), "{stdout}{stderr}");
    Ok(())
}

#[test]
fn link_ancestor_is_refused_without_following_it() -> TestResult {
    let sandbox = Sandbox::new()?;
    layout(&sandbox)?;
    let alias = sandbox.root().join("alias");
    std::os::unix::fs::symlink(sandbox.root().join("real"), &alias)?;
    config(&sandbox, &[alias.join("proj")], &[], "")?;
    let (output, paths) = trace(&sandbox)?;
    let (stdout, stderr) = text(&output);
    assert!(index_of(&paths, &alias).is_some(), "对照：链接本身被检查过");
    assert!(
        beneath(&paths, &alias).is_empty(),
        "不得经链接访问其下路径: {:?}",
        beneath(&paths, &alias)
    );
    assert!(
        beneath(&paths, &sandbox.root().join("real")).is_empty(),
        "不得访问链接目标之下: {:?}",
        beneath(&paths, &sandbox.root().join("real"))
    );
    assert!(stdout.contains("符号链接"), "{stdout}{stderr}");
    assert_eq!(code(&output), 2);
    Ok(())
}

#[test]
fn missing_root_stops_at_the_first_missing_component() -> TestResult {
    let sandbox = Sandbox::new()?;
    let missing = sandbox.root().join("missing");
    config(&sandbox, &[missing.join("proj/deep")], &[], "")?;
    let (output, paths) = trace(&sandbox)?;
    assert!(
        index_of(&paths, &missing).is_some(),
        "对照：缺失分量被查询过"
    );
    assert!(
        beneath(&paths, &missing).is_empty(),
        "缺失分量之下不得再访问: {:?}",
        beneath(&paths, &missing)
    );
    assert_eq!(code(&output), 2, "不存在的根是局部故障");
    Ok(())
}

#[test]
fn legitimate_independent_roots_are_walked_in_both_orders() -> TestResult {
    for reversed in [false, true] {
        let sandbox = Sandbox::new()?;
        layout(&sandbox)?;
        let other = sandbox.root().join("other/proj");
        fs::create_dir_all(other.join("target/debug/deps"))?;
        fs::write(other.join("Cargo.toml"), "[package]\nname = \"o\"\n")?;
        fs::write(other.join("target/debug/.cargo-lock"), b"")?;
        age_tree(&sandbox.root().join("other"), 10)?;
        let a = sandbox.root().join("real/proj");
        let roots = if reversed {
            vec![other.clone(), a.clone()]
        } else {
            vec![a.clone(), other.clone()]
        };
        config(&sandbox, &roots, &[], "")?;
        let (output, paths) = trace(&sandbox)?;
        let (stdout, stderr) = text(&output);
        assert!(
            !beneath(&paths, &a.join("target")).is_empty(),
            "对照：独立根被遍历"
        );
        assert!(
            !beneath(&paths, &other.join("target")).is_empty(),
            "对照：另一独立根被遍历"
        );
        assert!(
            stdout.contains("候选 2 个") && stdout.contains("可清理 2 个"),
            "{stdout}{stderr}"
        );
        assert_eq!(code(&output), 0, "reversed={reversed}");
    }
    Ok(())
}
