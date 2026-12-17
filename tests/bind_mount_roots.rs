#![cfg(target_os = "linux")]
//! 绑定挂载下独立扫描根的保护（第三轮复审 L-09 的 A、B 两类）。
//!
//! 同一目录对象可以经多个入口到达（绑定挂载）。独立扫描根的保护按目录对象身份进行，而不只比较词法路径：
//! A 候选本身就是独立根的对象时不作为候选；B 父候选内部的目录是独立根的对象时保留该子树，不重复计量。
//! 全部用例在 `unshare -Urm` 的私有挂载命名空间内运行，不修改宿主挂载表；`unshare` 不可用时用例失败（不静默跳过）。
//!
//! C 类（来源位于受保护祖先之下，别名路径不共享前缀）由 `/proc/self/mountinfo` 推导别名后按普通入口核验，
//! 见 docs/design/discovery.md#绑定挂载别名保护。仅扫描别名、保护位于全部配置范围之外时保持原设计，不做断言以外的承诺。
//! “mountinfo 不可读、损坏、无法对应”的失败语义用进程内合成快照测试（src/discovery.rs 的单元测试）；
//! 在真实命名空间中覆盖 `/proc/self/mountinfo` 的端到端用例未执行，见 docs/verification.md 的未验证项。

#[allow(dead_code, reason = "共享沙箱辅助函数，本测试二进制只使用其中一部分")]
mod common;
use common::*;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// `dir/target/debug/{.cargo-lock,deps/blob}` 与 `Cargo.toml`，`blob` 为 6 字节。
fn cargo_project(dir: &Path) -> std::io::Result<()> {
    fs::create_dir_all(dir.join("target/debug/deps"))?;
    fs::write(dir.join("Cargo.toml"), "[package]\nname = \"demo\"\n")?;
    fs::write(dir.join("target/debug/.cargo-lock"), b"")?;
    fs::write(dir.join("target/debug/deps/blob"), b"123456")
}

fn write_config(sandbox: &Sandbox, roots: &[PathBuf], excludes: &[PathBuf]) -> TestResult {
    let list = |items: &[PathBuf]| {
        items
            .iter()
            .map(|path| format!("\"{}\"", path.display()))
            .collect::<Vec<_>>()
            .join(", ")
    };
    sandbox.write_config(&format!(
        "scan_roots = [{}]\nexclude_paths = [{}]\ndefault_idle_time = \"72h\"\n\
         [logging]\nlog_dir = \"{{root}}/logs\"\n",
        list(roots),
        list(excludes)
    ))?;
    Ok(())
}

/// 在私有挂载命名空间中先执行 `setup`（可用 `$1`…），再运行预演。
fn in_namespace(sandbox: &Sandbox, setup: &str, args: &[&Path]) -> std::io::Result<Output> {
    launch(sandbox, setup, args, "")
}

/// 同 [`in_namespace`]，并用 `strace -f -e trace=%file` 记录文件系统访问，返回输出与按时间顺序访问的路径。
fn traced(
    sandbox: &Sandbox,
    setup: &str,
    args: &[&Path],
) -> Result<(Output, Vec<PathBuf>), Box<dyn std::error::Error>> {
    let log = sandbox.root().join("access.strace");
    let output = launch(
        sandbox,
        setup,
        args,
        &format!("strace -f -e trace=%file -o '{}'", log.display()),
    )
    .map_err(|err| format!("无法运行 unshare 与 strace: {err}"))?;
    let text = fs::read_to_string(&log).map_err(|err| format!("strace 没有产生轨迹: {err}"))?;
    let paths = text
        .lines()
        .filter_map(|line| line.split('"').nth(1))
        .map(PathBuf::from)
        .collect();
    Ok((output, paths))
}

fn launch(sandbox: &Sandbox, setup: &str, args: &[&Path], runner: &str) -> std::io::Result<Output> {
    Command::new("unshare")
        .args(["-Urm", "sh", "-c"])
        .arg(format!(
            "set -e; {setup}; exec {runner} \"$DUSTOFF\" -c \"$CFG\" run --dry-run"
        ))
        .arg("sh")
        .args(args)
        .env("DUSTOFF", env!("CARGO_BIN_EXE_dustoff"))
        .env("CFG", sandbox.config())
        .env("HOME", sandbox.home())
        .env("XDG_CONFIG_HOME", sandbox.home().join(".config"))
        .current_dir(sandbox.root())
        .output()
}

fn layout() -> Result<Sandbox, Box<dyn std::error::Error>> {
    let sandbox = Sandbox::new()?;
    cargo_project(&sandbox.root().join("real/proj"))?;
    fs::create_dir_all(sandbox.root().join("alias"))?;
    age_tree(&sandbox.root().join("real"), 10)?;
    Ok(sandbox)
}

#[test]
fn candidate_that_is_an_independent_root_through_a_bind_mount_is_not_a_candidate() -> TestResult {
    for reversed in [false, true] {
        let sandbox = layout()?;
        let real = sandbox.root().join("real/proj");
        let alias = sandbox.root().join("alias");
        let roots = if reversed {
            vec![alias.join("target"), real.clone()]
        } else {
            vec![real.clone(), alias.join("target")]
        };
        write_config(&sandbox, &roots, &[])?;
        let output = in_namespace(&sandbox, "mount --bind \"$1\" \"$2\"", &[&real, &alias])?;
        let (stdout, stderr) = text(&output);
        assert!(
            stdout.contains("候选 0 个") && stdout.contains("预计可释放 0 B"),
            "候选就是独立根的对象，不得作为候选（reversed={reversed}）: {stdout}{stderr}"
        );
        assert_eq!(code(&output), 0, "{stdout}{stderr}");
    }
    Ok(())
}

