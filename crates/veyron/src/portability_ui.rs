use std::path::Path;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use veyron_core::automation::{vm_automation, AutomationStore, VmAutomation};
use veyron_core::error::Error;
use veyron_core::ids::VmId;
use veyron_core::portability::{
    ExportDiskChoice, ExportKind, ExportRequest, ImportInspectRequest, ImportRequest, ImportReview,
    OperationControl, SharedControl,
};
use veyron_core::template::{
    disk_size_gib, DeleteTemplateRequest, VmTemplate, DEFAULT_DISK_SIZE_GIB,
};
use veyron_core::vm::config::DiskFormat;
use veyron_core::AppRuntime;

use crate::activity::{failure_texts, Activity};
use crate::file_dialog::{browse, Pick};
use crate::session::error_message;
use crate::state_lock::StateGuard;
use crate::{
    AppWindow, DetailEntry, ExportDiskItem, ExportWindow, ImportWindow, PreferencesWindow,
    SettingsWindow, TemplatesWindow,
};

pub struct PortabilityState {
    pub import_step: i32,
    pub import_source: String,
    pub import_name: String,
    pub import_pools: Vec<String>,
    pub import_pool_index: i32,
    pub import_destination: String,
    pub import_format_index: i32,
    pub import_copy_disks: bool,
    pub import_new_identity: bool,
    pub import_review: Vec<(String, String)>,
    pub import_can_import: bool,
    /// Folder of an earlier attempt that finished some disks.
    pub import_unfinished: Option<String>,
    pub import_busy: bool,
    pub import_progress: i32,
    pub import_status: String,
    pub import_error: String,
    pub import_control: Option<SharedControl>,
    /// The VM the export dialog was opened for: identifier, name, and URI.
    pub export_source: Option<(String, String, String)>,
    pub export_kind_index: i32,
    pub export_destination: String,
    pub export_convert_index: i32,
    pub export_disks: Vec<ExportDiskItem>,
    pub export_busy: bool,
    pub export_progress: i32,
    pub export_status: String,
    pub export_error: String,
    pub export_warning: String,
    pub export_control: Option<SharedControl>,
    pub templates: Vec<VmTemplate>,
    pub template_index: i32,
    /// Template to select after the next reload.
    pub template_selected_id: Option<String>,
    pub template_save_name: String,
    pub template_save_workload: String,
    pub template_save_disk_gib: i32,
    /// The VM the templates window was opened for: identifier, name, and URI.
    pub template_source: Option<(String, String, String)>,
    pub template_create_name: String,
    pub template_create_confirmed: bool,
    pub template_delete_confirmed: bool,
    pub template_busy: bool,
    pub template_status: String,
    pub template_error: String,
    pub automation: AutomationStore,
    pub vm_automation: VmAutomation,
    pub automation_enabled: bool,
    pub automation_status: String,
    pub automation_error: String,
    pub startup_ran: bool,
    /// Opens the consoles of machines that start automatically.
    pub consoles: Option<crate::console_ui::Consoles>,
}

impl Default for PortabilityState {
    fn default() -> Self {
        Self {
            import_step: 0,
            import_source: String::new(),
            import_name: String::new(),
            import_pools: Vec::new(),
            import_pool_index: 0,
            import_destination: String::new(),
            import_format_index: 0,
            import_copy_disks: true,
            import_new_identity: false,
            import_review: Vec::new(),
            import_can_import: false,
            import_unfinished: None,
            import_busy: false,
            import_progress: 0,
            import_status: String::new(),
            import_error: String::new(),
            import_control: None,
            export_source: None,
            export_kind_index: 0,
            export_destination: String::new(),
            export_convert_index: 0,
            export_disks: Vec::new(),
            export_busy: false,
            export_progress: 0,
            export_status: String::new(),
            export_error: String::new(),
            export_warning: String::new(),
            export_control: None,
            templates: Vec::new(),
            template_index: -1,
            template_selected_id: None,
            template_save_name: String::new(),
            template_save_workload: "general".into(),
            template_save_disk_gib: DEFAULT_DISK_SIZE_GIB as i32,
            template_source: None,
            template_create_name: String::new(),
            template_create_confirmed: false,
            template_delete_confirmed: false,
            template_busy: false,
            template_status: String::new(),
            template_error: String::new(),
            automation: AutomationStore::default(),
            vm_automation: VmAutomation::default(),
            automation_enabled: false,
            automation_status: "Automation is disabled.".into(),
            automation_error: String::new(),
            startup_ran: false,
            consoles: None,
        }
    }
}

#[track_caller]
pub fn lock_portability(state: &Arc<Mutex<PortabilityState>>) -> StateGuard<'_, PortabilityState> {
    crate::state_lock::lock(state)
}

fn detail_model(entries: Vec<(String, String)>) -> ModelRc<DetailEntry> {
    let rows: Vec<DetailEntry> = entries
        .into_iter()
        .map(|(label, value)| DetailEntry {
            label: label.into(),
            value: value.into(),
        })
        .collect();
    ModelRc::new(VecModel::from(rows))
}

fn string_model(values: Vec<String>) -> ModelRc<SharedString> {
    let rows: Vec<SharedString> = values.into_iter().map(Into::into).collect();
    ModelRc::new(VecModel::from(rows))
}

pub fn refresh_import(window: &ImportWindow, state: &PortabilityState, theme: i32, uri: &str) {
    window.set_theme_index(theme);
    window.set_connection_uri(uri.into());
    window.set_step(state.import_step);
    window.set_source_path(state.import_source.as_str().into());
    window.set_vm_name(state.import_name.as_str().into());
    window.set_pool_names(string_model(state.import_pools.clone()));
    window.set_pool_index(state.import_pool_index);
    window.set_destination_dir(state.import_destination.as_str().into());
    window.set_dest_format_index(state.import_format_index);
    window.set_copy_disks(state.import_copy_disks);
    window.set_generate_new_identity(state.import_new_identity);
    window.set_review_entries(detail_model(state.import_review.clone()));
    window.set_can_import(state.import_can_import);
    window.set_resumable(state.import_unfinished.is_some());
    window.set_busy(state.import_busy);
    window.set_progress(state.import_progress);
    window.set_status_text(state.import_status.as_str().into());
    window.set_error_text(state.import_error.as_str().into());
    window.invoke_apply_theme();
}

pub fn refresh_export(window: &ExportWindow, state: &PortabilityState, theme: i32) {
    window.set_theme_index(theme);
    if let Some((_, name, uri)) = &state.export_source {
        window.set_connection_uri(uri.as_str().into());
        window.set_source_name(name.as_str().into());
    }
    window.set_kind_index(state.export_kind_index);
    window.set_destination(state.export_destination.as_str().into());
    window.set_convert_index(state.export_convert_index);
    window.set_disks(ModelRc::new(VecModel::from(state.export_disks.clone())));
    window.set_resumable(unfinished_export(state).is_some());
    window.set_busy(state.export_busy);
    window.set_progress(state.export_progress);
    window.set_status_text(state.export_status.as_str().into());
    window.set_error_text(state.export_error.as_str().into());
    window.set_warning_text(state.export_warning.as_str().into());
    window.invoke_apply_theme();
}

