//! 两平台均启动独立 CLI，配置、数据目录和所有测试文件只在沙箱中。
use serde_json::{Value, json};
use std::fs::{self, File};
use std::process::{Command, Output};

type Result = std::result::Result<(), Box<dyn std::error::Error>>;
struct Env(tempfile::TempDir);
impl Env {
    fn new() -> std::io::Result<Self> {
        Ok(Self(tempfile::tempdir()?))
    }
    fn run(&self, args: &[&str], code: i32) -> std::io::Result<Output> {
        let root = self.0.path();
        let out = Command::new(env!("CARGO_BIN_EXE_dustoff"))
            .current_dir(root)
            .env("HOME", root)
            .env("USERPROFILE", root)
            .env("XDG_CONFIG_HOME", root.join("conf"))
            .env("APPDATA", root.join("conf"))
            .env("LOCALAPPDATA", root.join("data"))
            .args(args)
            .output()?;
        assert_eq!(out.status.code(), Some(code), "{args:?} {out:?}");
        Ok(out)
    }
    fn config(&self) -> std::io::Result<()> {
        fs::write(
            self.0.path().join("cfg"),
            "scan_roots=['~/projects']\n[logging]\nhistory_file='~/data/h.jsonl'\n",
        )
    }
}
fn record(status: &str, n: u64) -> Value {
    json!({
        "timestamp":"2026-12-17T00:00:00Z",
        "project_root":"/中文",
        "artifact_path":"/中文/\"a\\b",
        "project_type":"old-rule",
        "source":"custom",
        "idle_seconds":n,
        "reclaimed_bytes":if matches!(status,"failed"|"skipped_locked"){0}else{10},
        "status":status,
        "error":if matches!(status,"unknown"|"failed"|"partial"){Some("reason")}else{None}
    })
}
#[test]
fn init_is_empty_by_default_and_force_preserves_the_file_identity() -> Result {
    let env = Env::new()?;
    let root = env.0.path();
    env.run(&["init"], 0)?;
    let cfg = root.join("conf/dustoff/config.toml");
    let template = fs::read_to_string(&cfg)?;
    for s in [
        "scan_roots = []",
        "永久删除",
        "普通相对路径",
        "另一设备",
        "dustoff run --dry-run",
        ".noclean",
    ] {
        assert!(template.contains(s), "{template}");
    }
    let parsed: toml::Value = toml::from_str(&template)?;
    assert!(parsed.get("type_overrides").is_none() && parsed.get("custom_rules").is_none());
    assert!(String::from_utf8(env.run(&["run", "--dry-run"], 1)?.stderr)?.contains("scan_roots"));
    fs::write(&cfg, "bad TOML")?;
    env.run(&["init"], 1)?;
    assert_eq!(fs::read(&cfg)?, b"bad TOML");
    let mut handle = File::open(&cfg)?;
    env.run(&["init", "--force"], 0)?;
    assert_eq!(std::io::read_to_string(&mut handle)?, template);
    drop(handle);
    fs::hard_link(&cfg, root.join("alias"))?;
    fs::write(&cfg, "keep")?;
    env.run(&["init", "--force"], 1)?;
    assert_eq!(fs::read(root.join("alias"))?, b"keep");
    env.run(&["init", "-c", "sub/cfg"], 0)?;
    fs::write(
        root.join("sub/cfg"),
        template.replace("scan_roots = []", "scan_roots = ['~/projects']"),
    )?;
    fs::create_dir_all(root.join("projects/out"))?;
    fs::write(root.join("projects/CMakeLists.txt"), "")?;
    assert!(
        String::from_utf8(env.run(&["-c", "sub/cfg", "run", "--dry-run"], 0)?.stdout)?
            .contains("候选 0 个")
    );
    Ok(())
}
#[test]
fn missing_empty_busy_and_shared_history_are_distinct() -> Result {
    let env = Env::new()?;
    env.config()?;
    let root = env.0.path();
    let path = root.join("data/h.jsonl");
    let args = ["-c", "cfg", "history", "--json"];
    let missing: Value = serde_json::from_slice(&env.run(&args, 0)?.stdout)?;
    assert_eq!(missing["history_file_missing"], true);
    assert_eq!(missing["incomplete"], true);
    assert!(
        String::from_utf8(env.run(&args[..3], 0)?.stdout)?
            .contains("未找到历史文件，当前无可查询记录")
    );
    assert!(!root.join("data").exists());
    fs::create_dir(root.join("data"))?;
    let file = File::create(&path)?;
    file.try_lock()?;
    let busy = env.run(&args, 1)?;
    assert!(busy.stdout.is_empty() && String::from_utf8(busy.stderr)?.contains("正忙"));
    file.unlock()?;
    drop(file);
    let file = File::open(&path)?;
    file.try_lock_shared()?;
    fs::hard_link(&path, root.join("alias"))?;
    let empty: Value = serde_json::from_slice(&env.run(&args, 0)?.stdout)?;
    file.unlock()?;
    drop(file);
    assert_eq!(empty["incomplete"], false);
    assert_eq!(empty["history_file_missing"], false);
    assert_eq!(empty["summary"], missing["summary"]);
    assert_eq!(fs::read(&path)?, b"");
    assert_eq!(fs::read_dir(root.join("data"))?.count(), 1);
    Ok(())
}
#[test]
fn full_summary_is_independent_of_limit_and_corruption() -> Result {
    let env = Env::new()?;
    env.config()?;
    let root = env.0.path();
    fs::create_dir(root.join("data"))?;
    let path = root.join("data/h.jsonl");
    let mut lines = Vec::new();
    for (status, count) in [
        ("deleted", 60),
        ("cleaned", 20),
        ("partial", 5),
        ("failed", 5),
        ("skipped_locked", 910),
    ] {
        for _ in 0..count {
            lines.push(record(status, lines.len() as u64).to_string());
        }
    }
    let data = lines.join("\n");
    fs::write(&path, &data)?;
    for (extra, n) in [
        (vec![], 20),
        (vec!["--limit", "1"], 1),
        (vec!["--all"], 1000),
        (vec!["--limit", "0"], 0),
    ] {
        let mut args = vec!["-c", "cfg", "history", "--json"];
        args.extend(extra);
        let result: Value = serde_json::from_slice(&env.run(&args, 0)?.stdout)?;
        assert_eq!(result["records"].as_array().map(Vec::len), Some(n));
        assert_eq!(
            result["summary"],
            json!({"total_records":1000,"attempts":90,"succeeded":80,"partial":5,"failed":5,"unknown":0,"skipped_locked":910,"reclaimed_bytes":850})
        );
        if n == 1 {
            assert_eq!(result["records"][0], record("skipped_locked", 999));
        }
        assert_eq!(result["incomplete"], false);
    }
    assert_eq!(fs::read_to_string(&path)?, data);
    let args = ["-c", "cfg", "history", "--limit", "1", "--json"];
    let mut gap = record("partial", 1);
    gap["error"] = json!("[measurement_incomplete] test");
    for first in [gap, record("unknown", 1)] {
        let data = format!("{first}\n{}\n", record("cleaned", 2));
        fs::write(&path, &data)?;
        let r: Value = serde_json::from_slice(&env.run(&args, 0)?.stdout)?;
        assert_eq!(r["incomplete"], true);
        assert_eq!(r["summary"]["reclaimed_bytes"], 20);
        assert!(String::from_utf8(env.run(&args[..5], 0)?.stdout)?.contains("下界"));
        let broken = format!("{{}}\n{data}{{");
        fs::write(&path, &broken)?;
        let out = env.run(&args, 2)?;
        assert!(!out.stderr.is_empty());
        let damaged: Value = serde_json::from_slice(&out.stdout)?;
        assert_eq!(damaged, r);
        assert_eq!(fs::read_to_string(&path)?, broken);
    }
    Ok(())
}
#[test]
fn redirected_parents_are_never_used_for_init_or_history() -> Result {
    let env = Env::new()?;
    env.config()?;
    let root = env.0.path();
    let dest = root.join("dest");
    fs::create_dir(&dest)?;
    #[cfg(unix)]
    std::os::unix::fs::symlink(&dest, root.join("data"))?;
    #[cfg(windows)]
    assert!(
        Command::new("cmd")
            .args(["/D", "/C", "mklink", "/J"])
            .arg(root.join("data"))
            .arg(&dest)
            .output()?
            .status
            .success()
    );
    env.run(&["-c", "data/new/cfg", "init", "--force"], 1)?;
    assert!(
        env.run(&["-c", "cfg", "history", "--json"], 1)?
            .stdout
            .is_empty()
    );
    assert_eq!(fs::read_dir(dest)?.count(), 0);
    Ok(())
}

