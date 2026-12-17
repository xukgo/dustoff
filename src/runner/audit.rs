//! 审计轮次的资源与顺序。
use crate::config::{INSTANCE_LOCK_NAME, LOG_LOCK_NAME, Snapshot};
use crate::execute::{BeforeModifyStop, ExecOutcome};
use crate::history::{
    self, Status,
    audit::{Journal, Outcome, Subject},
};
use crate::lock::{self, Acquire, LockGuard};
use crate::runlog::RunLog;
use std::io;

#[derive(Debug, thiserror::Error)]
pub(crate) enum Error {
    #[error("{0}正忙，本轮跳过")]
    Busy(&'static str),
    #[error("运行文件冲突: {0}")]
    Conflict(String),
    #[error(transparent)]
    Lock(#[from] lock::LockError),
    #[error(transparent)]
    History(#[from] history::Error),
    #[error(transparent)]
    Log(#[from] crate::runlog::LogError),
    #[error("运行日志失效: {0}")]
    LogDegraded(String),
    #[error("修改前审计检查失败: {0}")]
    Before(#[from] io::Error),
    #[error("{path} 的结果 {status:?} 未能确认追加，存在审计缺口: {source}")]
    Gap {
        path: String,
        status: Status,
        source: io::Error,
    },
}

#[derive(Debug)]
pub(crate) enum CandidateStep {
    Skipped(String),
    FailedNoRecord(String),
    StoppedBeforeFirstModify(BeforeModifyStop),
    Recorded(Outcome),
}

// 字段按声明顺序释放。取得第三把锁之前不打开运行日志。
pub(crate) struct Round<'a> {
    log: RunLog,
    journal: Journal<'a>,
    _directory: LockGuard,
    _instance: LockGuard,
    stopped: bool,
}
impl<'a> Round<'a> {
    pub(crate) fn open(snap: &'a Snapshot) -> Result<Self, Error> {
        snap.check_run_file_conflicts().map_err(Error::Conflict)?;
        let Acquire::Held(instance) = lock::acquire_exclusive(&snap.data_dir, INSTANCE_LOCK_NAME)?
        else {
            return Err(Error::Busy("单实例锁"));
        };
        let Acquire::Held(directory) = lock::acquire_exclusive(&snap.log_dir, LOG_LOCK_NAME)?
        else {
            return Err(Error::Busy("日志目录锁"));
        };
        let journal = match Journal::open(&snap.history_path) {
            Err(history::Error::Busy) => return Err(Error::Busy("历史文件")),
            other => other?,
        };
        let log = RunLog::open(
            &snap.log_dir,
            snap.log_max_bytes,
            snap.log_max_files,
            &snap.reserved_non_log_files(),
        )?;
        Ok(Self {
            log,
            journal,
            _directory: directory,
            _instance: instance,
            stopped: false,
        })
    }

    pub(crate) fn log(&self) -> &RunLog {
        &self.log
    }

    /// 闭包只在开始事件和历史均已确认后调用。已发生的结果优先独立提交。
    #[cfg(test)]
    fn candidate(
        &mut self,
        subject: &Subject<'_>,
        finish: impl FnOnce() -> Outcome,
    ) -> Result<(), Error> {
        let mut owned = Subject {
            project_root: subject.project_root,
            artifact_path: subject.artifact_path,
            project_type: subject.project_type,
            source: subject.source,
            idle: subject.idle,
        };
        match self.run_candidate(&mut owned, |_| (ExecOutcome::Recorded(finish()), None))? {
            CandidateStep::Recorded(_)
            | CandidateStep::Skipped(_)
            | CandidateStep::FailedNoRecord(_)
            | CandidateStep::StoppedBeforeFirstModify(_) => Ok(()),
        }
    }

    pub(crate) fn run_candidate(
        &mut self,
        subject: &mut Subject<'_>,
        run: impl FnOnce(&dyn Fn() -> Result<(), String>) -> (ExecOutcome, Option<std::time::Duration>),
    ) -> Result<CandidateStep, Error> {
        self.begin()?;
        self.log
            .confirm_event(&format!("INFO 候选开始 {}", subject.artifact_path))?;
        self.journal.check()?;
        let log_ok = || self.log.failure().map_or(Ok(()), Err);
        let (outcome, final_idle) = run(&log_ok);
        if let Some(idle) = final_idle {
            subject.idle = idle;
        }
        match outcome {
            ExecOutcome::LogFailedBeforeStart(reason) => Err(Error::LogDegraded(reason)),
            ExecOutcome::SkippedBeforeStart(reason) => {
                self.stopped = false;
                Ok(CandidateStep::Skipped(reason))
            }
            ExecOutcome::FailedBeforeStart(reason) => {
                self.stopped = false;
                Ok(CandidateStep::FailedNoRecord(reason))
            }
            ExecOutcome::StoppedBeforeFirstModify(stop) => {
                self.stopped = false;
                Ok(CandidateStep::StoppedBeforeFirstModify(stop))
            }
            ExecOutcome::Recorded(outcome) => {
                self.commit(subject, outcome.clone())?;
                Ok(CandidateStep::Recorded(outcome))
            }
        }
    }

    pub(crate) fn locked(&mut self, subject: &Subject<'_>) -> Result<(), Error> {
        self.begin()?;
        self.commit(
            subject,
            Outcome {
                status: Status::SkippedLocked,
                reclaimed_bytes: 0,
                error: None,
                measurement_incomplete: false,
            },
        )
    }

    /// 汇总写入期间仍持有三把锁，返回后才释放。
    pub(crate) fn finish(mut self, summary: &str) -> Result<(), Error> {
        self.begin()?;
        self.log
            .confirm_event(&format!("INFO 轮末汇总 {summary}"))?;
        Ok(())
    }
    fn begin(&mut self) -> Result<(), Error> {
        if self.stopped {
            return Err(io::Error::other("上次操作未获确认，本轮已停止").into());
        }
        self.stopped = true;
        self.journal.check()?;
        Ok(())
    }
    fn commit(&mut self, subject: &Subject<'_>, result: Outcome) -> Result<(), Error> {
        let status = result.status;
        let record = subject.finish(result);
        let append = self.journal.append(&record);
        let level = match status {
            Status::SkippedLocked | Status::Partial => "WARN",
            Status::Unknown | Status::Failed => "ERROR",
            Status::Deleted | Status::Cleaned => "INFO",
        };
        let logged = self.log.confirm_event(&format!(
            "{level} 候选结果 {status:?} {}",
            subject.artifact_path
        ));
        if let Err(source) = append {
            if let Err(err) = logged {
                eprintln!("ERROR {}", crate::display::escape_control(&err.to_string()));
            }
            return Err(Error::Gap {
                path: subject.artifact_path.into(),
                status,
                source,
            });
        }
        logged?;
        self.stopped = false;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        config,
        history::{Source, query},
        runlog::LOG_FILE_NAME,
    };
    use std::{
        fs::{self, File},
        time::Duration,
    };
    type Test = Result<(), Box<dyn std::error::Error>>;
    fn setup() -> Result<(tempfile::TempDir, Snapshot), Box<dyn std::error::Error>> {
        let tmp = tempfile::tempdir()?;
        let base = tmp.path();
        let cfg = config::parse_snapshot(
            "scan_roots=['~/projects']\n[logging]\nlog_dir='~/logs'\nhistory_file='~/history'",
            base.join("cfg"),
            Some(base),
            base.join("data"),
        )?;
        Ok((tmp, cfg))
    }
    fn subject() -> Subject<'static> {
        Subject {
            project_root: "/a",
            artifact_path: "/a/target",
            source: Source::Kondo,
            project_type: "Cargo",
            idle: Duration::from_secs(600),
        }
    }
    fn result(status: Status) -> Outcome {
        Outcome {
            status,
            reclaimed_bytes: 0,
            error: Some("detail".into()),
            measurement_incomplete: false,
        }
    }
    #[test]
    fn separate_processes_share_only_the_history_lock() -> Test {
        // 子进程只尝试锁定父进程提供的现有历史，使用自己的另两把锁。
        let (sandbox, mut snap) = setup()?;
        if std::env::var_os("DUSTOFF_TEST_LOCKED_HISTORY").is_some() {
            snap.history_path = std::env::current_dir()?.join("history");
            assert!(snap.history_path.is_file());
            assert!(matches!(Round::open(&snap), Err(Error::Busy("历史文件"))));
            assert!(!snap.log_dir.join(LOG_FILE_NAME).exists());
            for path in [snap.instance_lock_path(), snap.log_lock_path()] {
                File::open(path)?.try_lock()?;
            }
            return Ok(());
        }
        let round = Round::open(&snap)?;
        let run_child = || -> Test {
            let child = std::process::Command::new(std::env::current_exe()?)
                .args([
                    "--exact",
                    "runner::audit::tests::separate_processes_share_only_the_history_lock",
                ])
                .current_dir(sandbox.path())
                .env("DUSTOFF_TEST_LOCKED_HISTORY", "1")
                .output()?;
            assert!(
                child.status.success()
                    && String::from_utf8_lossy(&child.stdout).contains("1 passed"),
                "{child:?}"
            );
            Ok(())
        };
        run_child()?;
        drop(round);
        let reader = File::open(&snap.history_path)?;
        reader.try_lock_shared()?;
        run_child()?;
        reader.unlock()?;
        drop(reader);
        Round::open(&snap)?.finish("0 条记录")?;
        assert_eq!(fs::metadata(&snap.history_path)?.len(), 0);
        Ok(())
    }
    #[test]
    fn third_lock_contention_releases_both_locks_without_logging() -> Test {
        let (_tmp, snap) = setup()?;
        fs::write(&snap.history_path, b"broken")?;
        let reader = File::open(&snap.history_path)?;
        reader.try_lock_shared()?;
        assert!(matches!(Round::open(&snap), Err(Error::Busy("历史文件"))));
        for path in [snap.instance_lock_path(), snap.log_lock_path()] {
            File::open(path)?.try_lock()?;
        }
        assert!(!snap.log_dir.join(LOG_FILE_NAME).exists());
        reader.unlock()?;
        drop(reader);
        assert!(matches!(Round::open(&snap), Err(Error::History(_))));
        assert_eq!(fs::read(&snap.history_path)?, b"broken");
        Ok(())
    }
    #[test]
    fn all_statuses_and_log_rotation_under_three_locks() -> Test {
        let (_tmp, mut snap) = setup()?;
        snap.log_max_bytes = 220;
        let mut round = Round::open(&snap)?;
        assert_eq!(fs::metadata(&snap.history_path)?.len(), 0);
        for p in [
            snap.instance_lock_path(),
            snap.log_lock_path(),
            snap.history_path.clone(),
        ] {
            assert!(matches!(
                File::open(p)?.try_lock_shared(),
                Err(fs::TryLockError::WouldBlock)
            ));
        }
        for status in [
            Status::Deleted,
            Status::Cleaned,
            Status::Partial,
            Status::Failed,
            Status::Unknown,
        ] {
            round.candidate(&subject(), || {
                let log = fs::read_to_string(snap.log_dir.join(LOG_FILE_NAME)).unwrap_or_default();
                assert!(log.contains("候选开始 /a/target"), "{log}");
                result(status)
            })?;
        }
        round.locked(&subject())?;
        round.finish("6 条记录")?;
        assert!(snap.log_dir.join("dustoff.log.1").exists());
        let output = query(&snap.history_path, 6)?;
        let mut bytes = Vec::new();
        output.output(&mut bytes, true)?;
        let json: serde_json::Value = serde_json::from_slice(&bytes)?;
        assert_eq!(
            json["summary"],
            serde_json::json!({"total_records":6,"attempts":5,"succeeded":2,"partial":1,"failed":1,"unknown":1,"skipped_locked":1,"reclaimed_bytes":0})
        );
        assert_eq!(json["incomplete"], true);
        Ok(())
    }
    #[test]
    fn lost_history_after_start_stops_even_if_caller_tries_again() -> Test {
        let (tmp, snap) = setup()?;
        let mut round = Round::open(&snap)?;
        let mut called = 0;
        let summary = round.candidate(&subject(), || {
            called += 1;
            assert!(fs::hard_link(&snap.history_path, tmp.path().join("alias")).is_ok());
            result(Status::Deleted)
        });
        assert!(matches!(summary, Err(Error::Gap { .. })));
        assert!(
            round
                .candidate(&subject(), || {
                    called += 1;
                    result(Status::Deleted)
                })
                .is_err()
        );
        assert_eq!(called, 1);
        assert_eq!(fs::metadata(&snap.history_path)?.len(), 0);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn candidate_append_rechecks_an_equal_length_changed_tail() -> Test {
        let (tmp, snap) = setup()?;
        let prior = Subject {
            project_root: "/prior",
            artifact_path: "/prior/target",
            source: Source::Kondo,
            project_type: "Cargo",
            idle: Duration::from_secs(10),
        }
        .finish(result(Status::Cleaned));
        let mut original = serde_json::to_vec(&prior)?;
        original.push(b'\n');
        fs::write(&snap.history_path, &original)?;
        let mut round = Round::open(&snap)?;
        let outcome = round.candidate(&subject(), || {
            let Ok(mut history) = fs::read(&snap.history_path) else {
                return Outcome {
                    status: Status::Failed,
                    reclaimed_bytes: 0,
                    error: Some("test could not read history".into()),
                    measurement_incomplete: false,
                };
            };
            assert!(!history.is_empty());
            let end = history.len() - 1;
            assert_eq!(history[end], b'\n');
            history[end] = b' ';
            if fs::write(&snap.history_path, &history).is_err() {
                return Outcome {
                    status: Status::Failed,
                    reclaimed_bytes: 0,
                    error: Some("test could not change history".into()),
                    measurement_incomplete: false,
                };
            }
            result(Status::Cleaned)
        });
        assert!(matches!(outcome, Err(Error::Gap { .. })));
        let history = fs::read(&snap.history_path)?;
        let mut changed = original;
        let end = changed.len() - 1;
        changed[end] = b' ';
        assert_eq!(history, changed);
        assert!(tmp.path().join("logs/dustoff.log").exists());
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn candidate_mandatory_lock_blocks_external_equal_length_overwrite() -> Test {
        use std::fs::OpenOptions;
        use std::io::Write;
        let (_tmp, snap) = setup()?;
        let prior = Subject {
            project_root: "/prior",
            artifact_path: "/prior/target",
            source: Source::Kondo,
            project_type: "Cargo",
            idle: Duration::from_secs(10),
        }
        .finish(result(Status::Cleaned));
        let mut original = serde_json::to_vec(&prior)?;
        original.push(b'\n');
        fs::write(&snap.history_path, &original)?;
        let mut changed = original.clone();
        *changed.last_mut().ok_or("empty fixture")? = b' ';
        let mut round = Round::open(&snap)?;
        round.candidate(&subject(), || {
            assert!(matches!(
                fs::read(&snap.history_path),
                Err(ref e) if e.raw_os_error() == Some(33)
            ));
            let Ok(mut external) = OpenOptions::new().write(true).open(&snap.history_path) else {
                return Outcome {
                    status: Status::Failed,
                    reclaimed_bytes: 0,
                    error: Some("test could not open history handle".into()),
                    measurement_incomplete: false,
                };
            };
            assert!(matches!(
                external.write_all(&changed),
                Err(ref e) if e.raw_os_error() == Some(33)
            ));
            result(Status::Cleaned)
        })?;
        drop(round);
        let records = query(&snap.history_path, 10)?;
        let mut bytes = Vec::new();
        records.output(&mut bytes, true)?;
        let json: serde_json::Value = serde_json::from_slice(&bytes)?;
        assert_eq!(json["summary"]["total_records"], 2);
        assert_eq!(records.damaged, 0);
        Ok(())
    }
    #[test]
    fn broken_log_before_or_after_start_preserves_only_actual_results() -> Test {
        for before in [true, false] {
            let (tmp, snap) = setup()?;
            let mut round = Round::open(&snap)?;
            let break_log =
                || fs::hard_link(snap.log_dir.join(LOG_FILE_NAME), tmp.path().join("alias"));
            if before {
                break_log()?;
            }
            let mut called = false;
            assert!(matches!(
                round.candidate(&subject(), || {
                    called = true;
                    assert!(break_log().is_ok());
                    result(Status::Cleaned)
                }),
                Err(Error::Log(_))
            ));
            assert_eq!(called, !before);
            drop(round);
            assert_eq!(fs::metadata(&snap.history_path)?.len() == 0, before);
        }
        Ok(())
    }
}