pub fn refresh_templates(window: &TemplatesWindow, state: &PortabilityState, theme: i32) {
    window.set_theme_index(theme);
    window.set_template_names(string_model(
        state
            .templates
            .iter()
            .map(|item| format!("{} · {} · {}", item.name, item.os_type, item.workload))
            .collect(),
    ));
    window.set_selected_index(state.template_index);
    window.set_has_selected_vm(state.template_source.is_some());
    let source_name = state
        .template_source
        .as_ref()
        .map_or("", |(_, name, _)| name);
    window.set_selected_vm_name(source_name.into());
    window.set_save_disk_size_gib(state.template_save_disk_gib);
    window.set_save_name(state.template_save_name.as_str().into());
    window.set_save_workload(state.template_save_workload.as_str().into());
    window.set_create_name(state.template_create_name.as_str().into());
    window.set_create_confirmed(state.template_create_confirmed);
    window.set_delete_confirmed(state.template_delete_confirmed);
    window.set_busy(state.template_busy);
    window.set_status_text(state.template_status.as_str().into());
    window.set_error_text(state.template_error.as_str().into());
    if let Some(template) = selected_template(state) {
        window.set_name(template.name.as_str().into());
        window.set_description(template.description.as_str().into());
        window.set_os_type(template.os_type.as_str().into());
        window.set_workload(template.workload.as_str().into());
        window.set_firmware_index(choice_index(FIRMWARES, &template.firmware));
        window.set_chipset_index(choice_index(CHIPSETS, &template.chipset));
        window.set_sockets(i32::from(template.sockets));
        window.set_cores(i32::from(template.cores));
        window.set_threads(i32::from(template.threads));
        window.set_memory_mib(template.memory_mib as i32);
        window.set_disk_size_gib(template.disk_size_gib as i32);
        window.set_disk_format_index(choice_index(DISK_FORMATS, &template.disk_format));
        window.set_disk_bus_index(choice_index(DISK_BUSES, &template.disk_bus));
        window
            .set_network_attachment_index(choice_index(ATTACHMENTS, &template.network_attachment));
        window.set_network_model_index(choice_index(NIC_MODELS, &template.network_model));
        window.set_network_source(template.network_source.as_str().into());
        window.set_usb_index(choice_index(USB_CONTROLLERS, &template.usb));
        window.set_audio_enabled(template.audio);
        window.set_tpm_device(template.tpm_device);
        window.set_display_index(choice_index(DISPLAYS, &template.display));
        window.set_review_entries(detail_model(vec![
            ("Firmware".into(), template.firmware.clone()),
            ("Chipset".into(), template.chipset.clone()),
            (
                "CPU".into(),
                format!(
                    "{} sockets × {} cores × {} threads",
                    template.sockets, template.cores, template.threads
                ),
            ),
            ("Memory".into(), format!("{} MiB", template.memory_mib)),
            (
                "Disk".into(),
                format!(
                    "{} GiB {} on {}",
                    template.disk_size_gib, template.disk_format, template.disk_bus
                ),
            ),
            (
                "Network".into(),
                format!(
                    "{} {}",
                    match template.network_attachment.as_str() {
                        // The stored word is kept so that older files stay valid.
                        "isolated" => "user-mode",
                        other => other,
                    },
                    template.network_model
                ),
            ),
            (
                "GPU metadata".into(),
                format!("{} (not activated)", template.gpu_mode),
            ),
        ]));
    } else {
        // Do not leave the values of a deleted template in the form.
        window.set_name("".into());
        window.set_description("".into());
        window.set_os_type("".into());
        window.set_workload("".into());
        window.set_network_source("".into());
        window.set_review_entries(detail_model(Vec::new()));
    }
    window.invoke_apply_theme();
}

pub fn refresh_preferences_automation(window: &PreferencesWindow, state: &PortabilityState) {
    window.set_automation_enabled(state.automation_enabled);
    window.set_automation_status(state.automation_status.as_str().into());
    window.set_automation_error(state.automation_error.as_str().into());
}

pub fn refresh_settings_automation(window: &SettingsWindow, state: &PortabilityState) {
    window.set_autostart(state.vm_automation.autostart);
    window.set_autoshutdown(state.vm_automation.autoshutdown);
    window.set_start_order(state.vm_automation.start_order);
    window.set_start_delay_secs(state.vm_automation.start_delay_secs as i32);
    window.set_start_hook(state.vm_automation.start_hook.as_str().into());
    window.set_stop_hook(state.vm_automation.stop_hook.as_str().into());
    window.set_automation_status(state.automation_status.as_str().into());
    window.set_automation_error(state.automation_error.as_str().into());
}

fn selected_template(state: &PortabilityState) -> Option<&VmTemplate> {
    usize::try_from(state.template_index)
        .ok()
        .and_then(|index| state.templates.get(index))
}

fn inspect_request(state: &PortabilityState) -> ImportInspectRequest {
    let pool = state
        .import_pools
        .get(state.import_pool_index.max(0) as usize)
        .cloned()
        .unwrap_or_default();
    ImportInspectRequest {
        source_path: state.import_source.trim().to_string(),
        name: state.import_name.trim().to_string(),
        pool,
        destination_dir: state.import_destination.trim().to_string(),
        dest_format: if state.import_format_index == 1 {
            DiskFormat::Raw
        } else {
            DiskFormat::Qcow2
        },
        copy_disks: state.import_copy_disks,
        generate_new_identity: state.import_new_identity,
    }
}

/// Position of a stored value in a drop-down list. The first entry is the fallback.
fn choice_index(values: &[&str], stored: &str) -> i32 {
    values
        .iter()
        .position(|value| *value == stored)
        .unwrap_or(0) as i32
}

/// Value of a drop-down list. A stored value that the list does not offer is
/// kept until another entry is chosen.
fn chosen(values: &[&str], index: i32, stored: &str) -> String {
    if index == choice_index(values, stored) {
        return stored.to_string();
    }
    values
        .get(index.max(0) as usize)
        .unwrap_or(&values[0])
        .to_string()
}

const FIRMWARES: &[&str] = &["bios", "uefi", "uefi-secure-boot"];
const CHIPSETS: &[&str] = &["q35", "i440fx"];
const DISK_FORMATS: &[&str] = &["qcow2", "raw"];
const DISK_BUSES: &[&str] = &["virtio", "sata", "scsi", "ide", "nvme"];
const ATTACHMENTS: &[&str] = &["nat", "bridged", "host-only", "isolated"];
const NIC_MODELS: &[&str] = &["virtio", "e1000", "rtl8139"];
const USB_CONTROLLERS: &[&str] = &["none", "usb2", "usb3"];
const DISPLAYS: &[&str] = &["spice", "vnc", "none"];

fn template_from_window(window: &TemplatesWindow, original: &VmTemplate) -> VmTemplate {
    let was = original;
    VmTemplate {
        id: was.id.clone(),
        name: window.get_name().trim().to_string(),
        description: window.get_description().to_string(),
        os_type: window.get_os_type().to_string(),
        workload: window.get_workload().to_string(),
        firmware: chosen(FIRMWARES, window.get_firmware_index(), &was.firmware),
        chipset: chosen(CHIPSETS, window.get_chipset_index(), &was.chipset),
        sockets: window.get_sockets().max(1) as u16,
        cores: window.get_cores().max(1) as u16,
        threads: window.get_threads().max(1) as u16,
        memory_mib: window.get_memory_mib().max(256) as u32,
        disk_size_gib: window.get_disk_size_gib().max(1) as u32,
        disk_format: chosen(
            DISK_FORMATS,
            window.get_disk_format_index(),
            &was.disk_format,
        ),
        disk_bus: chosen(DISK_BUSES, window.get_disk_bus_index(), &was.disk_bus),
        network_attachment: chosen(
            ATTACHMENTS,
            window.get_network_attachment_index(),
            &was.network_attachment,
        ),
        network_model: chosen(
            NIC_MODELS,
            window.get_network_model_index(),
            &was.network_model,
        ),
        network_source: window.get_network_source().to_string(),
        usb: chosen(USB_CONTROLLERS, window.get_usb_index(), &was.usb),
        audio: window.get_audio_enabled(),
        tpm_device: window.get_tpm_device(),
        display: chosen(DISPLAYS, window.get_display_index(), &was.display),
        ..was.clone()
    }
}

