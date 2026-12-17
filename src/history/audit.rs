//! 历史排他锁、尾行检查和逐条确认。仅接受已形成的结果，不提供执行能力。
use super::{Error, GAP, Record, Source, Status};
use crate::platform::{checked_file, read_exact_at};
use std::fs::File;
use std::io::{self, Write};
use std::path::Path;
use std::time::{Duration, SystemTime};

pub struct Subject<'a> {
    pub project_root: &'a str,
    pub artifact_path: &'a str,
    pub project_type: &'a str,
    pub source: Source,
    pub idle: Duration,
}
#[derive(Debug, Clone)]
pub struct Outcome {
    pub status: Status,
    pub reclaimed_bytes: u64,
    pub error: Option<String>,
    pub measurement_incomplete: bool,
}
impl Subject<'_> {
    pub fn finish(&self, outcome: Outcome) -> Record {
        let error = match (outcome.measurement_incomplete, outcome.error) {
            (true, Some(e)) if e.starts_with(GAP) => Some(format!("{GAP} [error] {e}")),
            (true, Some(e)) => Some(format!("{GAP} {e}")),
            (true, None) => Some(GAP.to_owned()),
            (false, Some(e)) if e.starts_with(GAP) => Some(format!("[error] {e}")),
            (false, error) => error,
        };
        Record {
            timestamp: humantime::format_rfc3339_seconds(SystemTime::now()).to_string(),
            project_root: self.project_root.into(),
            artifact_path: self.artifact_path.into(),
            project_type: self.project_type.into(),
            source: self.source,
            idle_seconds: self.idle.as_secs(),
            status: outcome.status,
            reclaimed_bytes: outcome.reclaimed_bytes,
            error,
        }
    }
}

pub struct Journal<'a> {
    path: &'a Path,
    file: File,
    length: u64,
    needs_boundary: bool,
    tail: Vec<u8>,
    stopped: bool,
}
impl<'a> Journal<'a> {
    pub fn open(path: &'a Path) -> Result<Self, Error> {
        let file = checked_file::writer(path, true, true)?;
        file.try_lock()?;
        checked_file::verify(path, &file, true)?;
        let length = file.metadata()?.len();
        let (needs_boundary, tail) = tail(&file, length)?;
        Ok(Self {
            path,
            file,
            length,
            needs_boundary,
            tail,
            stopped: false,
        })
    }
    pub fn check(&self) -> io::Result<()> {
        if self.stopped {
            return Err(io::Error::other("审计已停止，禁止重发"));
        }
        check(
            self.path,
            &self.file,
            self.length,
            self.needs_boundary,
            &self.tail,
        )
    }
    pub fn append(&mut self, record: &Record) -> io::Result<()> {
        if self.stopped {
            return Err(io::Error::other("审计已停止，禁止重发"));
        }
        self.stopped = true;
        if !record.valid() {
            return Err(io::Error::other("审计记录无效"));
        }
        let mut bytes = Vec::new();
        if self.needs_boundary {
            bytes.push(b'\n');
        }
        serde_json::to_writer(&mut bytes, record)?;
        bytes.push(b'\n');
        let mut length = self.length;
        let mut accepted = 0;
        send(&bytes, |rest| {
            let (expected_boundary, expected_tail) =
                expected_state(self.needs_boundary, &self.tail, &bytes[..accepted]);
            check(
                self.path,
                &self.file,
                length,
                expected_boundary,
                &expected_tail,
            )?;
            let n = self.file.write(rest)?;
            length += n as u64;
            accepted += n;
            Ok(n)
        })?;
        self.file.flush()?;
        let (expected_boundary, expected_tail) =
            expected_state(self.needs_boundary, &self.tail, &bytes);
        check(
            self.path,
            &self.file,
            length,
            expected_boundary,
            &expected_tail,
        )?;
        self.length = length;
        self.needs_boundary = expected_boundary;
        self.tail = expected_tail;
        self.stopped = false;
        Ok(())
    }
}
fn check(
    path: &Path,
    file: &File,
    length: u64,
    needs_boundary: bool,
    expected_tail: &[u8],
) -> io::Result<()> {
    checked_file::verify(path, file, true)?;
    if file.metadata()?.len() != length {
        return Err(io::Error::other("历史长度在持锁期间变化"));
    }
    let (actual_boundary, actual_tail) = raw_tail(file, length)?;
    if actual_boundary != needs_boundary || actual_tail != expected_tail {
        return Err(io::Error::other(format!(
            "历史尾行在持锁期间变化（行界 {needs_boundary}/{actual_boundary}，长度 {}/{})",
            expected_tail.len(),
            actual_tail.len()
        )));
    }
    Ok(())
}