#[test]
fn independent_root_inside_a_candidate_through_a_bind_mount_is_preserved_and_not_counted()
-> TestResult {
    for reversed in [false, true] {
        let sandbox = layout()?;
        let real = sandbox.root().join("real/proj");
        let alias = sandbox.root().join("alias");
        let deep = alias.join("target/debug/deps");
        let roots = if reversed {
            vec![deep, real.clone()]
        } else {
            vec![real.clone(), deep]
        };
        write_config(&sandbox, &roots, &[])?;
        let output = in_namespace(&sandbox, "mount --bind \"$1\" \"$2\"", &[&real, &alias])?;
        let (stdout, stderr) = text(&output);
        assert!(
            stdout.contains("选择性清理 1 个") && stdout.contains("预计可释放 0 B"),
            "内部独立根对象须保留且不计入释放量（reversed={reversed}）: {stdout}{stderr}"
        );
        assert!(!stdout.contains("6 B"), "{stdout}");
        assert_eq!(code(&output), 0, "{stdout}{stderr}");
    }
    Ok(())
}

#[test]
fn excluded_object_reached_through_a_bind_mount_stays_excluded() -> TestResult {
    let sandbox = layout()?;
    let real = sandbox.root().join("real/proj");
    let alias = sandbox.root().join("alias");
    write_config(
        &sandbox,
        std::slice::from_ref(&alias),
        std::slice::from_ref(&real),
    )?;
    let output = in_namespace(&sandbox, "mount --bind \"$1\" \"$2\"", &[&real, &alias])?;
    let (stdout, stderr) = text(&output);
    assert!(stdout.contains("候选 0 个"), "{stdout}{stderr}");
    Ok(())
}

#[test]
fn ordinary_single_root_control_is_still_a_candidate() -> TestResult {
    let sandbox = layout()?;
    let real = sandbox.root().join("real/proj");
    let alias = sandbox.root().join("alias");
    write_config(&sandbox, std::slice::from_ref(&real), &[])?;
    let output = in_namespace(&sandbox, "mount --bind \"$1\" \"$2\"", &[&real, &alias])?;
    let (stdout, stderr) = text(&output);
    assert!(
        stdout.contains("可清理 1 个") && stdout.contains("预计可释放 6 B"),
        "{stdout}{stderr}"
    );
    Ok(())
}

#[test]
fn bind_mounts_of_different_objects_do_not_suppress_each_other() -> TestResult {
    // 同设备绑定挂载对照：两个入口指向不同目录对象，互不包含，两个候选都应保留。
    for reversed in [false, true] {
        let sandbox = layout()?;
        cargo_project(&sandbox.root().join("other/proj2"))?;
        age_tree(&sandbox.root().join("other"), 10)?;
        let real = sandbox.root().join("real/proj");
        let other = sandbox.root().join("other/proj2");
        let alias = sandbox.root().join("alias");
        let roots = if reversed {
            vec![alias.clone(), real.clone()]
        } else {
            vec![real.clone(), alias.clone()]
        };
        write_config(&sandbox, &roots, &[])?;
        let output = in_namespace(
            &sandbox,
            "mount --bind \"$2\" \"$3\"",
            &[&real, &other, &alias],
        )?;
        let (stdout, stderr) = text(&output);
        assert!(
            stdout.contains("候选 2 个") && stdout.contains("可清理 2 个"),
            "不同对象不得互相抑制（reversed={reversed}）: {stdout}{stderr}"
        );
        assert_eq!(code(&output), 0);
    }
    Ok(())
}

