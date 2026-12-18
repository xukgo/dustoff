//! 九字段 JSONL 及只读查询。先完成整份持锁读取，再交付查询结果。
use crate::{display::escape_control, platform::checked_file, report::fmt_bytes};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::fs::TryLockError;
use std::io::{self, BufRead, BufReader, Write};
use std::path::Path;

pub mod audit;

const GAP: &str = "[measurement_incomplete]";

fn fmt_idle(seconds: u64) -> String {
    let days = seconds / 86_400;
    let hours = (seconds % 86_400) / 3_600;
    let minutes = (seconds % 3_600) / 60;
    let seconds = seconds % 60;
    let mut parts = Vec::with_capacity(4);
    if days > 0 {
        parts.push(format!("{days}d"));
    }
    if hours > 0 {
        parts.push(format!("{hours}h"));
    }
    if minutes > 0 {
        parts.push(format!("{minutes}m"));
    }
    if seconds > 0 || parts.is_empty() {
        parts.push(format!("{seconds}s"));
    }
    parts.join(" ")
}

#[derive(Debug, Serialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Deleted,
    Cleaned,
    Partial,
    Failed,
    Unknown,
    SkippedLocked,
}
impl TryFrom<String> for Status {
    type Error = String;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        match value.as_str() {
            "deleted" => Ok(Self::Deleted),
            "cleaned" => Ok(Self::Cleaned),
            "partial" => Ok(Self::Partial),
            "failed" => Ok(Self::Failed),
            "unknown" => Ok(Self::Unknown),
            "skipped_locked" => Ok(Self::SkippedLocked),
            _ => Err(format!("未知历史状态 {value:?}")),
        }
    }
}
impl<'de> Deserialize<'de> for Status {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        String::deserialize(deserializer)
            .and_then(|value| Self::try_from(value).map_err(serde::de::Error::custom))
    }
}

#[derive(Debug, Serialize, Clone, Copy)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    Kondo,
    Custom,
}
impl TryFrom<String> for Source {
    type Error = String;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        match value.as_str() {
            "kondo" => Ok(Self::Kondo),
            "custom" => Ok(Self::Custom),
            _ => Err(format!("未知历史来源 {value:?}")),
        }
    }
}
impl<'de> Deserialize<'de> for Source {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        String::deserialize(deserializer)
            .and_then(|value| Self::try_from(value).map_err(serde::de::Error::custom))
    }
}

// 显式反序列化使 error 必须出现，同时允许 JSON null。
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Record {
    timestamp: String,
    project_root: String,
    artifact_path: String,
    project_type: String,
    source: Source,
    reclaimed_bytes: u64,
    idle_seconds: u64,
    status: Status,
    #[serde(deserialize_with = "Option::deserialize")]
    error: Option<String>,
}
impl Record {
    fn valid(&self) -> bool {
        !self.project_root.is_empty()
            && !self.artifact_path.is_empty()
            && !self.project_type.is_empty()
            && !self.project_root.contains('\0')
            && !self.artifact_path.contains('\0')
            && !self.project_type.contains('\0')
            && valid_timestamp(&self.timestamp)
            && (!matches!(self.status, Status::Failed | Status::SkippedLocked)
                || self.reclaimed_bytes == 0)
            && (!matches!(
                self.status,
                Status::Unknown | Status::Failed | Status::Partial
            ) || self.error.as_deref().is_some_and(has_reason))
            && self.error.as_deref().is_none_or(valid_error)
    }
    fn decode(line: &[u8]) -> Option<Self> {
        if line.trim_ascii_start().first() != Some(&b'{') {
            return None;
        }
        serde_json::from_slice::<Self>(line)
            .ok()
            .filter(Self::valid)
    }
}