fn poll_import(window: slint::Weak<ImportWindow>, control: SharedControl) {
    thread::spawn(move || loop {
        let snapshot = control.snapshot();
        // The worker shows the result, so only report progress here.
        if snapshot.finished || snapshot.error.is_some() {
            break;
        }
        let _ = slint::invoke_from_event_loop({
            let window = window.clone();
            let snapshot = snapshot.clone();
            move || {
                if let Some(window) = window.upgrade() {
                    window.set_progress(i32::from(snapshot.percent));
                    // Nothing is reported until the first step begins.
                    if !snapshot.message.is_empty() {
                        window.set_status_text(snapshot.message.as_str().into());
                    }
                }
            }
        });
        thread::sleep(Duration::from_millis(200));
    });
}

fn poll_export(window: slint::Weak<ExportWindow>, control: SharedControl) {
    thread::spawn(move || loop {
        let snapshot = control.snapshot();
        // The worker shows the result, so only report progress here.
        if snapshot.finished || snapshot.error.is_some() {
            break;
        }
        let _ = slint::invoke_from_event_loop({
            let window = window.clone();
            let snapshot = snapshot.clone();
            move || {
                if let Some(window) = window.upgrade() {
                    window.set_progress(i32::from(snapshot.percent));
                    // Nothing is reported until the first step begins.
                    if !snapshot.message.is_empty() {
                        window.set_status_text(snapshot.message.as_str().into());
                    }
                }
            }
        });
        thread::sleep(Duration::from_millis(200));
    });
}

pub fn load_automation(runtime: &AppRuntime, state: &mut PortabilityState) {
    match runtime.load_automation() {
        Ok(store) => {
            state.automation_enabled = store.enabled;
            state.automation_status = store.last_status.clone();
            state.automation_error = store.last_error.clone();
            state.automation = store;
        }
        Err(error) => {
            state.automation_error = error_message(&error);
        }
    }
}

pub fn load_vm_automation(
    runtime: &AppRuntime,
    state: &mut PortabilityState,
    uri: &str,
    vm_id: &str,
    vm_name: &str,
) {
    load_automation(runtime, state);
    state.vm_automation = vm_automation(&state.automation, uri, vm_id)
        .cloned()
        .unwrap_or_else(|| VmAutomation {
            uri: uri.to_string(),
            vm_id: vm_id.to_string(),
            vm_name: vm_name.to_string(),
            ..VmAutomation::default()
        });
}

pub fn maybe_run_startup(
    runtime: Arc<AppRuntime>,
    state: Arc<Mutex<PortabilityState>>,
    window: slint::Weak<AppWindow>,
) {
    let should_run = {
        let mut ui = lock_portability(&state);
        if ui.startup_ran {
            false
        } else {
            ui.startup_ran = true;
            load_automation(&runtime, &mut ui);
            ui.automation.enabled
        }
    };
    if !should_run {
        return;
    }
    thread::spawn(move || {
        let result = runtime.run_startup_automation();
        let _ = slint::invoke_from_event_loop(move || {
            open_started_consoles(&runtime, &state, &result);
            let mut ui = lock_portability(&state);
            match result {
                Ok(events) => {
                    if let Some(failed) = events.iter().find(|event| !event.ok) {
                        ui.automation_error = failed.message.clone();
                        ui.automation_status =
                            format!("Automatic startup failed for {}.", failed.vm_name);
                    } else if events.is_empty() {
                        ui.automation_status = ui.automation.last_status.clone();
                    } else {
                        ui.automation_status =
                            format!("Started {} virtual machine(s) automatically.", events.len());
                        ui.automation_error.clear();
                    }
                }
                Err(error) => {
                    ui.automation_error = error_message(&error);
                    ui.automation_status = "Automatic startup failed.".into();
                }
            }
            if let Some(window) = window.upgrade() {
                if !ui.automation_error.is_empty() {
                    window.set_operation_status(ui.automation_error.as_str().into());
                } else if !ui.automation_status.is_empty() {
                    window.set_operation_status(ui.automation_status.as_str().into());
                }
            }
        });
    });
}

/// Show the machines that the automation started.
fn open_started_consoles(
    runtime: &AppRuntime,
    state: &Arc<Mutex<PortabilityState>>,
    result: &veyron_core::error::Result<Vec<veyron_core::automation::AutomationEvent>>,
) {
    let consoles = lock_portability(state).consoles.clone();
    let (Some(consoles), Some(uri), Ok(events)) = (consoles, runtime.hypervisor_uri(), result)
    else {
        return;
    };
    for event in events {
        if event.ok && event.action == "start" {
            consoles.after_start(crate::console_ui::Machine {
                uri: uri.clone(),
                id: event.vm_id.clone(),
                name: event.vm_name.clone(),
            });
        }
    }
}

pub fn run_shutdown_on_quit(runtime: &AppRuntime) {
    let _ = runtime.run_shutdown_automation();
}

