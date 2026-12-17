//! 配置初始化与历史文件使用的路径检查。按分量检查父目录，不跟随重定向。
use super::{
    FileIdentity, identity_at, identity_of_file, link_count_of_file, open_no_follow,
    symlink_meta_opt, unrecognized_reparse,
};
use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::Path;

fn parents(path: &Path, create: bool) -> io::Result<bool> {
    if !path.is_absolute() || path.file_name().is_none() {
        return Err(io::Error::other("需要绝对文件路径"));
    }
    let mut dirs: Vec<_> = path.ancestors().skip(1).filter(|p| p.has_root()).collect();
    dirs.reverse();
    for dir in dirs {
        let meta = match symlink_meta_opt(dir)? {
            Some(meta) => meta,
            None if !create => return Ok(false),
            None => {
                if let Err(err) = fs::create_dir(dir)
                    && err.kind() != io::ErrorKind::AlreadyExists
                {
                    return Err(err);
                }
                fs::symlink_metadata(dir)?
            }
        };
        if !meta.is_dir() || meta.is_symlink() || unrecognized_reparse(&meta) {
            return Err(io::Error::other(format!(
                "父路径不是普通目录或存在链接、重解析点: {}",
                dir.display()
            )));
        }
    }
    Ok(true)
}

fn observe(path: &Path) -> io::Result<Option<FileIdentity>> {
    if !parents(path, false)? {
        return Ok(None);
    }
    match symlink_meta_opt(path)? {
        None => Ok(None),
        Some(m) if m.is_file() && !m.is_symlink() && !unrecognized_reparse(&m) => {
            identity_at(path).map(Some)
        }
        _ => Err(io::Error::other("路径不是普通文件或存在链接、重解析点")),
    }
}

pub fn verify(path: &Path, file: &File, writing: bool) -> io::Result<()> {
    let meta = file.metadata()?;
    if !meta.is_file()
        || unrecognized_reparse(&meta)
        || observe(path)? != Some(identity_of_file(file)?)
    {
        return Err(io::Error::other("路径与已打开文件身份不一致"));
    }
    if writing && link_count_of_file(file)? != 1 {
        return Err(io::Error::other("写入要求普通文件的硬链接数恰为 1"));
    }
    Ok(())
}

pub fn reader(path: &Path) -> io::Result<Option<File>> {
    let Some(id) = observe(path)? else {
        return Ok(None);
    };
    let mut options = OpenOptions::new();
    options.read(true);
    let file = open_no_follow(path, options)?;
    if identity_of_file(&file)? != id {
        return Err(io::Error::other("只读打开时文件已替换"));
    }
    Ok(Some(file))
}

/// 先观察再选择唯一打开方式。缺失时即使允许覆盖也只尝试独占新建。
pub fn writer(path: &Path, allow_existing: bool, append: bool) -> io::Result<File> {
    let initial = observe(path)?;
    if initial.is_some() && !allow_existing {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "配置文件已存在，请确认后使用 --force",
        ));
    }
    parents(path, true)?;
    open_writer(path, initial, append)
}

fn open_writer(path: &Path, initial: Option<FileIdentity>, append: bool) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options
        .read(append)
        .append(append)
        .write(!append)
        .create_new(initial.is_none());
    let file = open_no_follow(path, options)?;
    if let Some(id) = initial
        && identity_of_file(&file)? != id
    {
        return Err(io::Error::other("写入前文件被替换"));
    }
    verify(path, &file, true)?;
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exclusive_creation_and_recheck_preserve_racing_files() -> io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("cfg");
        let before = observe(&path)?;
        fs::write(&path, b"winner")?;
        assert!(open_writer(&path, before, false).is_err());
        let file = writer(&path, true, false)?;
        let old = tmp.path().join("old");
        fs::rename(&path, &old)?;
        fs::write(&path, b"new")?;
        assert!(verify(&path, &file, true).is_err());
        assert_eq!(fs::read(old)?, b"winner");
        assert_eq!(fs::read(path)?, b"new");
        Ok(())
    }
}