#[test]
fn invalid_records_are_isolated_and_never_repaired() -> Result {
    let env = Env::new()?;
    env.config()?;
    let root = env.0.path();
    fs::create_dir(root.join("data"))?;
    let path = root.join("data/h.jsonl");
    let mut valid = record("deleted", 1);
    valid["project_type"] = json!("rule\nfake");
    let mut data = vec![0xff, b'\n'];
    for key in [
        "error",
        "timestamp",
        "source",
        "status",
        "idle_seconds",
        "reclaimed_bytes",
        "extra",
    ] {
        let mut row = valid.clone();
        match key {
            "error" => {
                row.as_object_mut().ok_or("object")?.remove(key);
            }
            "idle_seconds" | "reclaimed_bytes" => row[key] = json!(-1),
            _ => row[key] = json!("invalid"),
        }
        data.extend_from_slice(format!("{row}\n").as_bytes());
    }
    data.extend_from_slice(valid.to_string().as_bytes());
    fs::write(&path, &data)?;
    let args = ["-c", "cfg", "history", "--json"];
    let out = env.run(&args, 2)?;
    let result: Value = serde_json::from_slice(&out.stdout)?;
    assert_eq!(result["records"], json!([valid]));
    assert_eq!(result["summary"]["total_records"], 1);
    assert_eq!(result["incomplete"], true);
    let text = String::from_utf8(env.run(&args[..3], 2)?.stdout)?;
    assert!(text.contains("rule\\nfake") && !text.contains("rule\nfake"));
    assert_eq!(fs::read(path)?, data);
    Ok(())
}

