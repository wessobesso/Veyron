mod activity;
mod app_log;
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
mod vm_watch;
mod wizard;

slint::include_modules!();

fn main() -> std::process::ExitCode {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    match arguments.first().map(String::as_str) {
        None => {}
        Some("--version" | "-V") => {
            println!("veyron {}", env!("CARGO_PKG_VERSION"));
            return std::process::ExitCode::SUCCESS;
        }
        Some("--help" | "-h") => {
            println!("{}", app_log::help());
            return std::process::ExitCode::SUCCESS;
        }
        Some("--system-check") => return system_check(),
        // The desktop entry may pass nothing else; ignore unknown options
        // rather than refuse to start from a menu.
        Some(other) => eprintln!("veyron: ignoring unknown option {other}"),
    }
    app_log::start();
    let result = ui::run(compose::bootstrap());
    match result {
        Ok(()) => {
            app_log::write("Veyron stopped");
            std::process::ExitCode::SUCCESS
        }
        Err(message) => {
            app_log::startup_failed(&message);
            std::process::ExitCode::FAILURE
        }
    }
}

/// `veyron --system-check`: the System Check, printed instead of shown. Only
/// reads; exits with 1 when a required component is missing.
fn system_check() -> std::process::ExitCode {
    let runtime = compose::bootstrap();
    let connection = match veyron_core::prefs::load_preferences().connection.as_str() {
        "system" => session::ConnectionChoice::System,
        _ => session::ConnectionChoice::Session,
    };
    if let Err(error) = runtime.connect_hypervisor(connection.uri()) {
        eprintln!("veyron: could not connect to {}: {error}", connection.uri());
    }
    let report = diagnostics::collect_report(Some(&runtime), connection, &[]);
    print!("{}", report.render());
    match report.missing_required().is_empty() {
        true => std::process::ExitCode::SUCCESS,
        false => std::process::ExitCode::FAILURE,
    }
}