fn valid_timestamp(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.len() < 20 || bytes.last() != Some(&b'Z') {
        return false;
    }
    if bytes[4] != b'-'
        || bytes[7] != b'-'
        || bytes[10] != b'T'
        || bytes[13] != b':'
        || bytes[16] != b':'
    {
        return false;
    }
    if !bytes[..19]
        .iter()
        .enumerate()
        .all(|(index, byte)| matches!(index, 4 | 7 | 10 | 13 | 16) || byte.is_ascii_digit())
    {
        return false;
    }
    if bytes.len() > 20
        && (bytes[19] != b'.'
            || bytes.len() == 21
            || !bytes[20..bytes.len() - 1].iter().all(u8::is_ascii_digit))
    {
        return false;
    }
    let number = |range: std::ops::Range<usize>| value[range].parse::<u32>().ok();
    let (Some(year), Some(month), Some(day), Some(hour), Some(minute), Some(second)) = (
        number(0..4),
        number(5..7),
        number(8..10),
        number(11..13),
        number(14..16),
        number(17..19),
    ) else {
        return false;
    };
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let month_days = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return false,
    };
    if day == 0 || day > month_days || hour > 23 || minute > 59 || second > 59 {
        return false;
    }
    humantime::parse_rfc3339(value).is_ok()
}

fn has_reason(error: &str) -> bool {
    let reason = if let Some(rest) = error.strip_prefix(GAP) {
        let Some(rest) = rest.strip_prefix(' ') else {
            return false;
        };
        let reason = rest.strip_prefix("[error] ").unwrap_or(rest);
        if reason.starts_with(GAP) && reason == rest {
            return false;
        }
        reason
    } else {
        error.strip_prefix("[error] ").unwrap_or(error)
    };
    !reason.trim().is_empty()
}

fn valid_error(error: &str) -> bool {
    let Some(rest) = error.strip_prefix(GAP) else {
        return true;
    };
    rest.is_empty() || (rest.starts_with(' ') && has_reason(&rest[1..]))
}

#[derive(Default, Serialize)]
struct Summary {
    total_records: u64,
    attempts: u64,
    succeeded: u64,
    partial: u64,
    failed: u64,
    unknown: u64,
    skipped_locked: u64,
    reclaimed_bytes: u128,
}
impl Summary {
    fn add(&mut self, r: &Record) {
        self.total_records += 1;
        match r.status {
            Status::Deleted | Status::Cleaned => self.succeeded += 1,
            Status::Failed => self.failed += 1,
            Status::Partial => self.partial += 1,
            Status::Unknown => self.unknown += 1,
            Status::SkippedLocked => self.skipped_locked += 1,
        }
        self.attempts = self.total_records - self.skipped_locked;
        self.reclaimed_bytes += u128::from(r.reclaimed_bytes);
    }
}

#[derive(Default, Serialize)]
pub struct Query {
    history_file_missing: bool,
    incomplete: bool,
    records: VecDeque<Record>,
    summary: Summary,
    #[serde(skip)]
    pub damaged: u64,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("历史文件正忙，请稍后重试")]
    Busy,
    #[error("历史文件操作失败: {0}")]
    Io(#[from] io::Error),
}
impl From<TryLockError> for Error {
    fn from(err: TryLockError) -> Self {
        match err {
            TryLockError::WouldBlock => Self::Busy,
            TryLockError::Error(e) => Self::Io(e),
        }
    }
}

