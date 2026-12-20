mod activity;
mod clone_form;
mod compose;
mod console_host;
mod console_ui;
mod console_worker;
mod diagnostics;
mod file_dialog;
mod gpu_ui;
mod network;
mod portability_ui;
mod session;
mod settings;
mod snapshots;
mod startup;
mod state_lock;
mod storage;
mod ui;
mod viewer;
mod wizard;

slint::include_modules!();

fn main() -> std::process::ExitCode {
    match ui::run(compose::bootstrap()) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("{message}");
            std::process::ExitCode::FAILURE
        }
    }
}
