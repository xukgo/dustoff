//! 内置产物许可矩阵与产物身份证据。
//!
//! 只有实际识别的（类型，相对路径）组合才能查表；未列出的组合一律无默认许可。
//! `Evidence` 项还需本地证据成立。证据路径逐级核验（修复 R04）：
//! 每个目录先过守卫，通过后才读取其子项；证据路径上出现的情形分为四类：
//! - 不存在或不满足证据的输出目录：不授予证据，不属于故障。
//! - 受保护分支（全局排除、挂载边界，守卫返回 [`Refusal::Protected`]）：按既有保护契约不进入，
//!   不读取其内部，不贡献证据，也不是证据缺失或故障（cleanup-safety：按配置剪枝不属于证据缺失）。
//! - 符号链接，以及无法读取、无法核验身份等真实故障：局部故障，返回 [`EvidenceError`]（fail-closed）。
//! - 有效证据与上述故障并存时，全部输出目录都要核验，有效证据不得掩盖故障；结论与目录枚举顺序无关。
//!
//! 证据只检查本地对象，不启动外部工具，不跟随链接。

use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use crate::config::normalize;
use crate::platform;

/// 守卫拒绝进入目录的原因。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// 已证明属于独立保护分支（全局排除、挂载边界），按保护契约不进入，不是故障。
    Protected(String),
    /// 无法完成必要的核验（读取失败、身份不明），属于真实故障。
    Fault(String),
}

/// 证据路径上每个目录必经的守卫：返回 `Err` 表示该目录不可进入。
pub type DirGuard<'a> = &'a dyn Fn(&Path) -> Result<(), Refusal>;

/// 内置许可级别。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    /// 类型与名称相符即可。
    Direct,
    /// 另须产物身份证据成立。
    Evidence,
    /// 无默认许可，只能由精确自定义规则授权。
    Closed,
}

/// 查询许可矩阵。`type_key` 为规范键，`rel` 为上游返回的相对路径（可含 `/`）。
pub fn level(type_key: &str, rel: &str) -> Level {
    match (type_key, rel) {
        ("python", "__pycache__" | ".pytest_cache") => Level::Direct,
        ("cargo", "target")
        | ("node", "node_modules")
        | ("cmake", "build" | "cmake-build-debug" | "cmake-build-release") => Level::Evidence,
        _ => Level::Closed,
    }
}

#[derive(Debug, thiserror::Error)]
pub enum EvidenceError {
    #[error("身份证据不可读 {path}: {source}")]
    Unreadable {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("身份证据路径不安全，不得用于取证 {path}: {reason}")]
    Unsafe { path: PathBuf, reason: String },
}

/// 判断产物的身份证据是否成立。
///
/// - `cargo`：`target` 下 `debug`/`release`（或 `<目标平台>/debug|release`）同时存在普通文件 `.cargo-lock` 与真实目录 `deps`。
/// - `node`：`node_modules/.package-lock.json` 为普通文件，可解析为 JSON 对象，`lockfileVersion` 为 3 且 `packages` 为对象。
/// - `cmake`：`CMakeCache.txt` 为普通文件，`CMAKE_HOME_DIRECTORY` 唯一且绝对路径等于项目根。
pub fn evidence_holds(
    type_key: &str,
    artifact: &Path,
    project_root: &Path,
    guard: DirGuard<'_>,
) -> Result<bool, EvidenceError> {
    match type_key {
        "cargo" => cargo_evidence(artifact, guard),
        "node" => node_evidence(artifact, guard),
        "cmake" => cmake_evidence(artifact, project_root, guard),
        _ => Ok(false),
    }
}

/// 沿 `segments` 逐级取得证据对象的结果。
enum Walk {
    Found(PathBuf),
    /// 对象缺失、类型不符，或最终层为链接：不是证据，也不是故障。
    Absent,
    /// 途经受保护分支：未进入，不贡献证据。
    Protected,
}