pub fn query(path: &Path, limit: usize) -> Result<Query, Error> {
    let Some(file) = checked_file::reader(path)? else {
        return Ok(Query {
            history_file_missing: true,
            incomplete: true,
            ..Query::default()
        });
    };
    file.try_lock_shared()?;
    checked_file::verify(path, &file, false)?;
    let length = file.metadata()?.len();
    let result = read(BufReader::new(&file), limit)?;
    if file.metadata()?.len() != length {
        return Err(io::Error::other("读取过程中历史长度发生变化").into());
    }
    checked_file::verify(path, &file, false)?;
    Ok(result)
}
fn read(reader: impl BufRead, limit: usize) -> io::Result<Query> {
    let mut result = Query::default();
    for bytes in reader.split(b'\n') {
        let Some(record) = Record::decode(&bytes?) else {
            result.incomplete = true;
            result.damaged += 1;
            continue;
        };
        result.incomplete |= record.status == Status::Unknown
            || record.error.as_deref().is_some_and(|s| s.starts_with(GAP));
        result.summary.add(&record);
        if limit > 0 {
            if result.records.len() == limit {
                result.records.pop_front();
            }
            result.records.push_back(record);
        }
    }
    Ok(result)
}
impl Query {
    pub fn output(&self, mut out: impl Write, json: bool) -> io::Result<()> {
        if json {
            serde_json::to_writer(&mut out, self)?;
            writeln!(out)?;
            return out.flush();
        }
        if self.history_file_missing {
            writeln!(out, "未找到历史文件，当前无可查询记录")?;
        }
        for r in &self.records {
            writeln!(
                out,
                "{} {} {} {} {} → {}  闲置 {}  释放 {}  {}",
                r.timestamp,
                serde_json::to_string(&r.status)?,
                serde_json::to_string(&r.source)?,
                escape_control(&r.project_type),
                escape_control(&r.project_root),
                escape_control(&r.artifact_path),
                fmt_idle(r.idle_seconds),
                fmt_bytes(r.reclaimed_bytes),
                escape_control(r.error.as_deref().unwrap_or(""))
            )?;
        }
        let s = &self.summary;
        if self.incomplete && !self.history_file_missing {
            writeln!(out, "统计不完整，累计释放量仅为已确认下界。")?;
        }
        let size = u64::try_from(s.reclaimed_bytes)
            .map(fmt_bytes)
            .unwrap_or_else(|_| format!("{} B", s.reclaimed_bytes));
        writeln!(
            out,
            "有效记录 {} | 清理尝试 {} | 成功 {} | 部分清理 {} | 失败 {} | 结果未知 {} | 锁拦截 {} | 累计释放 {}",
            s.total_records,
            s.attempts,
            s.succeeded,
            s.partial,
            s.failed,
            s.unknown,
            s.skipped_locked,
            size
        )?;
        out.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    #[test]
    fn text_output_humanizes_idle_time_and_reclaimed_bytes_without_changing_json() {
        let record = Record {
            timestamp: "2026-12-18T07:15:57Z".into(),
            project_root: "/workspace/project".into(),
            artifact_path: "/workspace/project/build".into(),
            project_type: "Cargo".into(),
            source: Source::Kondo,
            reclaimed_bytes: 2_087,
            idle_seconds: 6_298_171,
            status: Status::Deleted,
            error: None,
        };
        let mut query = Query::default();
        query.summary.add(&record);
        query.records.push_back(record);

        let mut text = Vec::new();
        query.output(&mut text, false).unwrap_or_default();
        let text = String::from_utf8(text).unwrap_or_default();
        assert!(
            text.contains("闲置 72d 21h 29m 31s  释放 2.04 KiB"),
            "{text}"
        );

        let mut json = Vec::new();
        query.output(&mut json, true).unwrap_or_default();
        let json: serde_json::Value = serde_json::from_slice(&json).unwrap_or_default();
        assert_eq!(json["records"][0]["idle_seconds"], 6_298_171);
        assert_eq!(json["records"][0]["reclaimed_bytes"], 2_087);
    }

    #[test]
    fn read_error_after_good_record_is_not_a_partial_summary() {
        struct Broken;
        impl Read for Broken {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                Err(io::Error::other("read failed"))
            }
        }
        let line=br#"{"timestamp":"2026-12-17T01:00:00Z","project_root":"/root","artifact_path":"/root/t","source":"kondo","project_type":"Cargo","status":"partial","idle_seconds":9,"reclaimed_bytes":10,"error":"[measurement_incomplete] read failure"}
"#;
        assert!(Record::decode(line).is_some());
        let result = read(BufReader::new(line.as_slice().chain(Broken)), 1);
        assert!(matches!(result,Err(e) if e.to_string()=="read failed"));
    }

