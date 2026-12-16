//! 内置产物许可矩阵与产物身份证据。
//!
//! 只有实际识别的（类型，相对路径）组合才能查表；未列出的组合一律无默认许可。
//! `Evidence` 项还需本地证据成立。证据只检查本地对象，不启动外部工具，不跟随链接。

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::config::normalize;
use crate::platform;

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
}

/// 判断产物的身份证据是否成立。
///
/// - `cargo`：`target` 下 `debug`/`release`（或 `<目标平台>/debug|release`）同时存在普通文件 `.cargo-lock` 与真实目录 `deps`。
/// - `node`：`node_modules/.package-lock.json` 为普通文件，可解析为 JSON 对象，`lockfileVersion` 为 3 且 `packages` 为对象。
/// - `cmake`：`CMakeCache.txt` 为普通文件，`CMAKE_HOME_DIRECTORY` 唯一且绝对路径等于项目根。
///
/// 证据缺失或不符返回 `Ok(false)`；证据存在却不可读返回错误（调用方须按故障处理）。
pub fn evidence_holds(
    type_key: &str,
    artifact: &Path,
    project_root: &Path,
) -> Result<bool, EvidenceError> {
    match type_key {
        "cargo" => cargo_evidence(artifact),
        "node" => node_evidence(artifact),
        "cmake" => cmake_evidence(artifact, project_root),
        _ => Ok(false),
    }
}

fn read_meta(path: &Path) -> Result<Option<fs::Metadata>, EvidenceError> {
    platform::symlink_meta_opt(path).map_err(|source| EvidenceError::Unreadable {
        path: path.to_path_buf(),
        source,
    })
}

fn is_regular_file(path: &Path) -> Result<bool, EvidenceError> {
    Ok(read_meta(path)?.is_some_and(|meta| meta.is_file()))
}

fn is_real_dir(path: &Path) -> Result<bool, EvidenceError> {
    Ok(read_meta(path)?.is_some_and(|meta| meta.is_dir()))
}

fn cargo_evidence(target: &Path) -> Result<bool, EvidenceError> {
    let mut output_dirs: Vec<PathBuf> = vec![target.join("debug"), target.join("release")];
    let entries = fs::read_dir(target).map_err(|source| EvidenceError::Unreadable {
        path: target.to_path_buf(),
        source,
    })?;
    for entry in entries {
        let entry = entry.map_err(|source| EvidenceError::Unreadable {
            path: target.to_path_buf(),
            source,
        })?;
        let path = entry.path();
        if is_real_dir(&path)? {
            output_dirs.push(path.join("debug"));
            output_dirs.push(path.join("release"));
        }
    }
    for dir in output_dirs {
        if is_regular_file(&dir.join(".cargo-lock"))? && is_real_dir(&dir.join("deps"))? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn node_evidence(artifact: &Path) -> Result<bool, EvidenceError> {
    let lock = artifact.join(".package-lock.json");
    if !is_regular_file(&lock)? {
        return Ok(false);
    }
    let bytes = fs::read(&lock).map_err(|source| EvidenceError::Unreadable {
        path: lock.clone(),
        source,
    })?;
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

fn cmake_evidence(build_dir: &Path, project_root: &Path) -> Result<bool, EvidenceError> {
    const KEY: &str = "CMAKE_HOME_DIRECTORY:INTERNAL=";
    let cache = build_dir.join("CMakeCache.txt");
    if !is_regular_file(&cache)? {
        return Ok(false);
    }
    let bytes = fs::read(&cache).map_err(|source| EvidenceError::Unreadable {
        path: cache.clone(),
        source,
    })?;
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
        fs::create_dir_all(&artifact).map_err(|source| EvidenceError::Unreadable {
            path: artifact.clone(),
            source,
        })?;
        let lock = artifact.join(".package-lock.json");
        fs::write(&lock, br#"{"lockfileVersion": 2, "packages": {}}"#).map_err(|source| {
            EvidenceError::Unreadable {
                path: lock.clone(),
                source,
            }
        })?;
        assert!(!node_evidence(&artifact)?);
        fs::write(&lock, br#"{"lockfileVersion": 3, "packages": {}}"#).map_err(|source| {
            EvidenceError::Unreadable {
                path: lock.clone(),
                source,
            }
        })?;
        assert!(node_evidence(&artifact)?);
        fs::write(&lock, b"not json").map_err(|source| EvidenceError::Unreadable {
            path: lock.clone(),
            source,
        })?;
        assert!(!node_evidence(&artifact)?);
        Ok(())
    }
}

#[cfg(test)]
mod evidence_tests {
    use super::*;

    fn io_err(path: &Path) -> impl Fn(io::Error) -> EvidenceError + '_ {
        move |source| EvidenceError::Unreadable {
            path: path.to_path_buf(),
            source,
        }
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
        assert!(!cargo_evidence(&target)?, "缺少 deps 时不成立");
        fs::create_dir_all(target.join("debug/deps")).map_err(io_err(&target))?;
        assert!(cargo_evidence(&target)?);
        fs::remove_dir_all(target.join("debug")).map_err(io_err(&target))?;
        fs::create_dir_all(target.join("x86_64-unknown-linux-gnu/release/deps"))
            .map_err(io_err(&target))?;
        fs::write(
            target.join("x86_64-unknown-linux-gnu/release/.cargo-lock"),
            b"",
        )
        .map_err(io_err(&target))?;
        assert!(cargo_evidence(&target)?, "目标平台子目录也应成立");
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
        assert!(cmake_evidence(&build, &project)?);
        fs::write(&cache, "CMAKE_HOME_DIRECTORY:INTERNAL=/elsewhere\n").map_err(io_err(&cache))?;
        assert!(!cmake_evidence(&build, &project)?, "路径不一致不成立");
        fs::write(
            &cache,
            format!("CMAKE_HOME_DIRECTORY:INTERNAL={home}\nCMAKE_HOME_DIRECTORY:INTERNAL={home}\n"),
        )
        .map_err(io_err(&cache))?;
        assert!(!cmake_evidence(&build, &project)?, "重复条目不成立");
        Ok(())
    }
}
