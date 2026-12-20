//! Centralized operation status, notifications, and recent-operation history.

use std::time::{SystemTime, UNIX_EPOCH};

use crate::error::Error;
use crate::redact::redact_text;

const MAX_HISTORY: usize = 50;

/// Outcome or in-flight state of a manager operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OperationSeverity {
    Info,
    Success,
    Warning,
    Failure,
}

impl OperationSeverity {
    pub fn label(self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::Success => "success",
            Self::Warning => "warning",
            Self::Failure => "failure",
        }
    }
}

/// One recorded manager operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OperationRecord {
    pub id: u64,
    pub title: String,
    /// What the operation is about, for example the name of a machine.
    pub subject: String,
    pub detail: String,
    pub hint: String,
    pub severity: OperationSeverity,
    pub finished: bool,
    pub timestamp_secs: u64,
}

impl OperationRecord {
    /// Everything that is known, for reading and copying.
    pub fn report(&self) -> String {
        let state = if self.finished {
            self.severity.label()
        } else {
            "running"
        };
        let mut lines = vec![format!("Operation: {}", self.title)];
        if !self.subject.is_empty() && self.subject != self.detail {
            lines.push(format!("Subject: {}", self.subject));
        }
        lines.push(format!("Result: {state}"));
        lines.push(format!(
            "Time: {}",
            crate::snapshot::format_unix_time(self.timestamp_secs as i64)
        ));
        for text in [&self.detail, &self.hint] {
            if !text.is_empty() {
                lines.push(String::new());
                lines.push(text.clone());
            }
        }
        lines.join("\n")
    }

    pub fn summary_line(&self) -> String {
        let state = if self.finished {
            self.severity.label()
        } else {
            "running"
        };
        if self.detail.is_empty() {
            format!("{} · {}", self.title, state)
        } else {
            format!("{} · {} · {}", self.title, state, self.detail)
        }
    }
}

/// Bounded in-memory history of recent operations.
///
/// Several operations may run at once, for example a clone and a VM start.
#[derive(Debug, Clone, Default)]
pub struct OperationLog {
    next_id: u64,
    records: Vec<OperationRecord>,
    /// Finished operation to announce until it is dismissed or replaced.
    notice: Option<u64>,
}

impl OperationLog {
    pub fn start(&mut self, title: impl Into<String>, detail: impl Into<String>) -> u64 {
        self.next_id += 1;
        let id = self.next_id;
        let detail = redact_text(&detail.into());
        self.records.push(OperationRecord {
            id,
            title: redact_text(&title.into()),
            subject: detail.clone(),
            detail,
            hint: String::new(),
            severity: OperationSeverity::Info,
            finished: false,
            timestamp_secs: now_secs(),
        });
        self.trim();
        id
    }

    pub fn progress(&mut self, id: u64, detail: impl Into<String>) {
        if let Some(record) = self.records.iter_mut().find(|record| record.id == id) {
            if !record.finished {
                record.detail = redact_text(&detail.into());
            }
        }
    }

    pub fn finish(
        &mut self,
        id: u64,
        severity: OperationSeverity,
        detail: impl Into<String>,
        hint: impl Into<String>,
    ) {
        if let Some(record) = self.records.iter_mut().find(|record| record.id == id) {
            record.severity = severity;
            record.detail = redact_text(&detail.into());
            record.hint = redact_text(&hint.into());
            record.finished = true;
            record.timestamp_secs = now_secs();
            self.notice = Some(id);
        }
    }

    /// The most recently started operation that is still running.
    pub fn current(&self) -> Option<&OperationRecord> {
        self.records.iter().rev().find(|record| !record.finished)
    }

    /// The result to announce, if it has not been dismissed.
    pub fn notice(&self) -> Option<&OperationRecord> {
        let id = self.notice?;
        self.records.iter().find(|record| record.id == id)
    }

    pub fn dismiss_notice(&mut self) {
        self.notice = None;
    }