    #[test]
    fn strict_record_shape_and_reason_rules() {
        let valid = br#"{"timestamp":"2024-02-29T01:02:03.123Z","project_root":"/root","artifact_path":"/root/t","source":"kondo","project_type":"Cargo","status":"partial","idle_seconds":9,"reclaimed_bytes":10,"error":"reason"}"#;
        assert!(Record::decode(valid).is_some());
        let cases: &[(&[u8], bool)] = &[
            (br#"{"timestamp":"2026-12-17T01:00:00Z","project_root":"/root","artifact_path":"/root/t","source":"kondo","project_type":"Cargo","status":{"deleted":null},"idle_seconds":9,"reclaimed_bytes":10,"error":"reason"}"#, false),
            (br#"{"timestamp":"2026-12-17T01:00:00Z","project_root":"/root","artifact_path":"/root/t","source":{"custom":null},"project_type":"Cargo","status":"deleted","idle_seconds":9,"reclaimed_bytes":10,"error":null}"#, false),
            (br#"{"timestamp":"2026-12-17T01:00:00.Z","project_root":"/root","artifact_path":"/root/t","source":"kondo","project_type":"Cargo","status":"deleted","idle_seconds":9,"reclaimed_bytes":10,"error":null}"#, false),
            (br#"{"timestamp":"2026-02-29T01:00:00Z","project_root":"/root","artifact_path":"/root/t","source":"kondo","project_type":"Cargo","status":"deleted","idle_seconds":9,"reclaimed_bytes":10,"error":null}"#, false),
            (br#"{"timestamp":"2026-12-17T01:00:00Z","project_root":"/root","artifact_path":"/root/\u0000t","source":"kondo","project_type":"Cargo","status":"deleted","idle_seconds":9,"reclaimed_bytes":10,"error":null}"#, false),
            (br#"{"timestamp":"2026-12-17T01:00:00Z","project_root":"/root","artifact_path":"/root/t","source":"kondo","project_type":"Cargo","status":"partial","idle_seconds":9,"reclaimed_bytes":10,"error":null}"#, false),
            (br#"{"timestamp":"2026-12-17T01:00:00Z","project_root":"/root","artifact_path":"/root/t","source":"kondo","project_type":"Cargo","status":"failed","idle_seconds":9,"reclaimed_bytes":0,"error":null}"#, false),
            (br#"{"timestamp":"2026-12-17T01:00:00Z","project_root":"/root","artifact_path":"/root/t","source":"kondo","project_type":"Cargo","status":"unknown","idle_seconds":9,"reclaimed_bytes":10,"error":"[measurement_incomplete]"}"#, false),
            (br#"{"timestamp":"2026-12-17T01:00:00Z","project_root":"/root","artifact_path":"/root/t","source":"kondo","project_type":"Cargo","status":"failed","idle_seconds":9,"reclaimed_bytes":0,"error":"[measurement_incomplete]"}"#, false),
            (br#"{"timestamp":"2026-12-17T01:00:00Z","project_root":"/root","artifact_path":"/root/t","source":"kondo","project_type":"Cargo","status":"unknown","idle_seconds":9,"reclaimed_bytes":10,"error":"[measurement_incomplete] cause"}"#, true),
            (br#"{"timestamp":"2026-12-17T01:00:00Z","project_root":"/root","artifact_path":"/root/t","source":"kondo","project_type":"Cargo","status":"cleaned","idle_seconds":9,"reclaimed_bytes":10,"error":"[measurement_incomplete]"}"#, true),
            (br#"{"timestamp":"2026-12-17T01:00:00Z","project_root":"/root","artifact_path":"/root/t","source":"kondo","project_type":"Cargo","status":"cleaned","idle_seconds":9,"reclaimed_bytes":10,"error":"[measurement_incomplete]x"}"#, false),
        ];
        for (line, accepted) in cases {
            assert_eq!(
                Record::decode(line).is_some(),
                *accepted,
                "{}",
                String::from_utf8_lossy(line)
            );
        }

        let baseline: serde_json::Value =
            serde_json::from_slice(valid).unwrap_or(serde_json::Value::Null);
        let mut value = baseline.clone();
        for field in ["project_root", "artifact_path", "project_type"] {
            value[field] = serde_json::Value::String("contains\0nul".into());
            let encoded = serde_json::to_vec(&value).unwrap_or_default();
            assert!(Record::decode(&encoded).is_none(), "field {field}");
            value = baseline.clone();
        }
        let mut duplicate = String::from_utf8_lossy(valid).into_owned();
        duplicate.pop();
        duplicate.push_str(",\"status\":\"failed\"}");
        assert!(Record::decode(duplicate.as_bytes()).is_none());
    }
}
