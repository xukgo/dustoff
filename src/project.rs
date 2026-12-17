//! 项目类型识别与内置产物映射。
//!
//! 标志文件识别由 Dustoff 自主完成，并记录目录内全部适用类型（上游 `scan` 每目录只返回
//! 首个命中类型，不满足 V1 要求）。产物路径建议只使用 kondo-lib 0.9.0 公开的
//! `ProjectType` 与 `Project::artifact_dirs()`；上游扫描、测量与清理入口不被调用。

use std::ffi::{OsStr, OsString};
use std::fs;
use std::io;
use std::path::Path;

use kondo_lib::{Project, ProjectType};

use crate::platform;

/// 目录项类型（不跟随链接）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    File,
    Dir,
    Symlink,
    Other,
}

/// 一个目录项的名称与类型。
#[derive(Debug, Clone)]
pub struct EntryInfo {
    pub name: OsString,
    pub kind: EntryKind,
}

/// 读取目录项（不跟随链接），发现与评估共用的只读辅助。任一条目元数据失败都使整个目录读取失败，不得当作空目录。
pub fn read_entries(dir: &Path) -> io::Result<Vec<EntryInfo>> {
    let mut out = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        // Windows：无法识别的重解析点不得按普通目录或文件放行，归为 `Other`（评估时停止整个候选，发现时不进入）。
        let unrecognized = cfg!(windows) && platform::unrecognized_reparse(&entry.metadata()?);
        let kind = if file_type.is_symlink() {
            EntryKind::Symlink
        } else if unrecognized {
            EntryKind::Other
        } else if file_type.is_dir() {
            EntryKind::Dir
        } else if file_type.is_file() {
            EntryKind::File
        } else {
            EntryKind::Other
        };
        out.push(EntryInfo {
            name: entry.file_name(),
            kind,
        });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

/// 内置类型规范键，与配置 `type_overrides` 的键一一对应（小写）。
const CANONICAL_KEYS: [&str; 23] = [
    "cargo",
    "node",
    "unity",
    "stack",
    "cabal",
    "sbt",
    "maven",
    "gradle",
    "cmake",
    "unreal",
    "jupyter",
    "python",
    "pixi",
    "composer",
    "pub",
    "elixir",
    "swift",
    "zig",
    "godot4",
    "dotnet",
    "turborepo",
    "terraform",
    "cocoapods",
];

/// 忽略大小写地解析配置键，返回规范键。
pub fn canonical_key(raw: &str) -> Option<&'static str> {
    CANONICAL_KEYS
        .iter()
        .find(|key| key.eq_ignore_ascii_case(raw))
        .copied()
}

/// 上游类型到规范键的映射（穷举，新增类型必须同时更新此处与 CANONICAL_KEYS）。
pub fn key_of(project_type: &ProjectType) -> &'static str {
    match project_type {
        ProjectType::Cargo => "cargo",
        ProjectType::Node => "node",
        ProjectType::Unity => "unity",
        ProjectType::Stack => "stack",
        ProjectType::Cabal => "cabal",
        ProjectType::SBT => "sbt",
        ProjectType::Maven => "maven",
        ProjectType::Gradle => "gradle",
        ProjectType::CMake => "cmake",
        ProjectType::Unreal => "unreal",
        ProjectType::Jupyter => "jupyter",
        ProjectType::Python => "python",
        ProjectType::Pixi => "pixi",
        ProjectType::Composer => "composer",
        ProjectType::Pub => "pub",
        ProjectType::Elixir => "elixir",
        ProjectType::Swift => "swift",
        ProjectType::Zig => "zig",
        ProjectType::Godot4 => "godot4",
        ProjectType::Dotnet => "dotnet",
        ProjectType::Turborepo => "turborepo",
        ProjectType::Terraform => "terraform",
        ProjectType::Cocoapods => "cocoapods",
    }
}