/// 沿 `segments` 逐级取得证据对象。
///
/// 每个目录（包括最终目录）都必须是真实目录并通过 `guard`，通过后才读取其下一分量。
/// 中间层为链接时返回 `Unsafe`；中间层为非目录或缺失时为 `Absent`；最终层为链接时按非证据处理（`Absent`）。
fn child(base: &Path, segments: &[&str], guard: DirGuard<'_>) -> Result<Walk, EvidenceError> {
    let mut current = base.to_path_buf();
    let last = segments.len().saturating_sub(1);
    for (index, segment) in segments.iter().enumerate() {
        current.push(segment);
        let Some(meta) = read_meta(&current)? else {
            return Ok(Walk::Absent);
        };
        if meta.file_type().is_symlink() {
            if index == last {
                return Ok(Walk::Absent);
            }
            return Err(EvidenceError::Unsafe {
                path: current,
                reason: "证据路径经过符号链接".into(),
            });
        }
        if meta.is_dir() {
            if let Enter::Protected = enter(&current, guard)? {
                return Ok(Walk::Protected);
            }
        } else if index < last {
            return Ok(Walk::Absent);
        }
    }
    Ok(Walk::Found(current))
}

/// 进入目录的结果。
enum Enter {
    Open,
    Protected,
}

/// 进入目录前核验守卫：真实故障返回 `Unsafe`，受保护分支返回 `Protected`。父级通过后才读取其子项。
fn enter(dir: &Path, guard: DirGuard<'_>) -> Result<Enter, EvidenceError> {
    match guard(dir) {
        Ok(()) => Ok(Enter::Open),
        Err(Refusal::Protected(_)) => Ok(Enter::Protected),
        Err(Refusal::Fault(reason)) => Err(EvidenceError::Unsafe {
            path: dir.to_path_buf(),
            reason,
        }),
    }
}

fn unreadable(path: &Path, source: io::Error) -> EvidenceError {
    EvidenceError::Unreadable {
        path: path.to_path_buf(),
        source,
    }
}

/// 读取证据普通文件的全部内容。以不跟随链接的方式打开并核验句柄确为普通文件：
/// 检查与打开之间若被替换为链接或 FIFO，结果为局部故障，既不跟随也不阻塞。
fn read_regular(path: &Path) -> Result<Vec<u8>, EvidenceError> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    let mut file =
        platform::open_no_follow(path, options).map_err(|source| unreadable(path, source))?;
    if !file
        .metadata()
        .map_err(|source| unreadable(path, source))?
        .is_file()
    {
        return Err(unreadable(
            path,
            io::Error::new(io::ErrorKind::InvalidInput, "打开后不是普通文件"),
        ));
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)
        .map_err(|source| unreadable(path, source))?;
    Ok(bytes)
}

fn read_meta(path: &Path) -> Result<Option<fs::Metadata>, EvidenceError> {
    let meta = platform::symlink_meta_opt(path).map_err(|source| EvidenceError::Unreadable {
        path: path.to_path_buf(),
        source,
    })?;
    // 无法识别的重解析点不得按普通目录或文件取证（Windows）。
    if meta.as_ref().is_some_and(platform::unrecognized_reparse) {
        return Err(EvidenceError::Unsafe {
            path: path.to_path_buf(),
            reason: "证据路径含无法识别的重解析点".into(),
        });
    }
    Ok(meta)
}

fn is_regular_file(path: &Path) -> Result<bool, EvidenceError> {
    Ok(read_meta(path)?.is_some_and(|meta| meta.is_file()))
}