#[test]
fn invalid_config_and_non_regular_files_are_not_missing_history() -> Result {
    let env = Env::new()?;
    let args = ["-c", "cfg", "history", "--json"];
    assert!(env.run(&args, 1)?.stdout.is_empty());
    fs::write(env.0.path().join("cfg"), "scan_roots=[]")?;
    assert!(env.run(&args, 1)?.stdout.is_empty());
    env.config()?;
    let path = env.0.path().join("data/h.jsonl");
    fs::create_dir_all(&path)?;
    assert!(env.run(&args, 1)?.stdout.is_empty());
    env.run(&["-c", "data/h.jsonl", "init", "--force"], 1)?;
    assert_eq!(fs::read_dir(path)?.count(), 0);
    Ok(())
}

#[cfg(unix)]
#[test]
fn leaf_links_preserve_target_and_broken_link_is_an_error() -> Result {
    let env = Env::new()?;
    env.config()?;
    let root = env.0.path();
    fs::create_dir(root.join("data"))?;
    std::os::unix::fs::symlink("original", root.join("data/h.jsonl"))?;
    for exists in [false, true] {
        if exists {
            fs::write(root.join("data/original"), "untouched")?;
        }
        assert!(
            env.run(&["-c", "cfg", "history", "--json"], 1)?
                .stdout
                .is_empty()
        );
        env.run(&["-c", "data/h.jsonl", "init", "--force"], 1)?;
        assert_eq!(root.join("data/original").exists(), exists);
    }
    assert_eq!(fs::read(root.join("data/original"))?, b"untouched");
    Ok(())
}
