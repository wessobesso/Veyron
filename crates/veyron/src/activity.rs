//! Operation history and notifications shared by every window.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use slint::{ComponentHandle, ModelRc, VecModel};
use veyron_core::error::Error;
use veyron_core::ops::{OperationLog, OperationRecord, OperationSeverity};

use crate::session::error_message;
use crate::{AppWindow, DetailEntry, OperationsWindow};

/// Records what the manager does and shows it in the main window and in the
/// operations window. May be used from any thread.
#[derive(Clone)]
pub struct Activity {
    log: Arc<Mutex<OperationLog>>,
    window: slint::Weak<AppWindow>,
    operations: slint::Weak<OperationsWindow>,
    /// How to cancel the running operations that write disk files.
    cancels: Arc<Mutex<Vec<Cancel>>>,
}

type Cancel = (u64, Box<dyn Fn() + Send>);

/// One running operation. Dropping it without a result records a failure, so a
/// worker that panics does not stay listed as running.
pub struct Operation {
    activity: Activity,
    id: u64,
    finished: bool,
}

impl Activity {
    pub fn new(window: &AppWindow, operations: &OperationsWindow) -> Self {
        Self {
            log: Arc::new(Mutex::new(OperationLog::default())),
            window: window.as_weak(),
            operations: operations.as_weak(),
            cancels: Arc::default(),
        }
    }

    fn log(&self) -> crate::state_lock::StateGuard<'_, OperationLog> {
        crate::state_lock::lock(&self.log)
    }

    pub fn begin(&self, title: &str, detail: &str) -> Operation {
        let id = self.log().start(title, detail);
        self.publish();
        Operation {
            activity: self.clone(),
            id,
            finished: false,
        }
    }

    /// Record something that failed before it could run as an operation.
    pub fn fail(&self, title: &str, message: &str) {
        self.begin(title, "").fail(message);
    }

    pub fn dismiss(&self) {
        self.log().dismiss_notice();
        self.publish();
    }

    /// Withdraw a failure notice that no longer applies.
    pub fn resolve(&self, title: &str) {
        let resolved = self.log().notice().is_some_and(|notice| {
            notice.title == title && notice.severity == OperationSeverity::Failure
        });
        if resolved {
            self.dismiss();
        }
    }

    pub fn clear(&self) {
        self.log().clear_finished();
        self.publish();
    }

    /// Cancel running copies and wait until their partial files are removed.
    pub fn cancel_copies(&self, patience: Duration) {
        for (_, cancel) in crate::state_lock::lock(&self.cancels).iter() {
            cancel();
        }
        let deadline = Instant::now() + patience;
        while !crate::state_lock::lock(&self.cancels).is_empty() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Lines for the diagnostics report, newest last.
    pub fn lines(&self) -> Vec<String> {
        self.log()
            .records()
            .iter()
            .map(OperationRecord::summary_line)
            .collect()
    }

    /// Bring the windows up to date.
    pub fn publish(&self) {
        let activity = self.clone();
        let _ = slint::invoke_from_event_loop(move || activity.show());
    }

    fn show(&self) {
        let (entries, current, notice) = {
            let log = self.log();
            (
                entries(log.records(), now_secs()),
                log.current()
                    .map(|record| format!("Running: {} · {}", record.title, record.detail))
                    .unwrap_or_default(),
                log.notice().map(|record| {
                    (
                        format!("{}: {}", record.title, record.detail),
                        record.severity.label(),
                    )
                }),
            )
        };
        if let Some(window) = self.window.upgrade() {
            let (text, kind) = notice.unwrap_or_default();
            window.set_notification_text(text.into());
            window.set_notification_kind(kind.into());
            window.set_recent_operations(model(&entries[..entries.len().min(5)]));
        }
        if let Some(operations) = self.operations.upgrade() {
            operations.set_entries(model(&entries));
            operations.set_current_status(current.into());
        }
    }
}

impl Operation {
    /// Name how to cancel this operation, for when the application quits.
    pub fn cancel_with(&self, cancel: impl Fn() + Send + 'static) {
        crate::state_lock::lock(&self.activity.cancels).push((self.id, Box::new(cancel)));
    }