pub fn bind_portability_windows(
    import: &ImportWindow,
    export: &ExportWindow,
    templates: &TemplatesWindow,
    preferences: &PreferencesWindow,
    settings: &SettingsWindow,
    window: &AppWindow,
    runtime: Arc<AppRuntime>,
    state: Arc<Mutex<PortabilityState>>,
    selection: Arc<dyn Fn() -> (Option<String>, String, String, i32) + Send + Sync>,
    refresh_inventory: Arc<dyn Fn() + Send + Sync>,
    activity: Activity,
) {
    let import_weak = import.as_weak();
    let export_weak = export.as_weak();
    let templates_weak = templates.as_weak();
    let preferences_weak = preferences.as_weak();
    let settings_weak = settings.as_weak();
    let window_weak = window.as_weak();

    import.on_browse_source({
        let import_weak = import_weak.clone();
        move || {
            let import_weak = import_weak.clone();
            browse(Pick::ImportSource, move |picked| {
                let Some(window) = import_weak.upgrade() else {
                    return;
                };
                match picked {
                    Ok(Some(path)) => {
                        window.set_source_path(path.into());
                        window.set_error_text("".into());
                    }
                    Ok(None) => {}
                    Err(error) => window.set_error_text(error.into()),
                }
            });
        }
    });
    import.on_browse_package({
        let import_weak = import_weak.clone();
        move || {
            let import_weak = import_weak.clone();
            browse(Pick::Folder, move |picked| {
                let Some(window) = import_weak.upgrade() else {
                    return;
                };
                match picked {
                    Ok(Some(path)) => {
                        window.set_source_path(path.into());
                        window.set_error_text("".into());
                    }
                    Ok(None) => {}
                    Err(error) => window.set_error_text(error.into()),
                }
            });
        }
    });
    import.on_browse_destination({
        let import_weak = import_weak.clone();
        move || {
            let import_weak = import_weak.clone();
            browse(Pick::Folder, move |picked| {
                let Some(window) = import_weak.upgrade() else {
                    return;
                };
                match picked {
                    Ok(Some(path)) => {
                        window.set_destination_dir(path.into());
                        window.set_outdated(true);
                        window.set_error_text("".into());
                    }
                    Ok(None) => {}
                    Err(error) => window.set_error_text(error.into()),
                }
            });
        }
    });
    import.on_inspect_requested({
        let import_weak = import_weak.clone();
        let state = Arc::clone(&state);
        let runtime = Arc::clone(&runtime);
        let selection = Arc::clone(&selection);
        move || {
            let Some(window) = import_weak.upgrade() else {
                return;
            };
            let (_, _, uri, theme) = selection();
            let control = SharedControl::new();
            let (source, first) = {
                let mut ui = lock_portability(&state);
                if ui.import_busy {
                    return;
                }
                ui.import_error.clear();
                let source = window.get_source_path().trim().to_string();
                let first = ui.import_step == 0;
                if first && ui.import_source != source {
                    // The options belong to the source they were chosen for.
                    ui.import_name.clear();
                    ui.import_destination.clear();
                }
                ui.import_source.clone_from(&source);
                if !first {
                    read_import_options(&window, &mut ui);
                }
                if source.is_empty() {
                    ui.import_error = "Choose what to import first.".into();
                    refresh_import(&window, &ui, theme, &uri);
                    return;
                }
                ui.import_busy = true;
                ui.import_progress = 0;
                ui.import_status = "Checking the import source…".into();
                ui.import_control = Some(control.clone());
                refresh_import(&window, &ui, theme, &uri);
                (source, first)
            };
            poll_import(import_weak.clone(), control.clone());
            let state = Arc::clone(&state);
            let runtime = Arc::clone(&runtime);
            let import_weak = import_weak.clone();
            thread::spawn(move || {
                let result = runtime.connect_hypervisor(&uri).and_then(|_| {
                    // A packed export becomes the folder it was made from.
                    let source = if veyron_core::portability::archive_stem(&source).is_some() {
                        runtime.unpack_import(&source, &control)?
                    } else {
                        source
                    };
                    let pools: Vec<String> = runtime
                        .list_storage_pools()?
                        .into_iter()
                        .map(|pool| pool.name)
                        .collect();
                    let request = {
                        let mut ui = lock_portability(&state);
                        ui.import_source = source;
                        if first {
                            ui.import_pool_index = default_pool(&pools);
                        }
                        ui.import_pools = pools;
                        inspect_request(&ui)
                    };
                    runtime.inspect_import(request)
                });
                finish_progress(&control, result.as_ref().err());
                let _ = slint::invoke_from_event_loop(move || {
                    let mut ui = lock_portability(&state);
                    ui.import_busy = false;
                    ui.import_control = None;
                    match result {
                        Ok(review) => {
                            show_review(&mut ui, &review);
                            if let Some(window) = import_weak.upgrade() {
                                window.set_outdated(false);
                                // The options are where a problem is solved.
                                if !review.can_import() {
                                    window.set_show_options(true);
                                }
                            }
                        }
                        Err(error) => {
                            (ui.import_status, ui.import_error) =
                                failure_texts(&error, "The source cannot be imported.");
                        }
                    }
                    if let Some(window) = import_weak.upgrade() {
                        refresh_import(&window, &ui, theme, &uri);
                    }
                });
            });
        }
    });
    import.on_import_requested({
        let import_weak = import_weak.clone();
        let state = Arc::clone(&state);
        let runtime = Arc::clone(&runtime);
        let selection = Arc::clone(&selection);
        let refresh_inventory = Arc::clone(&refresh_inventory);
        let activity = activity.clone();
        move || {
            let Some(window) = import_weak.upgrade() else {
                return;
            };
            let (_, _, uri, theme) = selection();
            let control = SharedControl::new();
            let inspect = {
                let mut ui = lock_portability(&state);
                if ui.import_busy {
                    return;
                }
                ui.import_busy = true;
                ui.import_progress = 0;
                ui.import_status = "Importing…".into();
                ui.import_error.clear();
                ui.import_control = Some(control.clone());
                refresh_import(&window, &ui, theme, &uri);
                inspect_request(&ui)
            };
            poll_import(import_weak.clone(), control.clone());
            let operation = activity.begin("Import", window.get_source_path().as_str());
            operation.cancel_with({
                let control = control.clone();
                move || control.cancel()
            });
            let state = Arc::clone(&state);
            let runtime = Arc::clone(&runtime);
            let import_weak = import_weak.clone();
            let refresh_inventory = Arc::clone(&refresh_inventory);
            thread::spawn(move || {
                // The button below the reviewed plan is the confirmation.
                let request = ImportRequest {
                    inspect: inspect.clone(),
                    confirmed: true,
                };
                let result = runtime
                    .connect_hypervisor(&uri)
                    .and_then(|_| runtime.import_vm(request, &control));
                match &result {
                    Ok(outcome) => operation.succeed(&format!(
                        "{} was imported and checked. {}",
                        outcome.summary.name,
                        outcome.notes.join(" ")
                    )),
                    Err(error) => operation.record_error(error),
                }
                finish_progress(&control, result.as_ref().err());
                // Show what is already done, so that the next attempt is clear.
                let review = result
                    .is_err()
                    .then(|| runtime.inspect_import(inspect).ok())
                    .flatten();
                let _ = slint::invoke_from_event_loop(move || {
                    let mut ui = lock_portability(&state);
                    ui.import_busy = false;
                    ui.import_control = None;
                    match result {
                        Ok(outcome) => {
                            ui.import_step = 2;
                            ui.import_progress = 100;
                            ui.import_unfinished = None;
                            ui.import_can_import = false;
                            ui.import_status = format!(
                                "{} is ready. It is powered off; start it from the main window.",
                                outcome.summary.name
                            );
                            ui.import_review = outcome
                                .disk_paths
                                .iter()
                                .map(|path| ("Disk".into(), path.clone()))
                                .chain(outcome.notes.into_iter().map(|note| ("Note".into(), note)))
                                .collect();
                        }
                        Err(error) => {
                            if let Some(review) = review {
                                show_review(&mut ui, &review);
                            }
                            (ui.import_status, ui.import_error) =
                                failure_texts(&error, "The import did not complete.");
                        }
                    }
                    if let Some(window) = import_weak.upgrade() {
                        refresh_import(&window, &ui, theme, &uri);
                    }
                    // Refreshing reads this state again.
                    drop(ui);
                    refresh_inventory();
                });
            });
        }
    });
    import.on_discard_requested({
        let import_weak = import_weak.clone();
        let state = Arc::clone(&state);
        let runtime = Arc::clone(&runtime);
        let selection = Arc::clone(&selection);
        move || {
            let Some(window) = import_weak.upgrade() else {
                return;
            };
            let (_, _, uri, theme) = selection();
            let (folder, inspect) = {
                let mut ui = lock_portability(&state);
                let Some(folder) = ui.import_unfinished.clone().filter(|_| !ui.import_busy) else {
                    return;
                };
                ui.import_busy = true;
                ui.import_progress = 0;
                ui.import_status = "Deleting the copied files…".into();
                refresh_import(&window, &ui, theme, &uri);
                (folder, inspect_request(&ui))
            };
            let state = Arc::clone(&state);
            let runtime = Arc::clone(&runtime);
            let import_weak = import_weak.clone();
            thread::spawn(move || {
                let result = runtime
                    .connect_hypervisor(&uri)
                    .and_then(|_| runtime.discard_unfinished(&folder))
                    .and_then(|()| runtime.inspect_import(inspect));
                let _ = slint::invoke_from_event_loop(move || {
                    let mut ui = lock_portability(&state);
                    ui.import_busy = false;
                    match result {
                        Ok(review) => {
                            show_review(&mut ui, &review);
                            ui.import_status = "The copied files were deleted.".into();
                        }
                        Err(error) => {
                            ui.import_status.clear();
                            ui.import_error = error_message(&error);
                        }
                    }
                    if let Some(window) = import_weak.upgrade() {
                        refresh_import(&window, &ui, theme, &uri);
                    }
                });
            });
        }
    });
    import.on_back_requested({
        let import_weak = import_weak.clone();
        let state = Arc::clone(&state);
        let selection = Arc::clone(&selection);
        move || {
            let mut ui = lock_portability(&state);
            if ui.import_busy || ui.import_step == 0 {
                return;
            }
            if let Some(window) = import_weak.upgrade() {
                read_import_options(&window, &mut ui);
                ui.import_step = 0;
                ui.import_can_import = false;
                ui.import_error.clear();
                ui.import_status.clear();
                let (_, _, uri, theme) = selection();
                refresh_import(&window, &ui, theme, &uri);
            }
        }
    });
    import.on_cancel_requested({
        let state = Arc::clone(&state);
        move || {
            if let Some(control) = lock_portability(&state).import_control.clone() {
                control.cancel();
            }
        }
    });
    import.on_close_requested({
        let import_weak = import_weak.clone();
        move || {
            if let Some(window) = import_weak.upgrade() {
                let _ = window.hide();
            }
        }
    });

    export.on_browse_destination({
        let export_weak = export_weak.clone();
        move || {
            let export_weak = export_weak.clone();
            browse(Pick::Folder, move |picked| {
                let Some(window) = export_weak.upgrade() else {
                    return;
                };
                match picked {
                    Ok(Some(path)) => {
                        window.set_destination(path.into());
                        window.set_error_text("".into());
                    }
                    Ok(None) => {}
                    Err(error) => window.set_error_text(error.into()),
                }
            });
        }
    });
    export.on_export_requested({
        let export_weak = export_weak.clone();
        let state = Arc::clone(&state);
        let runtime = Arc::clone(&runtime);
        let selection = Arc::clone(&selection);
        let activity = activity.clone();
        move || {
            let Some(window) = export_weak.upgrade() else {
                return;
            };
            let theme = selection().3;
            let Some((id, name, uri)) = lock_portability(&state).export_source.clone() else {
                window.set_error_text("Select a virtual machine to export.".into());
                return;
            };
            let control = SharedControl::new();
            {
                let mut ui = lock_portability(&state);
                ui.export_kind_index = window.get_kind_index();
                ui.export_destination = window.get_destination().to_string();
                ui.export_convert_index = window.get_convert_index();
                ui.export_busy = true;
                ui.export_progress = 0;
                ui.export_status = "Exporting…".into();
                ui.export_error.clear();
                ui.export_warning.clear();
                ui.export_control = Some(control.clone());
                refresh_export(&window, &ui, theme);
            }
            poll_export(export_weak.clone(), control.clone());
            let operation = activity.begin("Export", &name);
            operation.cancel_with({
                let control = control.clone();
                move || control.cancel()
            });
            let state = Arc::clone(&state);
            let runtime = Arc::clone(&runtime);
            let export_weak = export_weak.clone();
            let selection = Arc::clone(&selection);
            thread::spawn(move || {
                let request = {
                    let ui = lock_portability(&state);
                    ExportRequest {
                        vm_id: VmId::new(id),
                        destination: ui.export_destination.clone(),
                        kind: export_kind(ui.export_kind_index),
                        disks: ui
                            .export_disks
                            .iter()
                            .map(|disk| ExportDiskChoice {
                                path: disk.path.to_string(),
                                include: disk.included,
                            })
                            .collect(),
                        convert_format: match ui.export_convert_index {
                            1 => Some(DiskFormat::Qcow2),
                            2 => Some(DiskFormat::Raw),
                            _ => None,
                        },
                        passthrough: Vec::new(),
                        // The window explains the export, and the button starts it.
                        confirmed: true,
                    }
                };
                let result = runtime
                    .connect_hypervisor(&uri)
                    .and_then(|_| runtime.export_vm(request, &control));
                match &result {
                    Ok(outcome) if outcome.warnings.is_empty() => {
                        operation.succeed(&format!("Exported {name} to {}.", outcome.package_path));
                    }
                    Ok(outcome) => operation.warn(&format!(
                        "Exported {name} to {}. {}",
                        outcome.package_path,
                        outcome.warnings.join(" ")
                    )),
                    Err(error) => operation.record_error(error),
                }
                finish_progress(&control, result.as_ref().err());
                let _ = slint::invoke_from_event_loop(move || {
                    let mut ui = lock_portability(&state);
                    ui.export_busy = false;
                    ui.export_control = None;
                    match result {
                        Ok(outcome) => {
                            ui.export_status = format!(
                                "Exported to {}. {}",
                                outcome.package_path, outcome.checked
                            );
                            ui.export_progress = 100;
                            ui.export_error.clear();
                            ui.export_warning = outcome.warnings.join("\n");
                        }
                        Err(error) => {
                            (ui.export_status, ui.export_error) =
                                failure_texts(&error, "The export did not complete.");
                        }
                    }
                    if let Some(window) = export_weak.upgrade() {
                        refresh_export(&window, &ui, selection().3);
                    }
                });
            });
        }
    });
    export.on_disk_toggled({
        let state = Arc::clone(&state);
        move |index, included| {
            if let Some(disk) = lock_portability(&state)
                .export_disks
                .get_mut(index.max(0) as usize)
            {
                disk.included = included;
            }
        }
    });
    export.on_discard_requested({
        let export_weak = export_weak.clone();
        let state = Arc::clone(&state);
        let runtime = Arc::clone(&runtime);
        let selection = Arc::clone(&selection);
        move || {
            let Some(window) = export_weak.upgrade() else {
                return;
            };
            let theme = selection().3;
            let (folder, uri) = {
                let mut ui = lock_portability(&state);
                let (Some(folder), Some((_, _, uri)), false) = (
                    unfinished_export(&ui),
                    ui.export_source.clone(),
                    ui.export_busy,
                ) else {
                    return;
                };
                ui.export_busy = true;
                ui.export_progress = 0;
                ui.export_status = "Deleting the unfinished export…".into();
                refresh_export(&window, &ui, theme);
                (folder, uri)
            };
            let state = Arc::clone(&state);
            let runtime = Arc::clone(&runtime);
            let export_weak = export_weak.clone();
            thread::spawn(move || {
                let result = runtime
                    .connect_hypervisor(&uri)
                    .and_then(|_| runtime.discard_unfinished(&folder));
                let _ = slint::invoke_from_event_loop(move || {
                    let mut ui = lock_portability(&state);
                    ui.export_busy = false;
                    ui.export_error = result.as_ref().err().map(error_message).unwrap_or_default();
                    ui.export_status = match result {
                        Ok(()) => "The unfinished export was deleted.".into(),
                        Err(_) => String::new(),
                    };
                    if let Some(window) = export_weak.upgrade() {
                        refresh_export(&window, &ui, theme);
                    }
                });
            });
        }
    });
    export.on_cancel_requested({
        let state = Arc::clone(&state);
        move || {
            if let Some(control) = lock_portability(&state).export_control.clone() {
                control.cancel();
            }
        }
    });
    export.on_close_requested({
        let export_weak = export_weak.clone();
        move || {
            if let Some(window) = export_weak.upgrade() {
                let _ = window.hide();
            }
        }
    });

    templates.on_refresh_requested({
        let templates_weak = templates_weak.clone();
        let state = Arc::clone(&state);
        let runtime = Arc::clone(&runtime);
        let selection = Arc::clone(&selection);
        move || {
            lock_portability(&state).template_error.clear();
            reload_templates(&templates_weak, &state, &runtime, &selection);
        }
    });
    templates.on_template_selected({
        let templates_weak = templates_weak.clone();
        let state = Arc::clone(&state);
        let selection = Arc::clone(&selection);
        move |index| {
            lock_portability(&state).template_index = index;
            if let Some(window) = templates_weak.upgrade() {
                let selected = selection();
                refresh_templates(&window, &lock_portability(&state), selected.3);
            }
        }
    });
    templates.on_save_from_vm({
        let templates_weak = templates_weak.clone();
        let state = Arc::clone(&state);
        let runtime = Arc::clone(&runtime);
        let selection = Arc::clone(&selection);
        let activity = activity.clone();
        move || {
            let Some(window) = templates_weak.upgrade() else {
                return;
            };
            let selected = selection();
            let Some((id, _, uri)) = lock_portability(&state).template_source.clone() else {
                window.set_error_text("Select a virtual machine before saving a template.".into());
                return;
            };
            {
                let mut ui = lock_portability(&state);
                ui.template_save_name = window.get_save_name().to_string();
                ui.template_save_workload = window.get_save_workload().to_string();
                ui.template_save_disk_gib = window.get_save_disk_size_gib();
                ui.template_busy = true;
                ui.template_error.clear();
                refresh_templates(&window, &ui, selected.3);
            }
            let operation = activity.begin("Template", window.get_save_name().as_str());
            let state = Arc::clone(&state);
            let runtime = Arc::clone(&runtime);
            let templates_weak = templates_weak.clone();
            let selection = Arc::clone(&selection);
            thread::spawn(move || {
                let (name, workload, disk_gib) = {
                    let ui = lock_portability(&state);
                    (
                        ui.template_save_name.clone(),
                        ui.template_save_workload.clone(),
                        ui.template_save_disk_gib.max(0) as u32,
                    )
                };
                let result = runtime.connect_hypervisor(&uri).and_then(|_| {
                    runtime.save_template_from_vm(&VmId::new(id), &name, &workload, disk_gib)
                });
                match &result {
                    Ok(template) => {
                        operation.succeed(&format!("Saved template {}.", template.name));
                    }
                    Err(error) => operation.record_error(error),
                }
                let _ = slint::invoke_from_event_loop(move || {
                    let mut ui = lock_portability(&state);
                    ui.template_busy = false;
                    match result {
                        Ok(template) => {
                            ui.template_status = format!("Saved template {}.", template.name);
                            ui.template_error.clear();
                            ui.template_selected_id = Some(template.id);
                            ui.template_save_name.clear();
                        }
                        Err(error) => {
                            ui.template_status.clear();
                            ui.template_error = error_message(&error);
                        }
                    }
                    drop(ui);
                    reload_templates(&templates_weak, &state, &runtime, &selection);
                });
            });
        }
    });
    templates.on_save_template({
        let templates_weak = templates_weak.clone();
        let state = Arc::clone(&state);
        let runtime = Arc::clone(&runtime);
        let selection = Arc::clone(&selection);
        let activity = activity.clone();
        move || {
            let Some(window) = templates_weak.upgrade() else {
                return;
            };
            let original = selected_template(&lock_portability(&state)).cloned();
            let Some(original) = original else {
                return;
            };
            let template = template_from_window(&window, &original);
            let result = runtime.save_template(&template);
            let operation = activity.begin("Template", &original.name);
            match &result {
                Ok(()) => operation.succeed(&format!("Updated template {}.", template.name)),
                Err(error) => operation.record_error(error),
            }
            match result {
                Ok(()) => {
                    let mut ui = lock_portability(&state);
                    ui.template_status = format!("Updated template {}.", template.name);
                    ui.template_error.clear();
                    ui.template_selected_id = Some(template.id);
                }
                Err(error) => {
                    // Reloading would discard the edits that need correcting.
                    let mut ui = lock_portability(&state);
                    ui.template_status.clear();
                    ui.template_error = error_message(&error);
                    window.set_status_text("".into());
                    window.set_error_text(ui.template_error.as_str().into());
                    return;
                }
            }
            reload_templates(&templates_weak, &state, &runtime, &selection);
        }
    });
    templates.on_create_from_template({
        let templates_weak = templates_weak.clone();
        let state = Arc::clone(&state);
        let runtime = Arc::clone(&runtime);
        let selection = Arc::clone(&selection);
        let refresh_inventory = Arc::clone(&refresh_inventory);
        let activity = activity.clone();
        move || {
            let Some(window) = templates_weak.upgrade() else {
                return;
            };
            let selected = selection();
            let Some(template) = selected_template(&lock_portability(&state)).cloned() else {
                return;
            };
            {
                let mut ui = lock_portability(&state);
                ui.template_create_name = window.get_create_name().to_string();
                ui.template_create_confirmed = window.get_create_confirmed();
                // The new machine uses the stored template, not the open form.
                if template_from_window(&window, &template) != template {
                    let message = "The template has unsaved changes. Save them first, or select the template again to discard them.";
                    window.set_status_text("".into());
                    window.set_error_text(message.into());
                    return;
                }
                if !ui.template_create_confirmed {
                    ui.template_error =
                        "Confirm creating a virtual machine from this template.".into();
                    refresh_templates(
                        &window,
                        &ui,
                        selected.3,
);
                    return;
                }
                ui.template_busy = true;
                ui.template_status = "Creating a virtual machine from the template…".into();
                ui.template_error.clear();
                refresh_templates(
                    &window,
                    &ui,
                    selected.3,
);
            }
            let operation = activity.begin("Create", window.get_create_name().as_str());
            let state = Arc::clone(&state);
            let runtime = Arc::clone(&runtime);
            let templates_weak = templates_weak.clone();
            let selection = Arc::clone(&selection);
            let refresh_inventory = Arc::clone(&refresh_inventory);
            thread::spawn(move || {
                let (name, uri) = {
                    let ui = lock_portability(&state);
                    (ui.template_create_name.clone(), selection().2)
                };
                let result = runtime
                    .connect_hypervisor(&uri)
                    .and_then(|_| runtime.create_vm_from_template(&template.id, &name, true));
                match &result {
                    Ok(outcome) => operation.succeed(&format!(
                        "Created {} from template {}.",
                        outcome.summary.name, template.name
                    )),
                    Err(error) => operation.record_error(error),
                }
                let _ = slint::invoke_from_event_loop(move || {
                    let mut ui = lock_portability(&state);
                    ui.template_busy = false;
                    match result {
                        Ok(outcome) => {
                            ui.template_status =
                                format!("Created {} from the template.", outcome.summary.name);
                            ui.template_error.clear();
                            ui.template_create_confirmed = false;
                        }
                        Err(error) => {
                            ui.template_status.clear();
                            ui.template_error = error_message(&error);
                        }
                    }
                    if let Some(window) = templates_weak.upgrade() {
                        let selected = selection();
                        refresh_templates(
                            &window,
                            &ui,
                            selected.3,
);
                    }
                    // Refreshing reads this state again.
                    drop(ui);
                    refresh_inventory();
                });
            });
        }
    });
    templates.on_delete_template({
        let templates_weak = templates_weak.clone();
        let state = Arc::clone(&state);
        let runtime = Arc::clone(&runtime);
        let selection = Arc::clone(&selection);
        let activity = activity.clone();
        move || {
            let Some(window) = templates_weak.upgrade() else {
                return;
            };
            let confirmed = window.get_delete_confirmed();
            let Some(template) = selected_template(&lock_portability(&state)).cloned() else {
                return;
            };
            let result = runtime.delete_template(DeleteTemplateRequest {
                id: template.id,
                confirmed,
            });
            let operation = activity.begin("Template", &template.name);
            match &result {
                Ok(()) => operation.succeed(&format!("Deleted template {}.", template.name)),
                Err(error) => operation.record_error(error),
            }
            match result {
                Ok(()) => {
                    let mut ui = lock_portability(&state);
                    ui.template_status = format!("Deleted template {}.", template.name);
                    ui.template_error.clear();
                    ui.template_index = -1;
                    ui.template_delete_confirmed = false;
                }
                Err(error) => {
                    let mut ui = lock_portability(&state);
                    ui.template_status.clear();
                    ui.template_error = error_message(&error);
                }
            }
            reload_templates(&templates_weak, &state, &runtime, &selection);
        }
    });
    templates.on_close_requested({
        let templates_weak = templates_weak.clone();
        move || {
            if let Some(window) = templates_weak.upgrade() {
                let _ = window.hide();
            }
        }
    });

    preferences.on_automation_enabled_changed({
        let preferences_weak = preferences_weak.clone();
        let state = Arc::clone(&state);
        let runtime = Arc::clone(&runtime);
        move |enabled| {
            let mut store = runtime.load_automation().unwrap_or_default();
            store.enabled = enabled;
            if !enabled {
                store.last_status = "Automation is disabled.".into();
            } else if store.last_status == "Automation is disabled." {
                store.last_status = "Automation is enabled.".into();
            }
            match runtime.save_automation(&store) {
                Ok(()) => {
                    let mut ui = lock_portability(&state);
                    ui.automation = store;
                    ui.automation_enabled = enabled;
                    ui.automation_status = ui.automation.last_status.clone();
                    ui.automation_error.clear();
                    if let Some(window) = preferences_weak.upgrade() {
                        refresh_preferences_automation(&window, &ui);
                    }
                }
                Err(error) => {
                    lock_portability(&state).automation_error = error_message(&error);
                    if let Some(window) = preferences_weak.upgrade() {
                        refresh_preferences_automation(&window, &lock_portability(&state));
                    }
                }
            }
        }
    });
    preferences.on_run_startup_automation({
        let state = Arc::clone(&state);
        let runtime = Arc::clone(&runtime);
        let window_weak = window_weak.clone();
        let preferences_weak = preferences_weak.clone();
        move || {
            maybe_run_startup_now(
                Arc::clone(&runtime),
                Arc::clone(&state),
                window_weak.clone(),
                preferences_weak.clone(),
            );
        }
    });

    settings.on_save_automation({
        let settings_weak = settings_weak.clone();
        let state = Arc::clone(&state);
        let runtime = Arc::clone(&runtime);
        move || {
            let Some(window) = settings_weak.upgrade() else {
                return;
            };
            // The machine these settings were opened for.
            let shown = lock_portability(&state).vm_automation.clone();
            if shown.vm_id.is_empty() {
                return;
            }
            let entry = VmAutomation {
                uri: shown.uri,
                vm_id: shown.vm_id,
                vm_name: shown.vm_name,
                autostart: window.get_autostart(),
                autoshutdown: window.get_autoshutdown(),
                start_order: window.get_start_order(),
                start_delay_secs: window.get_start_delay_secs().max(0) as u32,
                start_hook: window.get_start_hook().to_string(),
                stop_hook: window.get_stop_hook().to_string(),
            };
            match runtime.save_vm_automation(entry.clone()) {
                Ok(()) => {
                    let mut ui = lock_portability(&state);
                    ui.vm_automation = entry;
                    ui.automation_status = "Automation settings saved.".into();
                    ui.automation_error.clear();
                    refresh_settings_automation(&window, &ui);
                }
                Err(error) => {
                    let mut ui = lock_portability(&state);
                    ui.automation_error = error_message(&error);
                    refresh_settings_automation(&window, &ui);
                }
            }
        }
    });
}