/// 精确文件名标记与类型。与 kondo-lib 0.9.0 的 `FILE_*` 常量及 scan 精确匹配分支逐项一致（见单元测试）。
type Maker = fn() -> ProjectType;
const EXACT_MARKERS: [(&str, Maker); 20] = [
    ("Cargo.toml", || ProjectType::Cargo),
    ("package.json", || ProjectType::Node),
    ("Assembly-CSharp.csproj", || ProjectType::Unity),
    ("stack.yaml", || ProjectType::Stack),
    ("cabal.project", || ProjectType::Cabal),
    ("build.sbt", || ProjectType::SBT),
    ("pom.xml", || ProjectType::Maven),
    ("CMakeLists.txt", || ProjectType::CMake),
    ("composer.json", || ProjectType::Composer),
    ("pubspec.yaml", || ProjectType::Pub),
    ("pixi.toml", || ProjectType::Pixi),
    ("mix.exs", || ProjectType::Elixir),
    ("Package.swift", || ProjectType::Swift),
    ("build.gradle", || ProjectType::Gradle),
    ("build.gradle.kts", || ProjectType::Gradle),
    ("build.zig", || ProjectType::Zig),
    ("project.godot", || ProjectType::Godot4),
    ("turbo.json", || ProjectType::Turborepo),
    (".terraform.lock.hcl", || ProjectType::Terraform),
    ("Podfile", || ProjectType::Cocoapods),
];

/// 依据目录内的普通文件标志识别全部适用类型，按规范键去重，保持首次出现的顺序。
pub fn detect(entries: &[EntryInfo]) -> Vec<ProjectType> {
    let mut found: Vec<ProjectType> = Vec::new();
    let mut push = |project_type: ProjectType| {
        if !found
            .iter()
            .any(|known| key_of(known) == key_of(&project_type))
        {
            found.push(project_type);
        }
    };

    for (name, make) in EXACT_MARKERS {
        if has_file(entries, name) {
            push(make());
        }
    }
    if has_file_suffix(entries, ".uproject") {
        push(ProjectType::Unreal);
    }
    if has_file_suffix(entries, ".ipynb") {
        push(ProjectType::Jupyter);
    }
    if has_file_suffix(entries, ".py") {
        push(ProjectType::Python);
    }
    if has_file_suffix(entries, ".csproj") || has_file_suffix(entries, ".fsproj") {
        // 与上游映射一致：.csproj/.fsproj 在目录内依次判定 Godot 4、Unity，否则为 .NET。
        if has_file(entries, "project.godot") {
            push(ProjectType::Godot4);
        } else if has_file(entries, "Assembly-CSharp.csproj") {
            push(ProjectType::Unity);
        } else {
            push(ProjectType::Dotnet);
        }
    }
    found
}

/// 目录的项目视图，用于读取上游产物路径建议。
pub fn project_view(project_type: &ProjectType, root: &std::path::Path) -> Project {
    Project {
        project_type: project_type.clone(),
        path: root.to_path_buf(),
    }
}

fn has_file(entries: &[EntryInfo], name: &str) -> bool {
    entries
        .iter()
        .any(|entry| entry.kind == EntryKind::File && entry.name == OsStr::new(name))
}