fn expected_state(needs_boundary: bool, old_tail: &[u8], appended: &[u8]) -> (bool, Vec<u8>) {
    if appended.is_empty() {
        return (needs_boundary, old_tail.to_vec());
    }
    let mut combined = Vec::with_capacity(old_tail.len() + appended.len());
    combined.extend_from_slice(old_tail);
    if !needs_boundary {
        combined.push(b'\n');
    }
    combined.extend_from_slice(appended);
    let needs_boundary = combined.last() != Some(&b'\n');
    let end = if needs_boundary {
        combined.len()
    } else {
        combined.len() - 1
    };
    let start = combined[..end]
        .iter()
        .rposition(|byte| *byte == b'\n')
        .map_or(0, |index| index + 1);
    (needs_boundary, combined[start..end].to_vec())
}
// 已知短写只继续剩余字节，其他错误一律交回编排。
fn send(mut bytes: &[u8], mut write: impl FnMut(&[u8]) -> io::Result<usize>) -> io::Result<()> {
    while !bytes.is_empty() {
        let n = write(bytes)?;
        if n == 0 {
            return Err(io::ErrorKind::WriteZero.into());
        }
        bytes = &bytes[n..];
    }
    Ok(())
}
// 从末尾分块寻找最后一条物理记录，已换行的坏尾行也不得接续。
fn tail(file: &File, length: u64) -> io::Result<(bool, Vec<u8>)> {
    if length == 0 {
        return Ok((false, Vec::new()));
    }
    let (needs_boundary, record) = raw_tail(file, length)?;
    if Record::decode(&record).is_none() {
        return Err(io::Error::other("历史尾行损坏，保留原文并停止追加"));
    }
    Ok((needs_boundary, record))
}