fn cargo_evidence(target: &Path, guard: DirGuard<'_>) -> Result<bool, EvidenceError> {
    if let Enter::Protected = enter(target, guard)? {
        return Ok(false);
    }
    let mut triples = Vec::new();
    let entries = fs::read_dir(target).map_err(|source| unreadable(target, source))?;
    for entry in entries {
        let entry = entry.map_err(|source| unreadable(target, source))?;
        let file_type = entry
            .file_type()
            .map_err(|source| unreadable(&entry.path(), source))?;
        if !file_type.is_dir() {
            continue;
        }
        if let Ok(triple) = entry.file_name().into_string() {
            triples.push(triple);
        }
    }
    // 按名称排序，使报告的首个故障与目录枚举顺序无关。
    triples.sort_unstable();
    let mut profiles: Vec<Vec<String>> = vec![vec!["debug".into()], vec!["release".into()]];
    for triple in triples {
        profiles.push(vec![triple.clone(), "debug".into()]);
        profiles.push(vec![triple, "release".into()]);
    }
    // 全部输出目录都要核验：有效证据只满足产物身份条件，不得掩盖影响安全判定的真实故障，
    // 因此不提前返回；存在任一故障即 fail-closed。
    let mut holds = false;
    let mut first_fault = None;
    for profile in &profiles {
        match profile_holds(target, profile, guard) {
            Ok(true) => holds = true,
            Ok(false) => {}
            Err(fault) => {
                first_fault.get_or_insert(fault);
            }
        }
    }
    match first_fault {
        Some(fault) => Err(fault),
        None => Ok(holds),
    }
}

/// 核验单个输出目录（`debug`、`release` 或 `<目标平台>/debug|release`）是否成立。
/// 每个父级目录通过守卫后才读取其下一分量；受保护分支不进入；输出目录本身为链接时返回 `Unsafe`。
fn profile_holds(
    target: &Path,
    profile: &[String],
    guard: DirGuard<'_>,
) -> Result<bool, EvidenceError> {
    let refs: Vec<&str> = profile.iter().map(String::as_str).collect();
    let profile_dir = match child(target, &refs, guard)? {
        Walk::Found(dir) => dir,
        Walk::Protected => return Ok(false),
        Walk::Absent => {
            // 父级已逐级通过守卫；此处只核验输出目录这一项本身是否为链接，不读取其指向内容。
            let profile_path = refs
                .iter()
                .fold(target.to_path_buf(), |path, segment| path.join(segment));
            if read_meta(&profile_path)?.is_some_and(|meta| meta.file_type().is_symlink()) {
                return Err(EvidenceError::Unsafe {
                    path: profile_path,
                    reason: "证据路径经过符号链接".into(),
                });
            }
            return Ok(false);
        }
    };
    // 构建锁为链接时无法核验其对象，视为不安全（不等于缺失，也不等于空闲）。
    let lock = profile_dir.join(".cargo-lock");
    if read_meta(&lock)?.is_some_and(|meta| meta.file_type().is_symlink()) {
        return Err(EvidenceError::Unsafe {
            path: lock,
            reason: "构建锁为符号链接，无法安全核验".into(),
        });
    }
    if !is_regular_file(&lock)? {
        return Ok(false);
    }
    let mut deps = refs;
    deps.push("deps");
    Ok(matches!(child(target, &deps, guard)?, Walk::Found(dir) if dir.is_dir()))
}

fn node_evidence(artifact: &Path, guard: DirGuard<'_>) -> Result<bool, EvidenceError> {
    if let Enter::Protected = enter(artifact, guard)? {
        return Ok(false);
    }
    let Walk::Found(lock) = child(artifact, &[".package-lock.json"], guard)? else {
        return Ok(false);
    };
    if !is_regular_file(&lock)? {
        return Ok(false);
    }
    let bytes = read_regular(&lock)?;
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return Ok(false);
    };
    Ok(value.is_object()
        && value
            .get("lockfileVersion")
            .and_then(serde_json::Value::as_u64)
            == Some(3)
        && value
            .get("packages")
            .is_some_and(serde_json::Value::is_object))
}