fn maybe_run_startup_now(
    runtime: Arc<AppRuntime>,
    state: Arc<Mutex<PortabilityState>>,
    window: slint::Weak<AppWindow>,
    preferences: slint::Weak<PreferencesWindow>,
) {
    thread::spawn(move || {
        let result = runtime.run_startup_automation();
        let _ = slint::invoke_from_event_loop(move || {
            open_started_consoles(&runtime, &state, &result);
            let mut ui = lock_portability(&state);
            match result {
                Ok(_) => {
                    load_automation(&runtime, &mut ui);
                }
                Err(error) => ui.automation_error = error_message(&error),
            }
            if let Some(window) = preferences.upgrade() {
                refresh_preferences_automation(&window, &ui);
            }
            if let Some(window) = window.upgrade() {
                window.set_operation_status(if ui.automation_error.is_empty() {
                    ui.automation_status.as_str().into()
                } else {
                    ui.automation_error.as_str().into()
                });
            }
        });
    });
}

fn reload_templates(
    templates_weak: &slint::Weak<TemplatesWindow>,
    state: &Arc<Mutex<PortabilityState>>,
    runtime: &Arc<AppRuntime>,
    selection: &Arc<dyn Fn() -> (Option<String>, String, String, i32) + Send + Sync>,
) {
    match runtime.list_templates() {
        Ok(templates) => {
            let mut ui = lock_portability(state);
            ui.templates = templates;
            let selected = ui.template_selected_id.take();
            if let Some(index) = ui
                .templates
                .iter()
                .position(|template| Some(&template.id) == selected.as_ref())
            {
                ui.template_index = index as i32;
            } else if ui.template_index >= ui.templates.len() as i32 {
                ui.template_index = if ui.templates.is_empty() { -1 } else { 0 };
            }
        }
        Err(error) => {
            lock_portability(state).template_error = error_message(&error);
        }
    }
    if let Some(window) = templates_weak.upgrade() {
        let selected = selection();
        refresh_templates(&window, &lock_portability(state), selected.3);
    }
}