fn raw_tail(file: &File, length: u64) -> io::Result<(bool, Vec<u8>)> {
    if length == 0 {
        return Ok((false, Vec::new()));
    }
    let mut last = [0];
    read_exact_at(file, &mut last, length - 1)?;
    let needs_boundary = last[0] != b'\n';
    let end = if needs_boundary { length } else { length - 1 };
    let mut start = 0;
    let mut pos = end;
    let mut block = [0; 8192];
    while pos > 0 {
        let n = pos.min(block.len() as u64) as usize;
        pos -= n as u64;
        read_exact_at(file, &mut block[..n], pos)?;
        if let Some(index) = block[..n].iter().rposition(|byte| *byte == b'\n') {
            start = pos + index as u64 + 1;
            break;
        }
    }
    let size = usize::try_from(end - start).map_err(io::Error::other)?;
    let mut record = vec![0; size];
    read_exact_at(file, &mut record, start)?;
    Ok((needs_boundary, record))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::query;
    use std::fs;
    type Result = std::result::Result<(), Box<dyn std::error::Error>>;
    fn sample(error: Option<String>, gap: bool) -> Record {
        Subject {
            project_root: "/项目",
            artifact_path: "/项目/\"a\\b",
            project_type: "rule",
            idle: Duration::from_millis(1999),
            source: Source::Custom,
        }
        .finish(Outcome {
            status: Status::Cleaned,
            reclaimed_bytes: 42,
            error,
            measurement_incomplete: gap,
        })
    }
    #[test]
    fn tail_is_checked_read_only_and_separated_only_on_append() -> Result {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("h");
        let first = sample(Some("x".repeat(18000)), false);
        let mut data = serde_json::to_vec(&first)?;
        fs::write(&path, &data)?;
        drop(Journal::open(&path)?);
        assert_eq!(fs::read(&path)?, data);
        let mut log = Journal::open(&path)?;
        assert!(matches!(query(&path, 1), Err(Error::Busy)));
        log.append(&sample(Some(GAP.into()), false))?;
        log.append(&sample(None, true))?;
        drop(log);
        let result = query(&path, 3)?;
        assert_eq!(result.summary.total_records, 3);
        assert_eq!(result.damaged, 0);
        assert_eq!(
            result.records[1].error.as_deref(),
            Some("[error] [measurement_incomplete]")
        );
        assert_eq!(result.records[2].error.as_deref(), Some(GAP));
        assert_eq!(result.records[0].idle_seconds, 1);
        assert_eq!(
            serde_json::to_value(&result.records[2])?
                .as_object()
                .map(|o| o.len()),
            Some(9)
        );
        data.extend_from_slice(b"\n{");
        for end in [b"".as_slice(), b"\n"] {
            data.extend_from_slice(end);
            fs::write(&path, &data)?;
            assert!(Journal::open(&path).is_err());
            assert_eq!(fs::read(&path)?, data);
        }
        Ok(())
    }

    #[test]
    fn equal_length_tail_change_is_rejected_before_append() -> Result {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("h");
        let previous = sample(None, false);
        let mut original = serde_json::to_vec(&previous)?;
        original.push(b'\n');
        fs::write(&path, &original)?;
        let mut log = Journal::open(&path)?;
        let mut changed = original.clone();
        *changed.last_mut().ok_or("empty fixture")? = b' ';
        #[cfg(unix)]
        {
            fs::write(&path, &changed)?;
            assert!(log.check().is_err());
            assert!(log.append(&sample(None, false)).is_err());
            drop(log);
            assert_eq!(fs::read(&path)?, changed);
        }
        #[cfg(windows)]
        {
            use std::fs::OpenOptions;
            // Windows 强制文件锁阻止外部句柄原地覆盖；同时在持锁句柄上核验行界/尾行不匹配时立即停止。
            let mut external = OpenOptions::new().write(true).open(&path)?;
            assert!(matches!(
                external.write_all(&changed),
                Err(ref e) if e.raw_os_error() == Some(33)
            ));
            drop(external);
            log.needs_boundary = true;
            assert!(log.check().is_err());
            assert!(log.append(&sample(None, false)).is_err());
            drop(log);
            assert_eq!(fs::read(&path)?, original);
        }
        Ok(())
    }
    #[test]
    fn linked_or_replaced_history_gets_no_append() -> Result {
        let tmp = tempfile::tempdir()?;
        let p = tmp.path().join("h");
        let mut log = Journal::open(&p)?;
        let old = tmp.path().join("old");
        fs::rename(&p, &old)?;
        fs::write(&p, "replacement")?;
        assert!(log.check().is_err());
        assert!(log.append(&sample(None, false)).is_err());
        drop(log);
        assert_eq!(fs::read(&p)?, b"replacement");
        assert_eq!(fs::read(&old)?, b"");
        let mut log = Journal::open(&old)?;
        fs::hard_link(&old, tmp.path().join("other"))?;
        assert!(log.append(&sample(None, false)).is_err());
        drop(log);
        assert!(Journal::open(&old).is_err());
        assert_eq!(fs::read(old)?, b"");
        Ok(())
    }
    #[test]
    fn short_writes_advance_and_uncertain_writes_never_restart() -> Result {
        let mut actual = Vec::new();
        send(b"hello\n", |buf| {
            let n = buf.len().min(2);
            actual.extend_from_slice(&buf[..n]);
            Ok(n)
        })?;
        assert_eq!(actual, b"hello\n");
        for fail in [false, true] {
            let mut count = 0;
            let r = send(b"hello\n", |buf| {
                count += 1;
                if count == 1 {
                    return Ok(2);
                }
                assert_eq!(buf, b"llo\n");
                if fail {
                    Err(io::Error::other("uncertain"))
                } else {
                    Ok(0)
                }
            });
            assert!(r.is_err());
            assert_eq!(count, 2);
        }
        Ok(())
    }
    #[test]
    fn invalid_tail_and_invalid_outcomes_are_rejected_without_writing() -> Result {
        let tmp = tempfile::tempdir()?;
        let p = tmp.path().join("bad-tail.jsonl");
        let bad_tail = br#"{"timestamp":"2026-12-17T01:00:00Z","project_root":"/a","artifact_path":"/a/t","project_type":"Cargo","source":"kondo","reclaimed_bytes":500,"idle_seconds":600,"status":{"deleted":null},"error":null}
"#;
        fs::write(&p, bad_tail)?;
        assert!(Journal::open(&p).is_err());
        assert_eq!(fs::read(&p)?, bad_tail);

        let subject = Subject {
            project_root: "/a",
            artifact_path: "/a/t",
            project_type: "Cargo",
            source: Source::Kondo,
            idle: Duration::from_secs(600),
        };
        let invalid = [
            Outcome {
                status: Status::Unknown,
                reclaimed_bytes: 0,
                error: None,
                measurement_incomplete: true,
            },
            Outcome {
                status: Status::Failed,
                reclaimed_bytes: 0,
                error: None,
                measurement_incomplete: false,
            },
            Outcome {
                status: Status::Partial,
                reclaimed_bytes: 10,
                error: None,
                measurement_incomplete: false,
            },
            Outcome {
                status: Status::Failed,
                reclaimed_bytes: 10,
                error: Some("detail".into()),
                measurement_incomplete: false,
            },
        ];
        for (idx, outcome) in invalid.into_iter().enumerate() {
            let hp = tmp.path().join(format!("reject-{idx}.jsonl"));
            let mut log = Journal::open(&hp)?;
            let record = subject.finish(outcome);
            assert!(log.append(&record).is_err());
            assert!(log.check().is_err());
            drop(log);
            assert_eq!(fs::read(&hp)?, b"");
        }
        Ok(())
    }
}