    /// Forget finished operations. Running ones stay listed.
    pub fn clear_finished(&mut self) {
        self.records.retain(|record| !record.finished);
        self.notice = None;
    }

    pub fn latest_finished(&self) -> Option<&OperationRecord> {
        self.records.iter().rev().find(|record| record.finished)
    }

    pub fn find(&self, id: u64) -> Option<&OperationRecord> {
        self.records.iter().find(|record| record.id == id)
    }

    pub fn failures(&self) -> usize {
        self.records
            .iter()
            .filter(|record| record.finished && record.severity == OperationSeverity::Failure)
            .count()
    }

    pub fn records(&self) -> &[OperationRecord] {
        &self.records
    }

    fn trim(&mut self) {
        while self.records.len() > MAX_HISTORY {
            // Errors stay longer than routine results.
            let routine = |record: &OperationRecord| {
                record.finished && record.severity != OperationSeverity::Failure
            };
            let Some(oldest) = self
                .records
                .iter()
                .position(routine)
                .or_else(|| self.records.iter().position(|record| record.finished))
            else {
                break;
            };
            self.records.remove(oldest);
        }
    }
}

/// User-facing error text plus an actionable recovery hint.
pub fn explain_error(error: &Error) -> (String, String) {
    (
        redact_text(&error.to_string()),
        error.action_hint().to_string(),
    )
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn operations_can_run_side_by_side() {
        let mut log = OperationLog::default();
        let clone = log.start("Clone", "guest");
        let start = log.start("Start", "other");
        log.finish(start, OperationSeverity::Success, "started", "");
        assert_eq!(log.current().unwrap().id, clone);
        assert!(!log.current().unwrap().finished);
        assert_eq!(log.notice().unwrap().id, start);
    }

    #[test]
    fn a_dismissed_notice_stays_away_until_the_next_result() {
        let mut log = OperationLog::default();
        let first = log.start("Start", "guest");
        assert!(log.notice().is_none());
        log.finish(first, OperationSeverity::Failure, "no KVM", "");
        assert_eq!(log.notice().unwrap().severity, OperationSeverity::Failure);
        log.dismiss_notice();
        assert!(log.notice().is_none());
        assert_eq!(log.records().len(), 1);
        let second = log.start("Start", "guest");
        assert!(log.notice().is_none());
        log.finish(second, OperationSeverity::Success, "running", "");
        assert_eq!(log.notice().unwrap().id, second);
    }

    #[test]
    fn clearing_and_trimming_keep_running_operations() {
        let mut log = OperationLog::default();
        let running = log.start("Clone", "guest");
        for _ in 0..MAX_HISTORY + 5 {
            let id = log.start("Start", "guest");
            log.finish(id, OperationSeverity::Success, "", "");
        }
        assert_eq!(log.records().len(), MAX_HISTORY);
        assert_eq!(log.current().unwrap().id, running);
        log.clear_finished();
        assert_eq!(log.records().len(), 1);
        assert!(log.notice().is_none());
    }

    #[test]
    fn an_error_outlives_its_notice_and_many_later_results() {
        let mut log = OperationLog::default();
        let failed = log.start("Start", "guest");
        let message = "reason ".repeat(200);
        log.finish(failed, OperationSeverity::Failure, message.trim(), "");
        log.dismiss_notice();
        for _ in 0..MAX_HISTORY * 2 {
            let id = log.start("Refresh", "");
            log.finish(id, OperationSeverity::Success, "done", "");
        }
        assert_eq!(log.failures(), 1);
        let report = log.find(failed).unwrap().report();
        assert!(report.contains("Subject: guest"));
        assert!(report.contains(message.trim()));
    }

    #[test]
    fn secrets_are_not_kept_in_operation_history() {
        let mut log = OperationLog::default();
        let id = log.start("Console", "passwd=hidden");
        log.finish(id, OperationSeverity::Failure, "password=hidden", "retry");
        let record = log.latest_finished().unwrap();
        assert!(!record.detail.contains("hidden"));
        assert!(!record.title.contains("hidden"));
    }
}