pub fn open_import(
    window: &ImportWindow,
    state: &Arc<Mutex<PortabilityState>>,
    uri: &str,
    theme: i32,
) {
    {
        let mut ui = lock_portability(state);
        // A running import keeps its progress and its Cancel button.
        if !ui.import_busy {
            ui.import_step = 0;
            ui.import_progress = 0;
            ui.import_review.clear();
            ui.import_can_import = false;
            ui.import_unfinished = None;
            ui.import_error.clear();
            ui.import_status.clear();
            window.set_show_options(false);
            window.set_asking_discard(false);
        }
    }
    refresh_import(window, &lock_portability(state), theme, uri);
    let _ = window.show();
}

pub fn open_export(
    window: &ExportWindow,
    runtime: &Arc<AppRuntime>,
    state: &Arc<Mutex<PortabilityState>>,
    id: &str,
    name: &str,
    uri: &str,
    theme: i32,
) {
    let source = (id.to_string(), name.to_string(), uri.to_string());
    {
        let mut ui = lock_portability(state);
        if !ui.export_busy {
            ui.export_source = Some(source.clone());
            ui.export_error.clear();
            ui.export_warning.clear();
            ui.export_disks.clear();
            if ui.export_destination.trim().is_empty() {
                ui.export_destination = default_export_folder();
            }
            window.set_asking_discard(false);
            ui.export_busy = true;
            ui.export_progress = 0;
            ui.export_status = "Loading virtual disks…".into();
            load_export_disks(
                window.as_weak(),
                Arc::clone(runtime),
                Arc::clone(state),
                source,
            );
        }
        refresh_export(window, &ui, theme);
    }
    let _ = window.show();
}

