//! Operation history and notifications shared by every window.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use slint::{ComponentHandle, ModelRc, VecModel};
use veyron_core::error::Error;
use veyron_core::ops::{OperationLog, OperationRecord, OperationSeverity};

use crate::session::error_message;
use crate::{AppWindow, DetailEntry, NoticeWindow, OperationItem, OperationsWindow};

/// Records what the manager does and shows it in the main window and in the
/// operations window. May be used from any thread.
#[derive(Clone)]
pub struct Activity {
    log: Arc<Mutex<OperationLog>>,
    window: slint::Weak<AppWindow>,
    operations: slint::Weak<OperationsWindow>,
    details: slint::Weak<NoticeWindow>,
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
    pub fn new(window: &AppWindow, operations: &OperationsWindow, details: &NoticeWindow) -> Self {
        Self {
            log: Arc::new(Mutex::new(OperationLog::default())),
            window: window.as_weak(),
            operations: operations.as_weak(),
            details: details.as_weak(),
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

    /// Open everything that is known about the announced result.
    pub fn open_notice(&self) {
        let record = self.log().notice().cloned();
        self.open(record);
    }

    /// Open a result from the history.
    pub fn open_record(&self, id: i32) {
        let record = u64::try_from(id)
            .ok()
            .and_then(|id| self.log().find(id).cloned());
        self.open(record);
    }

    fn open(&self, record: Option<OperationRecord>) {
        let (Some(record), Some(details), Some(window)) =
            (record, self.details.upgrade(), self.window.upgrade())
        else {
            return;
        };
        details.set_theme_index(window.get_theme_index());
        details.set_heading(heading(&record).into());
        details.set_message(record.report().into());
        let _ = details.show();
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

    /// `publish` without an event loop.
    #[cfg(test)]
    pub fn show_now(&self) {
        self.show();
    }

    fn show(&self) {
        let (entries, current, notice, failures) = {
            let log = self.log();
            (
                entries(log.records(), now_secs()),
                log.current()
                    .map(|record| format!("Running: {} · {}", record.title, record.detail))
                    .unwrap_or_default(),
                log.notice()
                    .map(|record| (banner(record), record.severity.label())),
                log.failures(),
            )
        };
        if let Some(window) = self.window.upgrade() {
            let (text, kind) = notice.unwrap_or_default();
            window.set_notification_text(text.into());
            window.set_notification_kind(kind.into());
            window.set_error_count(failures as i32);
            window.set_recent_operations(model(&entries[..entries.len().min(5)]));
        }
        if let Some(operations) = self.operations.upgrade() {
            operations.set_entries(ModelRc::new(VecModel::from(entries)));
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
fn entries(records: &[OperationRecord], now: u64) -> Vec<OperationItem> {
    records
        .iter()
        .rev()
        .map(|record| {
            let state = if record.finished {
                record.severity.label()
            } else {
                "running"
            };
            OperationItem {
                id: record.id as i32,
                title: format!(
                    "{} · {state} · {}",
                    record.title,
                    age(now.saturating_sub(record.timestamp_secs))
                )
                .into(),
                detail: record.detail.as_str().into(),
                kind: state.into(),
            }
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

fn model(entries: &[OperationItem]) -> ModelRc<DetailEntry> {
    ModelRc::new(VecModel::from_iter(entries.iter().map(|item| {
        DetailEntry {
            label: item.title.clone(),
            value: item.detail.clone(),
        }
    })))
}

/// The banner has one line.
fn banner(record: &OperationRecord) -> String {
    let detail: Vec<&str> = record.detail.split_whitespace().collect();
    format!("{}: {}", record.title, detail.join(" "))
}

fn heading(record: &OperationRecord) -> String {
    match record.severity {
        _ if !record.finished => format!("{} is running", record.title),
        OperationSeverity::Failure => format!("{} failed", record.title),
        OperationSeverity::Warning => format!("{} needs attention", record.title),
        OperationSeverity::Info | OperationSeverity::Success => {
            format!("{} succeeded", record.title)
        }
    }
}

#[cfg(test)]
mod tests {
    use i_slint_backend_testing::{AccessibleRole, ElementHandle, ElementQuery};
    use slint::{LogicalSize, Model};

    use super::*;

    const ERROR: &str = "GPU assignment refused: this definition tells libvirt to take a PCI device from its host driver, which can stop the host desktop; with DynamicGPU, use Start with GPU in the GPUs window.";

    struct Windows {
        main: AppWindow,
        operations: OperationsWindow,
        details: NoticeWindow,
        activity: Activity,
    }

    /// The real windows, in memory.
    fn windows() -> Windows {
        i_slint_backend_testing::init_no_event_loop();
        let main = AppWindow::new().unwrap();
        let operations = OperationsWindow::new().unwrap();
        let details = NoticeWindow::new().unwrap();
        let activity = Activity::new(&main, &operations, &details);
        main.on_open_notification({
            let activity = activity.clone();
            move || activity.open_notice()
        });
        main.on_dismiss_notification({
            let activity = activity.clone();
            move || activity.dismiss()
        });
        operations.on_details_requested({
            let activity = activity.clone();
            move |id| activity.open_record(id)
        });
        Windows {
            main,
            operations,
            details,
            activity,
        }
    }

    fn fail(windows: &Windows, message: &str) {
        windows.activity.fail("Start", message);
        windows.activity.show();
    }

    /// What another program would paste.
    fn clipboard() -> String {
        slint::slint! {
            #[edition = "1.19"]
            import { TextEdit } from "std-widgets.slint";
            export component PasteWindow inherits Window {
                out property <string> pasted <=> edit.text;
                public function paste() { edit.paste(); }
                edit := TextEdit { }
            }
        }
        let window = PasteWindow::new().unwrap();
        window.show().unwrap();
        window.invoke_paste();
        window.get_pasted().into()
    }

    fn button(window: &impl i_slint_backend_testing::ElementRoot, label: &str) -> ElementHandle {
        ElementQuery::from_root(window)
            .match_accessible_role(AccessibleRole::Button)
            .match_accessible_label(label)
            .find_first()
            .unwrap_or_else(|| panic!("no button {label}"))
    }

    #[test]
    fn a_long_error_opens_in_full_and_can_be_copied() {
        let windows = windows();
        let message = format!("{ERROR}\n\n{}", "libvirt said something long. ".repeat(80));
        fail(&windows, &message);
        windows.main.show().unwrap();

        // A click on the text itself, not on a button.
        let text = windows.main.get_notification_text();
        assert!(!text.contains('\n'));
        button(&windows.main, &text).invoke_accessible_default_action();
        assert!(windows.details.window().is_visible());
        assert_eq!(windows.details.get_heading(), "Start failed");
        let shown = windows.details.get_message();
        assert!(shown.contains(message.trim()), "{shown}");

        button(&windows.details, "Copy details").invoke_accessible_default_action();
        assert!(windows.details.get_copied());
        assert_eq!(clipboard(), shown.as_str());
        button(&windows.details, "Copied");

        // The next message has not been copied yet.
        fail(&windows, "another");
        windows.activity.open_notice();
        assert!(!windows.details.get_copied());
    }

    #[test]
    fn an_error_can_be_opened_after_the_banner_is_gone() {
        let windows = windows();
        fail(&windows, ERROR);
        windows.main.show().unwrap();
        button(&windows.main, "Dismiss").invoke_accessible_default_action();
        windows.activity.show();
        assert_eq!(windows.main.get_notification_text(), "");
        assert_eq!(windows.main.get_error_count(), 1);
        button(&windows.main, "1 error");

        let entry = windows.operations.get_entries().row_data(0).unwrap();
        assert_eq!(entry.kind, "failure");
        windows.operations.show().unwrap();
        button(&windows.operations, "Details").invoke_accessible_default_action();
        assert!(windows.details.window().is_visible());
        assert!(windows.details.get_message().contains(ERROR));
    }

    #[test]
    fn messages_fit_windows_of_every_size() {
        let windows = windows();
        fail(&windows, &ERROR.repeat(5));
        windows.main.show().unwrap();
        windows.activity.open_notice();
        let inside = |element: ElementHandle, width: f32, height: f32| {
            let (at, size) = (element.absolute_position(), element.size());
            assert!(size.width > 0.0 && size.height > 0.0);
            assert!(
                at.x >= 0.0 && at.x + size.width <= width + 0.5,
                "{at:?} {size:?}"
            );
            assert!(
                at.y >= 0.0 && at.y + size.height <= height + 0.5,
                "{at:?} {size:?}"
            );
        };
        for (width, height) in [(1120.0, 600.0), (1400.0, 900.0), (2560.0, 1400.0)] {
            windows
                .main
                .window()
                .set_size(LogicalSize::new(width, height));
            for label in ["Show full message", "Dismiss"] {
                inside(button(&windows.main, label), width, height);
            }
        }
        for (width, height) in [(360.0, 240.0), (640.0, 400.0), (1920.0, 1000.0)] {
            windows
                .details
                .window()
                .set_size(LogicalSize::new(width, height));
            for label in ["Copy details", "Close"] {
                inside(button(&windows.details, label), width, height);
            }
        }
    }

    #[test]
    fn a_machine_that_needs_the_gpu_has_no_ordinary_start() {
        let main = windows().main;
        main.show().unwrap();
        let has = |label: &str| {
            ElementQuery::from_root(&main)
                .match_accessible_label(label)
                .find_first()
                .is_some()
        };
        let assisted = "Review the GPU transfer and start the virtual machine";
        main.set_start_enabled(true);
        assert!(!has(assisted));
        main.set_start_enabled(false);
        main.set_starts_with_gpu(true);
        main.set_start_with_gpu_enabled(true);
        assert!(has(assisted));
        let asked = std::rc::Rc::new(std::cell::Cell::new(false));
        main.on_start_with_gpu_requested({
            let asked = asked.clone();
            move || asked.set(true)
        });
        main.on_start_requested(|| panic!("the ordinary start was used"));
        button(&main, assisted).invoke_accessible_default_action();
        assert!(asked.get());
    }

    #[test]
    fn history_lists_the_newest_operation_first() {
        let mut log = OperationLog::default();
        let first = log.start("Start", "a");
        log.finish(first, OperationSeverity::Success, "a is running", "");
        log.start("Clone", "b");
        let rows = entries(log.records(), now_secs() + 125);
        assert_eq!(rows[0].title, "Clone · running · 2 min ago");
        assert_eq!(rows[1].title, "Start · success · 2 min ago");
        assert_eq!(rows[1].detail, "a is running");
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
