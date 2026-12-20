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
    pub detail: String,
    pub hint: String,
    pub severity: OperationSeverity,
    pub finished: bool,
    pub timestamp_secs: u64,
}

impl OperationRecord {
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
#[derive(Debug, Clone, Default)]
pub struct OperationLog {
    next_id: u64,
    records: Vec<OperationRecord>,
    current: Option<u64>,
}

impl OperationLog {
    pub fn start(&mut self, title: impl Into<String>, detail: impl Into<String>) -> u64 {
        self.next_id += 1;
        let id = self.next_id;
        if let Some(current) = self.current {
            self.finish(
                current,
                OperationSeverity::Warning,
                "The previous operation was interrupted by a newer request.",
                "Refresh inventory before retrying.",
            );
        }
        self.records.push(OperationRecord {
            id,
            title: redact_text(&title.into()),
            detail: redact_text(&detail.into()),
            hint: String::new(),
            severity: OperationSeverity::Info,
            finished: false,
            timestamp_secs: now_secs(),
        });
        self.trim();
        self.current = Some(id);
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
        }
        if self.current == Some(id) {
            self.current = None;
        }
    }

    pub fn interrupt_current(&mut self, reason: &str) {
        if let Some(id) = self.current {
            self.finish(
                id,
                OperationSeverity::Warning,
                reason,
                "Refresh inventory to confirm the current virtual machine state.",
            );
        }
    }

    pub fn current(&self) -> Option<&OperationRecord> {
        self.current
            .and_then(|id| self.records.iter().find(|record| record.id == id))
    }

    pub fn latest_finished(&self) -> Option<&OperationRecord> {
        self.records.iter().rev().find(|record| record.finished)
    }

    pub fn records(&self) -> &[OperationRecord] {
        &self.records
    }

    fn trim(&mut self) {
        if self.records.len() > MAX_HISTORY {
            let drop = self.records.len() - MAX_HISTORY;
            self.records.drain(0..drop);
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
    fn starting_a_new_operation_interrupts_the_previous_one() {
        let mut log = OperationLog::default();
        let first = log.start("Refresh", "qemu:///session");
        let second = log.start("Start", "guest");
        let interrupted = log
            .records()
            .iter()
            .find(|record| record.id == first)
            .unwrap();
        assert!(interrupted.finished);
        assert_eq!(interrupted.severity, OperationSeverity::Warning);
        assert_eq!(log.current().unwrap().id, second);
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

    #[test]
    fn interrupted_operations_do_not_stay_marked_running() {
        let mut log = OperationLog::default();
        log.start("Shut down", "guest");
        log.interrupt_current("The manager closed before shutdown finished.");
        assert!(log.current().is_none());
        assert_eq!(
            log.latest_finished().unwrap().severity,
            OperationSeverity::Warning
        );
    }
}