fn load_export_disks(
    window: slint::Weak<ExportWindow>,
    runtime: Arc<AppRuntime>,
    state: Arc<Mutex<PortabilityState>>,
    (id, _, uri): (String, String, String),
) {
    thread::spawn(move || {
        let disks = runtime
            .connect_hypervisor(&uri)
            .and_then(|_| runtime.vm_storage(&VmId::new(id)));
        let _ = slint::invoke_from_event_loop(move || {
            let mut ui = lock_portability(&state);
            ui.export_busy = false;
            ui.export_status = "Existing exports are never overwritten.".into();
            match disks {
                Ok(inventory) => {
                    let row =
                        |disk: &veyron_core::storage::VmDiskInfo, media: bool| ExportDiskItem {
                            label: disk_label(disk, media).into(),
                            path: disk.path.as_str().into(),
                            included: !media,
                        };
                    ui.export_disks = inventory
                        .disks
                        .iter()
                        .map(|disk| row(disk, false))
                        .chain(inventory.optical.iter().map(|disk| row(disk, true)))
                        .filter(|disk| !disk.path.is_empty() && disk.path != "unspecified")
                        .collect();
                }
                Err(error) => ui.export_error = error_message(&error),
            }
            if let Some(window) = window.upgrade() {
                refresh_export(&window, &ui, window.get_theme_index());
            }
        });
    });
}