#[test]
fn separate_device_mount_scanned_as_a_root_keeps_working_in_both_orders() -> TestResult {
    // 正常独立挂载（新的 tmpfs，设备与父目录不同）作为扫描根，保留已有扫描能力。
    for reversed in [false, true] {
        let sandbox = layout()?;
        let mnt = sandbox.root().join("mnt");
        fs::create_dir_all(&mnt)?;
        let real = sandbox.root().join("real/proj");
        let roots = if reversed {
            vec![mnt.clone(), real.clone()]
        } else {
            vec![real.clone(), mnt.clone()]
        };
        write_config(&sandbox, &roots, &[])?;
        let setup = "mount -t tmpfs tmpfs \"$1\"; mkdir -p \"$1/proj/target/debug/deps\"; \
                     touch \"$1/proj/Cargo.toml\" \"$1/proj/target/debug/.cargo-lock\"; \
                     printf 123456 > \"$1/proj/target/debug/deps/blob\"; \
                     find \"$1\" -exec touch -d '10 days ago' {} +";
        let output = in_namespace(&sandbox, setup, &[&mnt])?;
        let (stdout, stderr) = text(&output);
        assert!(
            stdout.contains("候选 2 个") && stdout.contains("可清理 2 个"),
            "独立挂载与普通根都应保留（reversed={reversed}）: {stdout}{stderr}"
        );
        assert_eq!(code(&output), 0, "{stdout}{stderr}");
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// C 类：经绑定挂载别名保护（mountinfo 推导，按普通入口核验）。
// ---------------------------------------------------------------------------

const BIND: &str = "mount --bind \"$1\" \"$2\"";

fn assert_nothing_to_clean(stdout: &str, stderr: &str, what: &str) {
    assert!(
        stdout.contains("候选 0 个") && stdout.contains("预计可释放 0 B"),
        "{what}: {stdout}{stderr}"
    );
}

#[test]
fn marker_above_the_bind_source_protects_the_alias_root_in_both_orders() -> TestResult {
    // 第三轮脚本 marked：real/.noclean 位于配置根 real 内，alias 是 real/proj 的绑定入口。
    for reversed in [false, true] {
        let sandbox = layout()?;
        let (real, proj, alias) = (
            sandbox.root().join("real"),
            sandbox.root().join("real/proj"),
            sandbox.root().join("alias"),
        );
        fs::write(real.join(".noclean"), b"")?;
        let roots = if reversed {
            vec![alias.clone(), real.clone()]
        } else {
            vec![real.clone(), alias.clone()]
        };
        write_config(&sandbox, &roots, &[])?;
        let output = in_namespace(&sandbox, BIND, &[&proj, &alias])?;
        let (stdout, stderr) = text(&output);
        assert_nothing_to_clean(&stdout, &stderr, &format!("reversed={reversed}"));
        assert_eq!(code(&output), 0, "{stdout}{stderr}");
    }
    Ok(())
}

#[test]
fn exclusion_of_the_bind_source_parent_protects_the_alias_root() -> TestResult {
    // 第三轮脚本 excluded_parent：排除 real，仅扫描 real/proj 的别名。
    let sandbox = layout()?;
    let (real, proj, alias) = (
        sandbox.root().join("real"),
        sandbox.root().join("real/proj"),
        sandbox.root().join("alias"),
    );
    write_config(&sandbox, std::slice::from_ref(&alias), &[real])?;
    let output = in_namespace(&sandbox, BIND, &[&proj, &alias])?;
    let (stdout, stderr) = text(&output);
    assert_nothing_to_clean(&stdout, &stderr, "排除了来源的祖先");
    assert_eq!(code(&output), 0, "{stdout}{stderr}");
    Ok(())
}

#[test]
fn alias_only_scan_with_the_marker_outside_every_configured_root_keeps_the_existing_design()
-> TestResult {
    // 保护在全部配置范围之外：标记只从最外层配置根（这里是别名自身）起查找，不向外扩大。
    let sandbox = layout()?;
    let (proj, alias) = (
        sandbox.root().join("real/proj"),
        sandbox.root().join("alias"),
    );
    fs::write(sandbox.root().join("real/.noclean"), b"")?;
    write_config(&sandbox, std::slice::from_ref(&alias), &[])?;
    let output = in_namespace(&sandbox, BIND, &[&proj, &alias])?;
    let (stdout, stderr) = text(&output);
    assert!(
        stdout.contains("可清理 1 个") && stdout.contains("预计可释放 6 B"),
        "{stdout}{stderr}"
    );
    assert_eq!(code(&output), 0, "{stdout}{stderr}");
    Ok(())
}

#[test]
fn scan_root_in_a_multi_level_subdirectory_of_a_bind_mount_is_protected_from_the_source_side()
-> TestResult {
    for protection in ["marker", "exclusion"] {
        let sandbox = layout()?;
        cargo_project(&sandbox.root().join("real/lvl1/lvl2/proj"))?;
        age_tree(&sandbox.root().join("real"), 10)?;
        let (real, alias) = (sandbox.root().join("real"), sandbox.root().join("alias"));
        // 扫描根位于绑定挂载内部的多级子目录，挂载根（real）不等于扫描根。
        let deep = alias.join("lvl1/lvl2/proj");
        let (roots, excludes) = if protection == "marker" {
            fs::write(real.join(".noclean"), b"")?;
            (vec![real.clone(), deep], vec![])
        } else {
            (vec![deep], vec![real.clone()])
        };
        write_config(&sandbox, &roots, &excludes)?;
        let output = in_namespace(&sandbox, BIND, &[&real, &alias])?;
        let (stdout, stderr) = text(&output);
        assert_nothing_to_clean(&stdout, &stderr, protection);
        assert_eq!(code(&output), 0, "{protection}: {stdout}{stderr}");
    }
    Ok(())
}

#[test]
fn exclusion_is_found_through_any_of_several_bind_entries() -> TestResult {
    // 同一目录有三个入口：来源 real/proj、alias、alias2。扫描任一入口，排除另一入口都必须生效。
    for (scanned, excluded) in [
        ("alias", "alias2"),
        ("alias2", "real/proj"),
        ("alias", "real"),
    ] {
        let sandbox = layout()?;
        fs::create_dir_all(sandbox.root().join("alias2"))?;
        let proj = sandbox.root().join("real/proj");
        let (a1, a2) = (sandbox.root().join("alias"), sandbox.root().join("alias2"));
        write_config(
            &sandbox,
            &[sandbox.root().join(scanned)],
            &[sandbox.root().join(excluded)],
        )?;
        let output = in_namespace(
            &sandbox,
            "mount --bind \"$1\" \"$2\"; mount --bind \"$1\" \"$3\"",
            &[&proj, &a1, &a2],
        )?;
        let (stdout, stderr) = text(&output);
        assert_nothing_to_clean(
            &stdout,
            &stderr,
            &format!("扫描 {scanned}，排除 {excluded}"),
        );
        assert_eq!(code(&output), 0, "{stdout}{stderr}");
    }
    Ok(())
}

#[test]
fn spaces_escapes_and_non_utf8_bytes_in_mount_paths_are_resolved() -> TestResult {
    // 来源目录名含非 UTF-8 字节，别名目录名含空格：mountinfo 以 \377、\040 转义。base/.noclean 保护来源一侧。
    let sandbox = Sandbox::new()?;
    let base = sandbox.root().join("base");
    let alias = sandbox.root().join("al ias");
    fs::create_dir_all(&base)?;
    fs::create_dir_all(&alias)?;
    fs::write(base.join(".noclean"), b"")?;
    write_config(&sandbox, &[base.clone(), alias.clone()], &[])?;
    let setup = "src=\"$1/raw$(printf '\\377')x/proj\"; mkdir -p \"$src/target/debug/deps\"; \
                 touch \"$src/Cargo.toml\" \"$src/target/debug/.cargo-lock\"; \
                 printf 123456 > \"$src/target/debug/deps/blob\"; \
                 find \"$1\" -exec touch -d '10 days ago' {} +; \
                 mount --bind \"$src\" \"$2\"";
    let output = in_namespace(&sandbox, setup, &[&base, &alias])?;
    let (stdout, stderr) = text(&output);
    assert_nothing_to_clean(&stdout, &stderr, "含转义与非 UTF-8 字节的路径");
    assert_eq!(code(&output), 0, "{stdout}{stderr}");

    // 对照：去掉标记后，同一布局的别名入口是普通候选，证明上面的 0 来自保护而不是布局问题。
    fs::remove_file(base.join(".noclean"))?;
    let control = in_namespace(&sandbox, setup, &[&base, &alias])?;
    let (stdout, stderr) = text(&control);
    assert!(stdout.contains("可清理"), "{stdout}{stderr}");
    Ok(())
}

#[test]
fn a_mount_shadowing_the_source_does_not_create_a_phantom_alias() -> TestResult {
    // 绑定之后在 real 上叠了 tmpfs：real/proj 不再可达，排除路径 real 现在指向另一个对象。
    // 该目录只经别名可达，没有其他入口可以证明与它冲突。这是能力边界，不是保护。
    let sandbox = layout()?;
    let (real, proj, alias) = (
        sandbox.root().join("real"),
        sandbox.root().join("real/proj"),
        sandbox.root().join("alias"),
    );
    write_config(
        &sandbox,
        std::slice::from_ref(&alias),
        std::slice::from_ref(&real),
    )?;
    let output = in_namespace(
        &sandbox,
        "mount --bind \"$1\" \"$2\"; mount -t tmpfs tmpfs \"$3\"",
        &[&proj, &alias, &real],
    )?;
    let (stdout, stderr) = text(&output);
    assert!(
        stdout.contains("可清理 1 个") && stdout.contains("预计可释放 6 B"),
        "{stdout}{stderr}"
    );
    assert_eq!(code(&output), 0, "{stdout}{stderr}");
    Ok(())
}

#[test]
fn verifying_aliases_never_enters_the_protected_subtree() -> TestResult {
    for (protection, reversed) in [("marker", false), ("marker", true), ("exclusion", false)] {
        let sandbox = layout()?;
        let (real, proj, alias) = (
            sandbox.root().join("real"),
            sandbox.root().join("real/proj"),
            sandbox.root().join("alias"),
        );
        let (roots, excludes) = if protection == "marker" {
            fs::write(real.join(".noclean"), b"")?;
            (
                if reversed {
                    vec![alias.clone(), real.clone()]
                } else {
                    vec![real.clone(), alias.clone()]
                },
                vec![],
            )
        } else {
            (vec![alias.clone()], vec![real.clone()])
        };
        write_config(&sandbox, &roots, &excludes)?;
        let (output, paths) = traced(&sandbox, BIND, &[&proj, &alias])?;
        let (stdout, stderr) = text(&output);
        assert_nothing_to_clean(&stdout, &stderr, protection);
        // 对照：轨迹确实看得到访问（别名入口本身与 mountinfo）。
        assert!(paths.contains(&alias), "轨迹应包含别名入口: {paths:?}");
        let mountinfo_reads = paths
            .iter()
            .filter(|path| path.as_path() == Path::new("/proc/self/mountinfo"))
            .count();
        assert_eq!(mountinfo_reads, 1, "每次运行只读取一次挂载快照: {paths:?}");
        // 受保护的 real 之下：标记查询之外没有任何访问（配置阶段读取排除目录自身的身份属于既有行为，不在其下）。
        let below_real: Vec<_> = paths
            .iter()
            .filter(|path| path.starts_with(&real) && path.as_path() != real)
            .filter(|path| path.file_name().is_none_or(|name| name != ".noclean"))
            .collect();
        assert!(
            below_real.is_empty(),
            "{protection}: 进入了受保护子树: {below_real:?}"
        );
        // 别名入口之下只允许查询豁免标记，不得读取目录内容。
        let below_alias: Vec<_> = paths
            .iter()
            .filter(|path| path.starts_with(&alias) && path.as_path() != alias)
            .filter(|path| path.file_name().is_none_or(|name| name != ".noclean"))
            .collect();
        assert!(
            below_alias.is_empty(),
            "{protection}: 读取了别名入口之下的内容: {below_alias:?}"
        );
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// L-14：保护按对象延续，不因扫描起点改变而重新获得清理资格（第四轮）。
// 从来源一侧递归抵达同一对象时沿途没有跨挂载，保护由挂载快照推导的范围传递（src/shield.rs）。
// ---------------------------------------------------------------------------

/// `projects/{proj[,proj2]}`（各 6 B 产物）与 `guard/alias`，全部回拨 10 天。
struct Fourth {
    sandbox: Sandbox,
    projects: PathBuf,
    proj: PathBuf,
    guard: PathBuf,
    alias: PathBuf,
}

fn fourth(sibling: bool) -> Result<Fourth, Box<dyn std::error::Error>> {
    let sandbox = Sandbox::new()?;
    let projects = sandbox.root().join("projects");
    let proj = projects.join("proj");
    cargo_project(&proj)?;
    if sibling {
        cargo_project(&projects.join("proj2"))?;
    }
    let guard = sandbox.root().join("guard");
    let alias = guard.join("alias");
    fs::create_dir_all(&alias)?;
    age_tree(&projects, 10)?;
    Ok(Fourth {
        sandbox,
        projects,
        proj,
        guard,
        alias,
    })
}

fn assert_summary(output: &Output, candidates: usize, bytes: usize, what: &str) {
    let (stdout, stderr) = text(output);
    assert!(
        stdout.contains(&format!("候选 {candidates} 个"))
            && stdout.contains(&format!("预计可释放 {bytes} B")),
        "{what}: 期望候选 {candidates}、{bytes} B\n{stdout}{stderr}"
    );
    assert_eq!(code(output), 0, "{what}: {stdout}{stderr}");
}

#[test]
fn protection_is_the_same_from_either_side_for_every_script_scenario() -> TestResult {
    // 第四轮独立脚本的七个场景，各含无兄弟项目（原脚本）与有兄弟项目两种布局。
    for sibling in [false, true] {
        for name in [
            "exclude",
            "marked",
            "marked-reverse",
            "direct",
            "control",
            "deep",
            "subdir",
        ] {
            let l = fourth(sibling)?;
            let (mut roots, mut excludes) = (vec![l.projects.clone()], vec![]);
            let mut source = l.proj.clone();
            if ["exclude", "direct", "deep", "subdir"].contains(&name) {
                excludes.push(l.guard.clone());
            }
            if name.starts_with("marked") {
                fs::write(l.guard.join(".noclean"), b"")?;
                roots.push(l.guard.clone());
                if name.ends_with("reverse") {
                    roots.reverse();
                }
            }
            if name == "direct" {
                roots = vec![l.proj.clone()];
            }
            match name {
                "deep" => source = l.proj.join("target/debug/deps"),
                "subdir" => source = l.proj.join("target"),
                _ => {}
            }
            write_config(&l.sandbox, &roots, &excludes)?;
            let output = in_namespace(&l.sandbox, BIND, &[&source, &l.alias])?;
            let others = usize::from(sibling);
            let (candidates, bytes) = match name {
                "control" => (1 + others, 6 * (1 + others)),
                "direct" => (0, 0),
                _ => (others, 6 * others),
            };
            assert_summary(
                &output,
                candidates,
                bytes,
                &format!("{name} sibling={sibling}"),
            );
        }
    }
    Ok(())
}

#[test]
fn a_protected_source_inside_a_candidate_is_kept_and_not_measured() -> TestResult {
    // 来源是候选内部不参与许可证据的目录：排除路径按选择性清理保留子树；豁免标记使整个候选免于清理。
    for protection in ["exclusion", "marker"] {
        let l = fourth(false)?;
        let incremental = l.proj.join("target/debug/incremental");
        fs::create_dir_all(&incremental)?;
        fs::write(incremental.join("data"), b"123456789")?;
        age_tree(&l.projects, 10)?;
        let (roots, excludes) = if protection == "exclusion" {
            (vec![l.projects.clone()], vec![l.guard.clone()])
        } else {
            fs::write(l.guard.join(".noclean"), b"")?;
            (vec![l.projects.clone(), l.guard.clone()], vec![])
        };
        write_config(&l.sandbox, &roots, &excludes)?;
        let output = in_namespace(&l.sandbox, BIND, &[&incremental, &l.alias])?;
        let (stdout, stderr) = text(&output);
        if protection == "exclusion" {
            assert!(
                stdout.contains("选择性清理 1 个") && stdout.contains("预计可释放 6 B"),
                "{stdout}{stderr}"
            );
            assert!(!stdout.contains("15 B"), "受保护内容不得计量: {stdout}");
        } else {
            assert!(
                stdout.contains("跳过 1 个") && stdout.contains("预计可释放 0 B"),
                "豁免标记触发整候选保护，不得改成选择性清理: {stdout}{stderr}"
            );
        }
        assert_eq!(code(&output), 0, "{protection}: {stdout}{stderr}");
        // 干跑不删除任何文件。
        assert!(incremental.join("data").exists());
    }
    Ok(())
}

#[test]
fn every_entry_of_one_source_protects_it_even_when_another_entry_is_unprotected() -> TestResult {
    let l = fourth(true)?;
    let open = l.sandbox.root().join("open/entry");
    fs::create_dir_all(&open)?;
    let second = l.guard.join("second");
    fs::create_dir_all(&second)?;
    write_config(
        &l.sandbox,
        std::slice::from_ref(&l.projects),
        std::slice::from_ref(&l.guard),
    )?;
    let output = in_namespace(
        &l.sandbox,
        "mount --bind \"$1\" \"$2\"; mount --bind \"$1\" \"$3\"; mount --bind \"$1\" \"$4\"",
        &[&l.proj, &l.alias, &second, &open],
    )?;
    assert_summary(&output, 1, 6, "三个入口，其中两个受保护");
    Ok(())
}

#[test]
fn a_shadowed_protected_entry_is_not_a_protection_and_this_is_a_documented_boundary() -> TestResult
{
    let l = fourth(true)?;
    write_config(
        &l.sandbox,
        std::slice::from_ref(&l.projects),
        std::slice::from_ref(&l.guard),
    )?;
    let output = in_namespace(
        &l.sandbox,
        "mount --bind \"$1\" \"$2\"; mount -t tmpfs tmpfs \"$3\"",
        &[&l.proj, &l.alias, &l.guard],
    )?;
    // guard 被 tmpfs 遮盖：来源在本命名空间内只经原路径可达，没有可证明的受保护入口。
    assert_summary(&output, 2, 12, "遮蔽后的入口不构成保护");
    Ok(())
}

#[test]
fn source_with_non_utf8_name_and_escaped_mount_point_is_protected() -> TestResult {
    let l = fourth(false)?;
    let spaced = l.guard.join("al ias");
    fs::create_dir_all(&spaced)?;
    write_config(
        &l.sandbox,
        std::slice::from_ref(&l.projects),
        std::slice::from_ref(&l.guard),
    )?;
    let setup = "src=\"$1/pro$(printf '\\377')j\"; mkdir -p \"$src/target/debug/deps\"; \
                 touch \"$src/Cargo.toml\" \"$src/target/debug/.cargo-lock\"; \
                 printf 123456 > \"$src/target/debug/deps/blob\"; \
                 find \"$src\" -exec touch -d '10 days ago' {} +; \
                 mount --bind \"$src\" \"$2\"";
    let output = in_namespace(&l.sandbox, setup, &[&l.projects, &spaced])?;
    // 非 UTF-8 来源与带空格的挂载点（mountinfo 以 \377、\040 转义）：该项目受保护，proj 照常。
    // 若保护失效，非 UTF-8 项目会成为无法记录审计路径的故障候选（退出码 2）。
    assert_summary(&output, 1, 6, "非 UTF-8 来源");
    let (stdout, _) = text(&output);
    assert!(stdout.contains("故障 0 个"), "{stdout}");
    Ok(())
}

#[test]
fn scan_root_and_mount_point_need_not_coincide_and_mount_order_is_irrelevant() -> TestResult {
    for alias_first in [true, false] {
        let l = fourth(true)?;
        let mnt = l.sandbox.root().join("mnt");
        fs::create_dir_all(&mnt)?;
        write_config(
            &l.sandbox,
            std::slice::from_ref(&mnt),
            std::slice::from_ref(&l.guard),
        )?;
        // 扫描根 mnt 是 projects 的绑定入口（挂载根是 projects，不是扫描根）；proj 另有受保护的入口 guard/alias。
        let setup = if alias_first {
            "mount --bind \"$1\" \"$3\"; mount --bind \"$2\" \"$4\""
        } else {
            "mount --bind \"$2\" \"$4\"; mount --bind \"$1\" \"$3\""
        };
        // $1 = proj, $2 = projects, $3 = guard/alias, $4 = mnt
        let output = in_namespace(&l.sandbox, setup, &[&l.proj, &l.projects, &l.alias, &mnt])?;
        assert_summary(&output, 1, 6, &format!("alias_first={alias_first}"));
    }
    Ok(())
}

#[test]
fn verifying_protection_never_enters_the_protected_object_from_the_source_side() -> TestResult {
    for protection in ["exclusion", "marker", "marker-reverse"] {
        let l = fourth(true)?;
        // 来源内部放一个“陷阱”目录：任何对它的访问都说明进入了受保护对象。
        fs::create_dir_all(l.proj.join("secret/inner"))?;
        let (roots, excludes) = if protection == "exclusion" {
            (vec![l.projects.clone()], vec![l.guard.clone()])
        } else {
            fs::write(l.guard.join(".noclean"), b"")?;
            let mut roots = vec![l.projects.clone(), l.guard.clone()];
            if protection.ends_with("reverse") {
                roots.reverse();
            }
            (roots, vec![])
        };
        write_config(&l.sandbox, &roots, &excludes)?;
        let (output, paths) = traced(&l.sandbox, BIND, &[&l.proj, &l.alias])?;
        assert_summary(&output, 1, 6, protection);
        // 对照：兄弟项目被正常读取，证明轨迹看得见发现阶段的访问。
        assert!(
            paths
                .iter()
                .any(|path| path.starts_with(l.projects.join("proj2/target"))),
            "{protection}: 轨迹应包含兄弟项目: {paths:?}"
        );
        let inside: Vec<_> = paths
            .iter()
            .filter(|path| path.starts_with(&l.proj) && path.as_path() != l.proj)
            .collect();
        assert!(
            inside.is_empty(),
            "{protection}: 进入了受保护对象: {inside:?}"
        );
        if protection == "exclusion" {
            // 单一扫描根时连来源目录自身都不需要读取元数据。
            assert!(
                !paths.iter().any(|path| path.starts_with(&l.proj)),
                "{protection}: {paths:?}"
            );
        }
    }
    Ok(())
}

#[test]
fn protection_holds_at_every_depth_of_the_recursive_discovery() -> TestResult {
    for depth in [1usize, 3, 5] {
        let l = fourth(false)?;
        let mut group = l.projects.clone();
        for level in 0..depth {
            group = group.join(format!("group{level}"));
        }
        let (guarded, open) = (group.join("guarded"), group.join("open"));
        cargo_project(&guarded)?;
        cargo_project(&open)?;
        age_tree(&l.projects, 10)?;
        write_config(
            &l.sandbox,
            std::slice::from_ref(&l.projects),
            std::slice::from_ref(&l.guard),
        )?;
        let output = in_namespace(&l.sandbox, BIND, &[&guarded, &l.alias])?;
        // 受保护项目在任意深度都不列为候选；同深度的 open 与根下的 proj 照常。
        assert_summary(&output, 2, 12, &format!("depth={depth}"));
        let (stdout, _) = text(&output);
        assert!(!stdout.contains("guarded/target"), "{stdout}");
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// L-17：同一对象经多个入口获得不同类别的保护时，按语义合并，结果不依赖任何顺序（第五轮）。
// 整候选豁免（标记）优先于子树选择性保留（排除）；新增较弱的保护不降低已成立的较强保护。
// ---------------------------------------------------------------------------

/// `projects/proj`（debug/deps/blob 为 6 B，`target/cache/cache-file` 为 9 B）、可选兄弟项目；
/// 排除目录与带 `.noclean` 的已配置扫描根目录，名称由调用方决定（用于交换字典序）。
struct Mixed {
    sandbox: Sandbox,
    projects: PathBuf,
    cache: PathBuf,
    excluded: PathBuf,
    marked: PathBuf,
}

fn mixed(
    excluded_name: &str,
    marked_name: &str,
    sibling: bool,
) -> Result<Mixed, Box<dyn std::error::Error>> {
    let sandbox = Sandbox::new()?;
    let projects = sandbox.root().join("projects");
    let proj = projects.join("proj");
    cargo_project(&proj)?;
    let cache = proj.join("target/cache");
    fs::create_dir_all(&cache)?;
    fs::write(cache.join("cache-file"), b"123456789")?;
    if sibling {
        cargo_project(&projects.join("proj2"))?;
    }
    let (excluded, marked) = (
        sandbox.root().join(excluded_name),
        sandbox.root().join(marked_name),
    );
    fs::create_dir_all(excluded.join("alias"))?;
    fs::create_dir_all(marked.join("alias"))?;
    fs::write(marked.join(".noclean"), b"")?;
    age_tree(&projects, 10)?;
    Ok(Mixed {
        sandbox,
        projects,
        cache,
        excluded,
        marked,
    })
}

/// 绑定入口：`hits` 里的 "exclude"、"marker" 依次对应排除目录与带标记的扫描根下的 `alias`，按给定顺序挂载。
fn mix_bind(m: &Mixed, hits: &[&str]) -> (String, Vec<PathBuf>) {
    let mut setup = Vec::new();
    let mut args = vec![m.cache.clone()];
    for (index, hit) in hits.iter().enumerate() {
        setup.push(format!("mount --bind \"$1\" \"${}\"", index + 2));
        args.push(match *hit {
            "exclude" => m.excluded.join("alias"),
            _ => m.marked.join("alias"),
        });
    }
    let setup = if setup.is_empty() {
        "true".into()
    } else {
        setup.join("; ")
    };
    (setup, args)
}

fn run_mixed(
    m: &Mixed,
    hits: &[&str],
    roots_reversed: bool,
) -> Result<Output, Box<dyn std::error::Error>> {
    let mut roots = vec![m.projects.clone(), m.marked.clone()];
    if roots_reversed {
        roots.reverse();
    }
    write_config(&m.sandbox, &roots, std::slice::from_ref(&m.excluded))?;
    let (setup, args) = mix_bind(m, hits);
    let args: Vec<&Path> = args.iter().map(PathBuf::as_path).collect();
    Ok(in_namespace(&m.sandbox, &setup, &args)?)
}

/// 单一排除：选择性清理，受保护的 9 B 不计量；单一标记：整候选跳过，0 B；两者同时命中：整候选跳过，0 B。
fn assert_mixed(output: &Output, expect_marker: bool, what: &str) -> TestResult {
    let (stdout, stderr) = text(output);
    if expect_marker {
        assert!(
            stdout.contains("候选 1 个")
                && stdout.contains("跳过 1 个")
                && stdout.contains("选择性清理 0 个")
                && stdout.contains("预计可释放 0 B"),
            "{what}: 豁免标记须使整个候选免于清理\n{stdout}{stderr}"
        );
        let row = candidate_row(&stdout, "target").ok_or("缺少候选行")?;
        assert!(row.starts_with("跳过("), "{what}: {row}");
    } else {
        assert!(
            stdout.contains("选择性清理 1 个")
                && stdout.contains("跳过 0 个")
                && stdout.contains("预计可释放 6 B"),
            "{what}: 单一排除应选择性清理 6 B\n{stdout}{stderr}"
        );
        assert!(
            !stdout.contains("15 B"),
            "{what}: 受保护的 9 B 不得计量: {stdout}"
        );
    }
    assert_eq!(code(output), 0, "{what}: {stdout}{stderr}");
    Ok(())
}

#[test]
fn l17_script_scenarios_do_not_depend_on_entry_names_or_mount_order() -> TestResult {
    // (名称方案：排除目录名, 标记目录名), 命中, 挂载顺序在 hits 中给出。
    let cases: [(&str, &str, &str, &[&str], bool); 6] = [
        ("marker", "a", "z", &["marker"], false),
        ("exclude", "a", "z", &["exclude"], false),
        ("exclude-first", "a", "z", &["exclude", "marker"], true),
        ("marker-first", "z", "a", &["exclude", "marker"], true),
        (
            "exclude-first-reversed",
            "a",
            "z",
            &["marker", "exclude"],
            true,
        ),
        (
            "marker-first-reversed",
            "z",
            "a",
            &["marker", "exclude"],
            true,
        ),
    ];
    for (name, x, mk, hits, expect_marker) in cases {
        for roots_reversed in [false, true] {
            let m = mixed(x, mk, false)?;
            let output = run_mixed(&m, hits, roots_reversed)?;
            assert_mixed(
                &output,
                expect_marker || name == "marker",
                &format!("{name} roots_reversed={roots_reversed}"),
            )?;
            assert!(m.cache.join("cache-file").exists());
        }
    }
    Ok(())
}

#[test]
fn l17_unprotected_and_unrelated_candidates_keep_working_beside_a_double_protected_one()
-> TestResult {
    // 无保护的对照：没有任何绑定入口时 proj 正常清理 15 B；有双重保护时兄弟项目仍是正常候选。
    let control = mixed("a", "z", true)?;
    let output = run_mixed(&control, &[], false)?;
    let (stdout, stderr) = text(&output);
    assert!(
        stdout.contains("候选 2 个")
            && stdout.contains("可清理 2 个")
            && stdout.contains("预计可释放 21 B"),
        "{stdout}{stderr}"
    );

    let m = mixed("a", "z", true)?;
    let output = run_mixed(&m, &["exclude", "marker"], false)?;
    let (stdout, stderr) = text(&output);
    assert!(
        stdout.contains("候选 2 个")
            && stdout.contains("跳过 1 个")
            && stdout.contains("可清理 1 个")
            && stdout.contains("预计可释放 6 B"),
        "{stdout}{stderr}"
    );
    let skipped = candidate_row(&stdout, "proj/target").ok_or("缺少 proj 候选行")?;
    assert!(skipped.starts_with("跳过("), "{skipped}");
    let healthy = candidate_row(&stdout, "proj2/target").ok_or("缺少 proj2 候选行")?;
    assert!(healthy.starts_with("可清理"), "{healthy}");
    Ok(())
}

#[test]
fn l17_overlapping_protections_at_different_depths_exempt_the_whole_candidate() -> TestResult {
    // 排除入口保护 target/cache，标记入口保护其内部更深的 target/cache/deep：整候选免于清理。
    let m = mixed("a", "z", false)?;
    let deep = m.cache.join("deep");
    fs::create_dir_all(&deep)?;
    fs::write(deep.join("inner"), b"1")?;
    age_tree(&m.projects, 10)?;
    write_config(
        &m.sandbox,
        &[m.projects.clone(), m.marked.clone()],
        std::slice::from_ref(&m.excluded),
    )?;
    let output = in_namespace(
        &m.sandbox,
        "mount --bind \"$1\" \"$3\"; mount --bind \"$2\" \"$4\"",
        &[
            &m.cache,
            &deep,
            &m.excluded.join("alias"),
            &m.marked.join("alias"),
        ],
    )?;
    assert_mixed(&output, true, "不同深度的保护范围重叠")
}

#[test]
fn l17_the_protected_subtrees_are_never_entered_when_both_protections_hit() -> TestResult {
    for hits in [["exclude", "marker"], ["marker", "exclude"]] {
        let m = mixed("a", "z", true)?;
        let mut roots = vec![m.projects.clone(), m.marked.clone()];
        roots.reverse();
        write_config(&m.sandbox, &roots, std::slice::from_ref(&m.excluded))?;
        let (setup, args) = mix_bind(&m, &hits);
        let args: Vec<&Path> = args.iter().map(PathBuf::as_path).collect();
        let (output, paths) = traced(&m.sandbox, &setup, &args)?;
        assert_mixed_two_candidates(&output)?;
        assert!(
            paths
                .iter()
                .any(|path| path.starts_with(m.projects.join("proj2/target"))),
            "对照：轨迹应包含兄弟项目: {paths:?}"
        );
        let inside: Vec<_> = paths
            .iter()
            .filter(|path| path.starts_with(&m.cache) && path.as_path() != m.cache)
            .collect();
        assert!(inside.is_empty(), "{hits:?}: 进入了受保护子树: {inside:?}");
    }
    Ok(())
}

fn assert_mixed_two_candidates(output: &Output) -> TestResult {
    let (stdout, stderr) = text(output);
    assert!(
        stdout.contains("候选 2 个")
            && stdout.contains("跳过 1 个")
            && stdout.contains("预计可释放 6 B"),
        "{stdout}{stderr}"
    );
    assert_eq!(code(output), 0, "{stdout}{stderr}");
    Ok(())
}

#[test]
fn cross_project_denial_reaches_an_independent_bind_alias_in_both_orders() -> TestResult {
    let sandbox = Sandbox::new()?;
    let root = sandbox.projects();
    let project = root.join("project");
    let alias = sandbox.root().join("alias");
    fs::create_dir(&alias)?;
    fs::write(root.join("build.sbt"), b"")?;
    cargo_project(&project)?;
    cargo_project(&project.join("target/nested"))?;
    age_tree(&root, 10)?;
    let before = snapshot(&root)?;
    for roots in [[alias.clone(), root.clone()], [root.clone(), alias.clone()]] {
        write_config(&sandbox, &roots, &[])?;
        let output = in_namespace(&sandbox, r#"mount --bind "$1" "$2""#, &[&project, &alias])?;
        let (out, err) = text(&output);
        assert_eq!(code(&output), 0, "{out}{err}");
        assert!(
            out.contains("候选 1 个 | 可清理 1 个")
                && out.contains("[未许可]")
                && out.lines().any(|line| line.starts_with("可清理")
                    && line.ends_with("alias/target/nested/target")),
            "{out}"
        );
        assert_eq!(snapshot(&root)?, before);
    }
    Ok(())
}