    fn finish(mut self, severity: OperationSeverity, message: &str) {
        self.close(severity, message);
    }

    fn close(&mut self, severity: OperationSeverity, message: &str) {
        self.finished = true;
        crate::state_lock::lock(&self.activity.cancels).retain(|(id, _)| *id != self.id);
        self.activity.log().finish(self.id, severity, message, "");
        self.activity.publish();
    }

    pub fn succeed(self, message: &str) {
        self.finish(OperationSeverity::Success, message);
    }

    pub fn warn(self, message: &str) {
        self.finish(OperationSeverity::Warning, message);
    }

    pub fn fail(self, message: &str) {
        self.finish(OperationSeverity::Failure, message);
    }

    /// Record a result whose messages are already readable.
    pub fn record(self, result: &std::result::Result<String, String>) {
        match result {
            Ok(message) => self.succeed(message),
            Err(message) => self.fail(message),
        }
    }

    /// Record an error. Cancelling is what the user asked for, not a failure.
    pub fn record_error(self, error: &Error) {
        match cancelled_message(error) {
            Some(message) => self.warn(&message),
            None => self.fail(&error_message(error)),
        }
    }
}

impl Drop for Operation {
    fn drop(&mut self) {
        if !self.finished {
            self.close(
                OperationSeverity::Failure,
                "The operation stopped unexpectedly.",
            );
        }
    }
}

/// The plain message of a cancelled operation.
pub fn cancelled_message(error: &Error) -> Option<String> {
    let Error::Interrupted(message) = error else {
        return None;
    };
    let mut letters = message.chars();
    let first = letters.next()?.to_uppercase();
    Some(format!(
        "{first}{}.",
        letters.as_str().trim_end_matches('.')
    ))
}

/// Status and error text for a dialog whose operation failed or was cancelled.
pub fn failure_texts(error: &Error, failed: &str) -> (String, String) {
    match cancelled_message(error) {
        Some(message) => (message, String::new()),
        None => (failed.into(), error_message(error)),
    }
}

/// Rows for the history, newest first.
fn entries(records: &[OperationRecord], now: u64) -> Vec<(String, String)> {
    records
        .iter()
        .rev()
        .map(|record| {
            let state = if record.finished {
                record.severity.label()
            } else {
                "running"
            };
            (
                format!(
                    "{} · {state} · {}",
                    record.title,
                    age(now.saturating_sub(record.timestamp_secs))
                ),
                record.detail.clone(),
            )
        })
        .collect()
}

fn age(seconds: u64) -> String {
    match seconds {
        0..=59 => "just now".into(),
        60..=3599 => format!("{} min ago", seconds / 60),
        3600..=86399 => format!("{} h ago", seconds / 3600),
        _ => format!("{} d ago", seconds / 86400),
    }
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs())
}

fn model(entries: &[(String, String)]) -> ModelRc<DetailEntry> {
    ModelRc::new(VecModel::from_iter(entries.iter().map(|(label, value)| {
        DetailEntry {
            label: label.into(),
            value: value.into(),
        }
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_lists_the_newest_operation_first() {
        let mut log = OperationLog::default();
        let first = log.start("Start", "a");
        log.finish(first, OperationSeverity::Success, "a is running", "");
        log.start("Clone", "b");
        let rows = entries(log.records(), now_secs() + 125);
        assert_eq!(rows[0].0, "Clone · running · 2 min ago");
        assert_eq!(rows[1].0, "Start · success · 2 min ago");
        assert_eq!(rows[1].1, "a is running");
    }

    #[test]
    fn cancelling_is_not_shown_as_an_error() {
        let cancelled = Error::Interrupted("the clone was cancelled".into());
        assert_eq!(
            failure_texts(&cancelled, "Failed."),
            ("The clone was cancelled.".into(), String::new())
        );
        let (status, error) = failure_texts(&Error::Hypervisor("gone".into()), "Failed.");
        assert_eq!(status, "Failed.");
        assert!(error.contains("gone"));
    }
}