fn disk_label(disk: &veyron_core::storage::VmDiskInfo, media: bool) -> String {
    let mut label = if media {
        format!("Installation medium in drive {} (not needed)", disk.target)
    } else {
        format!("Disk {}", disk.target)
    };
    if disk.allocation_bytes > 0 && !media {
        label.push_str(&format!(
            ", {} of data",
            veyron_core::storage::format_bytes(disk.allocation_bytes)
        ));
    }
    label
}

fn export_kind(index: i32) -> ExportKind {
    if index == 1 {
        ExportKind::Definition
    } else {
        ExportKind::Complete
    }
}

/// A suggestion that the user can change. The export creates the folder.
fn default_export_folder() -> String {
    std::env::var("HOME")
        .map(|home| format!("{home}/Veyron Exports"))
        .unwrap_or_default()
}

/// The folder of an export of this machine that was interrupted.
fn unfinished_export(state: &PortabilityState) -> Option<String> {
    let (_, name, _) = state.export_source.as_ref()?;
    let folder = Path::new(state.export_destination.trim()).join(format!("{name}-export.partial"));
    folder.is_dir().then(|| folder.display().to_string())
}

/// The pool that new machines of this connection use as well.
fn default_pool(pools: &[String]) -> i32 {
    ["default", "veyron"]
        .iter()
        .find_map(|wanted| pools.iter().position(|pool| pool == wanted))
        .unwrap_or(0) as i32
}

fn read_import_options(window: &ImportWindow, ui: &mut PortabilityState) {
    ui.import_name = window.get_vm_name().trim().to_string();
    ui.import_pool_index = window.get_pool_index();
    ui.import_destination = window.get_destination_dir().trim().to_string();
    ui.import_format_index = window.get_dest_format_index();
    ui.import_copy_disks = window.get_copy_disks();
    ui.import_new_identity = window.get_generate_new_identity();
}

fn show_review(ui: &mut PortabilityState, review: &ImportReview) {
    ui.import_step = 1;
    ui.import_name.clone_from(&review.name);
    ui.import_can_import = review.can_import();
    ui.import_review = review.review_entries();
    ui.import_unfinished = (!review.completed.is_empty()).then(|| review.destination.clone());
    ui.import_status = if !review.can_import() {
        "Something has to be solved before the import can start.".into()
    } else if review.completed.is_empty() {
        "Ready to import. Nothing has been changed yet.".into()
    } else {
        format!(
            "Ready to continue. {} of {} disks are already done.",
            review.completed.len(),
            review.disks.len()
        )
    };
    ui.import_error = review
        .conflicts
        .iter()
        .map(|conflict| {
            format!(
                "The {} {} is already used by {}.",
                conflict.kind, conflict.value, conflict.existing
            )
        })
        .chain(review.problems.iter().cloned())
        .collect::<Vec<_>>()
        .join("\n");
}

/// Stops the thread that shows the progress. The worker shows the result.
fn finish_progress(control: &SharedControl, error: Option<&Error>) {
    control.report(veyron_core::portability::OperationProgress {
        stage: "done".into(),
        message: String::new(),
        percent: if error.is_none() { 100 } else { 0 },
        finished: true,
        error: error.map(error_message),
    });
}

pub fn open_templates(
    window: &TemplatesWindow,
    runtime: &Arc<AppRuntime>,
    state: &Arc<Mutex<PortabilityState>>,
    source: Option<(String, String, String)>,
    theme: i32,
) {
    let templates = runtime.list_templates();
    {
        let mut ui = lock_portability(state);
        ui.template_error.clear();
        if !ui.template_busy {
            ui.template_status.clear();
            if ui.template_source != source {
                ui.template_save_disk_gib = DEFAULT_DISK_SIZE_GIB as i32;
                if let Some(source) = &source {
                    load_template_disk_size(
                        window.as_weak(),
                        Arc::clone(runtime),
                        Arc::clone(state),
                        source.clone(),
                    );
                }
            }
            ui.template_source = source;
        }
        match templates {
            Ok(templates) => {
                ui.templates = templates;
                if ui.template_index >= ui.templates.len() as i32 {
                    ui.template_index = -1;
                }
                if ui.template_index < 0 && !ui.templates.is_empty() {
                    ui.template_index = 0;
                }
            }
            Err(error) => ui.template_error = error_message(&error),
        }
        refresh_templates(window, &ui, theme);
    }
    let _ = window.show();
}

/// Suggest the size of the source disk for a new template.
fn load_template_disk_size(
    window: slint::Weak<TemplatesWindow>,
    runtime: Arc<AppRuntime>,
    state: Arc<Mutex<PortabilityState>>,
    source: (String, String, String),
) {
    thread::spawn(move || {
        let storage = runtime
            .connect_hypervisor(&source.2)
            .and_then(|_| runtime.vm_storage(&VmId::new(source.0.clone())));
        let Some(capacity) = storage
            .ok()
            .and_then(|storage| storage.disks.first().map(|disk| disk.capacity_bytes))
        else {
            return;
        };
        let _ = slint::invoke_from_event_loop(move || {
            let mut ui = lock_portability(&state);
            if ui.template_source.as_ref() != Some(&source) {
                return;
            }
            ui.template_save_disk_gib = disk_size_gib(capacity) as i32;
            if let Some(window) = window.upgrade() {
                window.set_save_disk_size_gib(ui.template_save_disk_gib);
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_complete_export_is_what_the_window_offers_first() {
        let state = PortabilityState::default();
        assert_eq!(export_kind(state.export_kind_index), ExportKind::Complete);
        assert!(state.import_copy_disks);
        assert!(!state.import_new_identity);
    }

    #[test]
    fn the_usual_pool_is_the_default() {
        let pools = |names: &[&str]| names.iter().map(ToString::to_string).collect::<Vec<_>>();
        assert_eq!(default_pool(&pools(&["iso", "veyron", "default"])), 2);
        assert_eq!(default_pool(&pools(&["iso", "veyron"])), 1);
        assert_eq!(default_pool(&pools(&["iso"])), 0);
        assert_eq!(default_pool(&[]), 0);
    }

    #[test]
    fn only_an_interrupted_export_of_this_machine_can_continue() {
        let folder = std::env::temp_dir().join(format!("veyron-export-ui-{}", std::process::id()));
        std::fs::create_dir_all(folder.join("vm-export.partial")).unwrap();
        let mut state = PortabilityState {
            export_destination: folder.display().to_string(),
            export_source: Some(("id".into(), "vm".into(), "test:///default".into())),
            ..PortabilityState::default()
        };
        assert!(unfinished_export(&state).is_some());
        state.export_source = Some(("id".into(), "other".into(), "test:///default".into()));
        assert!(unfinished_export(&state).is_none());
        let _ = std::fs::remove_dir_all(&folder);
    }
}