fn cmake_evidence(
    build_dir: &Path,
    project_root: &Path,
    guard: DirGuard<'_>,
) -> Result<bool, EvidenceError> {
    const KEY: &str = "CMAKE_HOME_DIRECTORY:INTERNAL=";
    if let Enter::Protected = enter(build_dir, guard)? {
        return Ok(false);
    }
    let Walk::Found(cache) = child(build_dir, &["CMakeCache.txt"], guard)? else {
        return Ok(false);
    };
    if !is_regular_file(&cache)? {
        return Ok(false);
    }
    let bytes = read_regular(&cache)?;
    let Ok(text) = String::from_utf8(bytes) else {
        return Ok(false);
    };
    let values: Vec<&str> = text
        .lines()
        .filter_map(|line| line.strip_prefix(KEY))
        .map(|value| value.trim_end_matches('\r'))
        .collect();
    let [value] = values.as_slice() else {
        return Ok(false);
    };
    let home = PathBuf::from(value);
    Ok(home.is_absolute() && normalize(&home) == normalize(project_root))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn no_guard(_: &Path) -> Result<(), Refusal> {
        Ok(())
    }

    fn io_err(path: &Path) -> impl Fn(io::Error) -> EvidenceError + '_ {
        move |source| EvidenceError::Unreadable {
            path: path.to_path_buf(),
            source,
        }
    }

    #[test]
    fn matrix_matches_the_confirmed_table() {
        assert_eq!(level("python", "__pycache__"), Level::Direct);
        assert_eq!(level("python", ".venv"), Level::Closed);
        assert_eq!(level("cargo", "target"), Level::Evidence);
        assert_eq!(level("cargo", ".xwin-cache"), Level::Closed);
        assert_eq!(level("node", "node_modules"), Level::Evidence);
        assert_eq!(level("node", "android/build"), Level::Closed);
        assert_eq!(level("cmake", "cmake-build-release"), Level::Evidence);
        assert_eq!(level("unity", "Library"), Level::Closed);
        assert_eq!(level("unknown-type", "target"), Level::Closed);
    }

    #[test]
    fn node_evidence_requires_lockfile_version_three_and_packages_object()
    -> Result<(), EvidenceError> {
        let dir = tempfile::tempdir().map_err(|source| EvidenceError::Unreadable {
            path: PathBuf::from("tmp"),
            source,
        })?;
        let artifact = dir.path().join("node_modules");
        fs::create_dir_all(&artifact).map_err(io_err(&artifact))?;
        let lock = artifact.join(".package-lock.json");
        fs::write(&lock, br#"{"lockfileVersion": 2, "packages": {}}"#).map_err(io_err(&lock))?;
        assert!(!node_evidence(&artifact, &no_guard)?);
        fs::write(&lock, br#"{"lockfileVersion": 3, "packages": {}}"#).map_err(io_err(&lock))?;
        assert!(node_evidence(&artifact, &no_guard)?);
        fs::write(&lock, b"not json").map_err(io_err(&lock))?;
        assert!(!node_evidence(&artifact, &no_guard)?);
        Ok(())
    }

    #[test]
    fn cargo_evidence_needs_lock_file_and_deps_in_one_output_dir() -> Result<(), EvidenceError> {
        let dir = tempfile::tempdir().map_err(|source| EvidenceError::Unreadable {
            path: PathBuf::from("tmp"),
            source,
        })?;
        let target = dir.path().join("target");
        fs::create_dir_all(target.join("debug")).map_err(io_err(&target))?;
        fs::write(target.join("debug/.cargo-lock"), b"").map_err(io_err(&target))?;
        assert!(!cargo_evidence(&target, &no_guard)?, "缺少 deps 时不成立");
        fs::create_dir_all(target.join("debug/deps")).map_err(io_err(&target))?;
        assert!(cargo_evidence(&target, &no_guard)?);
        fs::remove_dir_all(target.join("debug")).map_err(io_err(&target))?;
        fs::create_dir_all(target.join("x86_64-unknown-linux-gnu/release/deps"))
            .map_err(io_err(&target))?;
        fs::write(
            target.join("x86_64-unknown-linux-gnu/release/.cargo-lock"),
            b"",
        )
        .map_err(io_err(&target))?;
        assert!(
            cargo_evidence(&target, &no_guard)?,
            "目标平台子目录也应成立"
        );
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn cargo_evidence_through_a_symlinked_profile_is_unsafe() -> Result<(), EvidenceError> {
        let dir = tempfile::tempdir().map_err(|source| EvidenceError::Unreadable {
            path: PathBuf::from("tmp"),
            source,
        })?;
        let target = dir.path().join("target");
        let external = dir.path().join("external");
        fs::create_dir_all(&target).map_err(io_err(&target))?;
        fs::create_dir_all(external.join("deps")).map_err(io_err(&external))?;
        fs::write(external.join(".cargo-lock"), b"").map_err(io_err(&external))?;
        std::os::unix::fs::symlink(&external, target.join("debug")).map_err(io_err(&target))?;
        let result = cargo_evidence(&target, &no_guard);
        assert!(
            matches!(result, Err(EvidenceError::Unsafe { .. })),
            "经链接的证据必须拒绝: {result:?}"
        );
        Ok(())
    }

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    /// 在 `target/<triple>/<profile>` 下建立有效 Cargo 输出（锁与 deps 同在）。
    fn valid_profile(target: &Path, rel: &str) -> TestResult {
        let dir = target.join(rel);
        fs::create_dir_all(dir.join("deps"))?;
        fs::write(dir.join(".cargo-lock"), b"")?;
        Ok(())
    }

    fn new_target() -> Result<(tempfile::TempDir, PathBuf), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let target = dir.path().join("target");
        fs::create_dir_all(&target)?;
        Ok((dir, target))
    }

    /// 守卫：名称为 `name` 的目录按给定原因拒绝，其余通过；同时记录每个被检查的目录。
    fn guard_for<'a>(
        name: &'a str,
        refusal: Refusal,
        seen: &'a std::cell::RefCell<Vec<PathBuf>>,
    ) -> impl Fn(&Path) -> Result<(), Refusal> + 'a {
        move |path: &Path| {
            seen.borrow_mut().push(path.to_path_buf());
            if path.file_name().is_some_and(|n| n == name) {
                Err(refusal.clone())
            } else {
                Ok(())
            }
        }
    }

    #[test]
    fn protected_branch_is_skipped_without_entering_and_is_not_a_fault() -> TestResult {
        let (_dir, target) = new_target()?;
        valid_profile(&target, "secret/release")?;
        let seen = std::cell::RefCell::new(Vec::new());
        let guard = guard_for("secret", Refusal::Protected("排除".into()), &seen);
        assert!(
            !cargo_evidence(&target, &guard)?,
            "受保护分支不贡献证据，也不是故障"
        );
        assert!(
            seen.borrow()
                .iter()
                .all(|p| !p.starts_with(target.join("secret/release"))),
            "不得进入受保护目录之下: {:?}",
            seen.borrow()
        );
        Ok(())
    }

    #[test]
    fn valid_evidence_coexists_with_a_protected_branch_in_any_name_order() -> TestResult {
        for protected in ["a-protected", "z-protected"] {
            let (_dir, target) = new_target()?;
            valid_profile(&target, "m-valid/debug")?;
            valid_profile(&target, &format!("{protected}/debug"))?;
            let seen = std::cell::RefCell::new(Vec::new());
            let guard = guard_for(protected, Refusal::Protected("挂载边界".into()), &seen);
            assert!(cargo_evidence(&target, &guard)?, "{protected}");
        }
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn valid_evidence_never_masks_a_link_or_unreadable_profile_in_any_name_order() -> TestResult {
        use std::os::unix::fs::PermissionsExt;
        for name in ["a-fault", "z-fault"] {
            // 符号链接输出目录
            let (dir, target) = new_target()?;
            valid_profile(&target, "m-valid/debug")?;
            fs::create_dir_all(target.join(name))?;
            std::os::unix::fs::symlink(dir.path(), target.join(name).join("debug"))?;
            let result = cargo_evidence(&target, &no_guard);
            assert!(
                matches!(result, Err(EvidenceError::Unsafe { .. })),
                "链接 {name}: {result:?}"
            );

            // 权限错误：输出目录所在目录不可访问（非 root 才有效；root 时跳过此分支会掩盖缺口，故要求失败）
            let (_dir2, target2) = new_target()?;
            valid_profile(&target2, "m-valid/debug")?;
            fs::create_dir_all(target2.join(name).join("debug"))?;
            fs::set_permissions(target2.join(name), fs::Permissions::from_mode(0o000))?;
            let result = cargo_evidence(&target2, &no_guard);
            fs::set_permissions(target2.join(name), fs::Permissions::from_mode(0o755))?;
            assert!(
                matches!(result, Err(EvidenceError::Unreadable { .. })),
                "权限错误 {name}（须以非 root 运行）: {result:?}"
            );
        }
        Ok(())
    }

    #[test]
    fn guard_fault_is_unsafe_even_when_valid_evidence_exists() -> TestResult {
        for name in ["a-bad", "z-bad"] {
            let (_dir, target) = new_target()?;
            valid_profile(&target, "m-valid/debug")?;
            valid_profile(&target, &format!("{name}/debug"))?;
            let seen = std::cell::RefCell::new(Vec::new());
            let guard = guard_for(name, Refusal::Fault("无法核验挂载身份".into()), &seen);
            let result = cargo_evidence(&target, &guard);
            assert!(
                matches!(result, Err(EvidenceError::Unsafe { .. })),
                "{name}: {result:?}"
            );
        }
        Ok(())
    }

    #[test]
    fn absent_or_incomplete_profiles_are_not_faults() -> TestResult {
        let (_dir, target) = new_target()?;
        fs::create_dir_all(target.join("x86_64-unknown-linux-gnu/release"))?;
        assert!(!cargo_evidence(&target, &no_guard)?);
        valid_profile(&target, "debug")?;
        assert!(cargo_evidence(&target, &no_guard)?);
        Ok(())
    }

    #[test]
    fn protected_artifact_base_yields_no_evidence_for_any_type() -> TestResult {
        let (_dir, target) = new_target()?;
        valid_profile(&target, "debug")?;
        fs::write(
            target.join(".package-lock.json"),
            br#"{"lockfileVersion":3,"packages":{}}"#,
        )?;
        let protect = |_: &Path| Err(Refusal::Protected("排除".into()));
        assert!(!cargo_evidence(&target, &protect)?);
        assert!(!node_evidence(&target, &protect)?);
        assert!(!cmake_evidence(&target, &target, &protect)?);
        Ok(())
    }

    #[test]
    fn cmake_evidence_requires_unique_home_directory_equal_to_project() -> Result<(), EvidenceError>
    {
        let dir = tempfile::tempdir().map_err(|source| EvidenceError::Unreadable {
            path: PathBuf::from("tmp"),
            source,
        })?;
        let project = dir.path().join("proj");
        let build = project.join("build");
        fs::create_dir_all(&build).map_err(io_err(&build))?;
        let cache = build.join("CMakeCache.txt");
        let home = project.display().to_string();
        fs::write(&cache, format!("CMAKE_HOME_DIRECTORY:INTERNAL={home}\n"))
            .map_err(io_err(&cache))?;
        assert!(cmake_evidence(&build, &project, &no_guard)?);
        fs::write(&cache, "CMAKE_HOME_DIRECTORY:INTERNAL=/elsewhere\n").map_err(io_err(&cache))?;
        assert!(
            !cmake_evidence(&build, &project, &no_guard)?,
            "路径不一致不成立"
        );
        fs::write(
            &cache,
            format!("CMAKE_HOME_DIRECTORY:INTERNAL={home}\nCMAKE_HOME_DIRECTORY:INTERNAL={home}\n"),
        )
        .map_err(io_err(&cache))?;
        assert!(
            !cmake_evidence(&build, &project, &no_guard)?,
            "重复条目不成立"
        );
        Ok(())
    }
}