fn has_file_suffix(entries: &[EntryInfo], suffix: &str) -> bool {
    entries.iter().any(|entry| {
        entry.kind == EntryKind::File
            && entry
                .name
                .to_str()
                .is_some_and(|name| name.ends_with(suffix))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(name: &str) -> EntryInfo {
        EntryInfo {
            name: OsString::from(name),
            kind: EntryKind::File,
        }
    }

    #[test]
    fn detects_all_applicable_types_in_one_directory() {
        let entries = vec![file("Cargo.toml"), file("package.json")];
        let keys: Vec<&str> = detect(&entries).iter().map(key_of).collect();
        assert_eq!(keys, vec!["cargo", "node"]);
    }

    #[test]
    fn directory_named_like_a_marker_is_not_a_project() {
        let entries = vec![EntryInfo {
            name: OsString::from("Cargo.toml"),
            kind: EntryKind::Dir,
        }];
        assert!(detect(&entries).is_empty());
    }

    #[test]
    fn exact_markers_match_kondo_0_9_0_file_constants() {
        // 逐项取自 kondo-lib 0.9.0 src/lib.rs 的 FILE_* 常量与 scan 精确匹配分支。
        let upstream = [
            ("Cargo.toml", "cargo"),
            ("package.json", "node"),
            ("Assembly-CSharp.csproj", "unity"),
            ("stack.yaml", "stack"),
            ("cabal.project", "cabal"),
            ("build.sbt", "sbt"),
            ("pom.xml", "maven"),
            ("CMakeLists.txt", "cmake"),
            ("composer.json", "composer"),
            ("pubspec.yaml", "pub"),
            ("pixi.toml", "pixi"),
            ("mix.exs", "elixir"),
            ("Package.swift", "swift"),
            ("build.gradle", "gradle"),
            ("build.gradle.kts", "gradle"),
            ("build.zig", "zig"),
            ("project.godot", "godot4"),
            ("turbo.json", "turborepo"),
            (".terraform.lock.hcl", "terraform"),
            ("Podfile", "cocoapods"),
        ];
        assert_eq!(EXACT_MARKERS.len(), upstream.len());
        for (name, key) in upstream {
            let entry = EXACT_MARKERS.iter().find(|(marker, _)| *marker == name);
            assert!(entry.is_some(), "缺少上游标记 {name}");
            if let Some((_, make)) = entry {
                assert_eq!(key_of(&make()), key, "{name}");
            }
        }
    }

    #[test]
    fn suffix_markers_match_kondo_0_9_0_rules() {
        let keys = |names: &str| -> Vec<&'static str> {
            detect(&[file(names)]).iter().map(key_of).collect()
        };
        assert_eq!(keys("Game.uproject"), vec!["unreal"]);
        assert_eq!(keys("analysis.ipynb"), vec!["jupyter"]);
        assert_eq!(keys("tool.py"), vec!["python"]);
    }

    #[test]
    fn csproj_resolves_to_godot_unity_or_dotnet() {
        let dotnet = detect(&[file("App.csproj")]);
        assert_eq!(key_of(&dotnet[0]), "dotnet");
        let unity = detect(&[file("Assembly-CSharp.csproj"), file("Game.csproj")]);
        assert_eq!(unity.iter().map(key_of).collect::<Vec<_>>(), vec!["unity"]);
    }

    #[test]
    fn canonical_keys_fold_case_and_cover_every_type() {
        assert_eq!(canonical_key("CaRgO"), Some("cargo"));
        assert_eq!(canonical_key("carog"), None);
        assert_eq!(canonical_key("Godot4"), Some("godot4"));
        assert_eq!(CANONICAL_KEYS.len(), 23);
    }
}

#[cfg(test)]
mod mapping_tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn every_builtin_type_maps_to_a_canonical_key_and_artifact_list() {
        let all: [(ProjectType, &str); 23] = [
            (ProjectType::Cargo, "cargo"),
            (ProjectType::Node, "node"),
            (ProjectType::Unity, "unity"),
            (ProjectType::Stack, "stack"),
            (ProjectType::Cabal, "cabal"),
            (ProjectType::SBT, "sbt"),
            (ProjectType::Maven, "maven"),
            (ProjectType::Gradle, "gradle"),
            (ProjectType::CMake, "cmake"),
            (ProjectType::Unreal, "unreal"),
            (ProjectType::Jupyter, "jupyter"),
            (ProjectType::Python, "python"),
            (ProjectType::Pixi, "pixi"),
            (ProjectType::Composer, "composer"),
            (ProjectType::Pub, "pub"),
            (ProjectType::Elixir, "elixir"),
            (ProjectType::Swift, "swift"),
            (ProjectType::Zig, "zig"),
            (ProjectType::Godot4, "godot4"),
            (ProjectType::Dotnet, "dotnet"),
            (ProjectType::Turborepo, "turborepo"),
            (ProjectType::Terraform, "terraform"),
            (ProjectType::Cocoapods, "cocoapods"),
        ];
        for (project_type, key) in all {
            assert_eq!(key_of(&project_type), key);
            assert_eq!(canonical_key(key), Some(key));
            let view = project_view(&project_type, Path::new("/nonexistent-root"));
            assert!(!view.artifact_dirs().is_empty(), "{key} 应返回上游产物建议");
        }
    }
}
