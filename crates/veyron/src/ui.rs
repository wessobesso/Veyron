use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use veyron_core::ids::VmId;
use veyron_core::inventory::{visible_vm_indices, InventoryQuery, VmSortKey, VmStateFilter};
use veyron_core::prefs::{load_preferences, save_preferences, AppPreferences};
use veyron_core::vm::{LifecycleOp, VmPowerState, VmSummary};
use veyron_core::{AppRuntime, StartMode};

use crate::activity::{failure_texts, Activity};
use crate::clone_form::{
    disk_entries as clone_disk_entries, disk_lines, disk_targets,
    kind_from_index as clone_kind_from_index, linked_supported, suggested_name,
};
use crate::console_ui::{Consoles, Machine};
use crate::file_dialog::{browse, open_page, Pick};
use crate::gpu_ui::GpuManagerWindow;
use crate::network::{
    attachment_from_index, mode_from_index, mode_index, model_from_index, network_details,
    network_entries, nic_draft_from, nic_entries,
};
use crate::portability_ui::{
    bind_portability_windows, load_automation, load_vm_automation, maybe_run_startup, open_export,
    open_import, open_templates, refresh_preferences_automation, refresh_settings_automation,
    run_shutdown_on_quit, PortabilityState,
};
use crate::session::{
    details_entries, error_message, guest_entries, lifecycle_actions, machine_row,
    placeholder_details, preview_inventory, ConnectionChoice, MachineRow, ThemeChoice,
};
use crate::settings::{firmware_status, hardware_notes, host_usb_entries, SettingsDraft};
use crate::snapshots::{
    inventory_banner, kind_from_index as snapshot_kind_from_index, restore_confirmation,
    snapshot_details, snapshot_entries,
};
use crate::state_lock::StateGuard;
use crate::storage::{
    attached_media, cd_bus_from_index, disk_bus_from_index, disk_entries, format_from_index,
    host_nvme_entries, pool_entries, volume_entries,
};
use crate::wizard::{step_title, CreateDraft};
use crate::{
    AboutWindow, AppWindow, CloneWindow, ConfirmWindow, CreateWindow, DetailEntry,
    DiagnosticsWindow, ExportWindow, GpuReviewWindow, GpuWindow, HelpWindow, ImportWindow,
    NetworkWindow, NoticeWindow, OperationsWindow, PreferencesWindow, SettingsWindow, SnapshotItem,
    StorageWindow, TemplatesWindow, VmListItem,
};

#[derive(Clone, Copy)]
enum ConfirmKind {
    ForceStop,
    RemoveVm,
    DiscardSavedState,
    DeleteVolume,
    DeleteNetwork,
    DetachNic,
    AttachLiveNic,
    DetachDisk,
    RestoreSnapshot,
    DeleteSnapshot,
}

struct UiState {
    runtime: Arc<AppRuntime>,
    /// Every VM of the connection, as last reported.
    inventory: Vec<VmSummary>,
    /// Rows shown in the list, after search, filter, and sort.
    machines: Vec<MachineRow>,
    inventory_query: InventoryQuery,
    selected_index: i32,
    selected_id: Option<String>,
    details: Vec<(String, String)>,
    /// The machine that can only start with a GPU from DynamicGPU.
    starts_with_gpu: Option<String>,
    connection: ConnectionChoice,
    theme: ThemeChoice,
    preview: bool,
    busy: bool,
    generation: u64,
    inventory_message: String,
    select_on_load: Option<i32>,
    create_draft: CreateDraft,
    create_busy: bool,
    create_status: String,
    create_error: String,
    create_step: i32,
    lifecycle_busy: bool,
    operation_status: String,
    settings_draft: Option<SettingsDraft>,
    settings_busy: bool,
    settings_status: String,
    settings_error: String,
    settings_category: i32,
    settings_review: Vec<(String, String)>,
    settings_host_usb: Vec<veyron_core::usb::HostUsbDevice>,
    settings_hardware: Option<veyron_core::hardware::HostHardwareCapabilities>,
    settings_selected_host_usb: i32,
    settings_selected_assigned_usb: i32,
    open_settings_on_load: bool,
    storage_pools: Vec<veyron_core::storage::StoragePoolSummary>,
    storage_volumes: Vec<veyron_core::storage::StorageVolumeSummary>,
    storage_vm: Option<veyron_core::storage::VmStorageInventory>,
    storage_host_nvme: Vec<veyron_core::storage::HostNvmeNamespace>,
    storage_selected_pool: i32,
    storage_selected_volume: i32,
    storage_selected_disk: i32,
    storage_selected_optical: i32,
    storage_volume_name: String,
    storage_volume_size_gib: i32,
    storage_volume_format_index: i32,
    storage_resize_size_gib: i32,
    storage_create_confirmed: bool,
    storage_disk_bus_index: i32,
    storage_cd_bus_index: i32,
    storage_iso_path: String,
    storage_busy: bool,
    storage_status: String,
    storage_error: String,
    storage_open: bool,
    confirm_kind: ConfirmKind,
    /// What the open confirmation is about, see `confirm_subject`.
    confirm_subject: Vec<String>,
    removal_preview: Option<veyron_core::vm::VmRemovalPreview>,
    open_storage_on_load: bool,
    networks: Vec<veyron_core::network::VirtualNetworkSummary>,
    host_bridges: Vec<veyron_core::network::HostBridge>,
    network_nics: Option<veyron_core::network::VmNicInventory>,
    network_nic_draft: Vec<veyron_core::network::VmNicInfo>,
    network_review: Vec<(String, String)>,
    network_selected: i32,
    network_selected_nic: i32,
    network_name: String,
    network_mode_index: i32,
    network_subnet: String,
    network_prefix: i32,
    network_dhcp_enabled: bool,
    network_dhcp_start: String,
    network_dhcp_end: String,
    network_reservation_mac: String,
    network_reservation_ip: String,
    network_dns_forwarder: String,
    network_bridge_index: i32,
    network_confirmed: bool,
    nic_attachment_index: i32,
    nic_model_index: i32,
    nic_source_index: i32,
    nic_mac: String,
    nic_confirmed: bool,
    network_busy: bool,
    network_status: String,
    network_error: String,
    network_open: bool,
    open_network_on_load: bool,
    network_window: slint::Weak<NetworkWindow>,
    snapshots: Option<veyron_core::snapshot::SnapshotInventory>,
    selected_snapshot: i32,
    snapshot_name: String,
    snapshot_description: String,
    snapshot_kind_index: i32,
    snapshot_include_memory: bool,
    snapshot_rename: String,
    snapshot_busy: bool,
    snapshot_status: String,
    snapshot_error: String,
    clone_pools: Vec<veyron_core::storage::StoragePoolSummary>,
    clone_storage: Option<veyron_core::storage::VmStorageInventory>,
    /// The VM the clone dialog was opened for: identifier and name.
    clone_source: Option<(String, String)>,
    clone_name: String,
    clone_kind_index: i32,
    clone_pool_index: i32,
    clone_disk_names: String,
    clone_confirmed: bool,
    clone_busy: bool,
    clone_progress: i32,
    clone_status: String,
    clone_error: String,
    /// Set while a clone runs. Storing `true` cancels it.
    clone_cancel: Option<Arc<AtomicBool>>,
    clone_window: slint::Weak<CloneWindow>,
    portability: Arc<Mutex<PortabilityState>>,
    preferences: AppPreferences,
    activity: Activity,
    operations_window: slint::Weak<OperationsWindow>,
    diagnostics_window: slint::Weak<DiagnosticsWindow>,
    help_window: slint::Weak<HelpWindow>,
    /// Set once the windows are connected.
    gpu_window: Option<GpuManagerWindow>,
    consoles: Option<Consoles>,
}

enum WorkerResult {
    Inventory {
        generation: u64,
        summaries: Result<Vec<VmSummary>, String>,
        details: Option<(String, LoadedDetails)>,
    },
    Details {
        generation: u64,
        id: String,
        details: Result<LoadedDetails, String>,
    },
    Created {
        result: Result<(String, String), String>,
    },
    Lifecycle {
        result: Result<String, String>,
    },
    SettingsLoaded {
        result: Result<
            (
                veyron_core::vm::VmSettings,
                veyron_core::vm::VmPowerState,
                Vec<veyron_core::usb::HostUsbDevice>,
                Option<veyron_core::hardware::HostHardwareCapabilities>,
            ),
            String,
        >,
    },
    UsbDevicesLoaded {
        result: Result<Vec<veyron_core::usb::HostUsbDevice>, String>,
    },
    SettingsSaved {
        result: Result<String, String>,
    },
}

impl UiState {
    /// Select a row and forget what was loaded for the previous machine.
    fn select(&mut self, index: i32) {
        let id = usize::try_from(index)
            .ok()
            .and_then(|index| self.machines.get(index))
            .map(|machine| machine.id.clone());
        self.selected_index = if id.is_some() { index } else { -1 };
        self.change_selected_id(id);
        if self.preview {
            self.details = placeholder_details();
        }
    }

    /// Select a machine that the next inventory refresh will list.
    fn select_id(&mut self, id: String) {
        self.change_selected_id(Some(id));
    }

    fn show_details(&mut self, loaded: LoadedDetails) {
        self.details = loaded.entries;
        self.starts_with_gpu = match loaded.start {
            StartMode::WithGpu => self.selected_id.clone(),
            StartMode::Normal => None,
        };
    }

    fn change_selected_id(&mut self, id: Option<String>) {
        if self.selected_id != id {
            self.selected_id = id;
            self.details.clear();
            // Snapshot actions use the selected machine, so the list must too.
            self.snapshots = None;
            self.selected_snapshot = -1;
            self.snapshot_rename.clear();
            self.snapshot_status.clear();
            self.snapshot_error.clear();
        }
    }

    /// Remember what a confirmation is about. The main window stays usable
    /// while it is open, so the selection can change before the answer.
    fn ask_to_confirm(&mut self, kind: ConfirmKind) {
        self.confirm_subject = self.confirm_subject_now(kind);
        self.confirm_kind = kind;
    }

    /// Everything the confirmed request would act on.
    fn confirm_subject_now(&self, kind: ConfirmKind) -> Vec<String> {
        let machine = |id: Option<VmId>| id.map(|id| id.as_str().to_string());
        let target = match kind {
            ConfirmKind::ForceStop | ConfirmKind::DiscardSavedState => {
                vec![self.selected_id.clone()]
            }
            ConfirmKind::RemoveVm => vec![
                self.selected_id.clone(),
                self.removal_preview
                    .as_ref()
                    .map(|preview| preview.id.as_str().to_string()),
            ],
            ConfirmKind::RestoreSnapshot | ConfirmKind::DeleteSnapshot => vec![
                self.selected_id.clone(),
                selected_snapshot_summary(self).map(|snapshot| snapshot.name),
            ],
            ConfirmKind::DeleteVolume => {
                vec![selected_volume(self).map(|volume| volume.path.clone())]
            }
            ConfirmKind::DetachDisk => vec![
                machine(storage_machine(self)),
                selected_disk(self).map(|disk| format!("{} {}", disk.target, disk.path)),
            ],
            ConfirmKind::DeleteNetwork => {
                vec![selected_network(self).map(|network| network.name.clone())]
            }
            ConfirmKind::DetachNic => vec![
                machine(network_machine(self)),
                selected_draft_nic(self).map(|nic| format!("{} {}", nic.index, nic.mac_address)),
            ],
            ConfirmKind::AttachLiveNic => vec![machine(network_machine(self))],
        };
        std::iter::once(self.connection.uri().to_string())
            .chain(target.into_iter().map(Option::unwrap_or_default))
            .collect()
    }
}

#[track_caller]
fn lock_state(state: &Arc<Mutex<UiState>>) -> StateGuard<'_, UiState> {
    crate::state_lock::lock(state)
}

/// Run the application until the main window closes.
pub fn run(runtime: AppRuntime) -> Result<(), String> {
    let mut step = "opening the display";
    run_windows(runtime, &mut step).map_err(|error| crate::startup::describe(step, &error))
}

/// `step` names the work in progress, for the error report.
fn run_windows(runtime: AppRuntime, step: &mut &'static str) -> Result<(), slint::PlatformError> {
    crate::console_host::select_backend()?;
    let window = AppWindow::new()?;
    // Before any window is shown: the desktop matches windows to the desktop
    // entry and its icon by this id.
    slint::set_xdg_app_id(crate::app_log::APP_ID)?;
    *step = "creating the dialog windows";
    let preferences = PreferencesWindow::new()?;
    let about = AboutWindow::new()?;
    let create = CreateWindow::new()?;
    let confirm = ConfirmWindow::new()?;
    let settings = SettingsWindow::new()?;
    let storage = StorageWindow::new()?;
    let network = NetworkWindow::new()?;
    let clone = CloneWindow::new()?;
    let import = ImportWindow::new()?;
    let export = ExportWindow::new()?;
    let templates = TemplatesWindow::new()?;
    let operations = OperationsWindow::new()?;
    let diagnostics = DiagnosticsWindow::new()?;
    let help = HelpWindow::new()?;
    let gpus = GpuWindow::new()?;
    let gpu_review = GpuReviewWindow::new()?;
    let notice = NoticeWindow::new()?;
    let activity = Activity::new(&window, &operations, &notice);
    let portability = Arc::new(Mutex::new(PortabilityState::default()));

    let preview = std::env::var("VEYRON_UI_PREVIEW").ok().as_deref() == Some("1");
    let machines = if preview {
        preview_inventory()
    } else {
        Vec::new()
    };
    let selected_index = if preview && !machines.is_empty() {
        0
    } else {
        -1
    };

    let preferred = if preview {
        AppPreferences::default()
    } else {
        load_preferences()
    };
    // The environment wins over the stored preferences.
    let theme = match std::env::var("VEYRON_UI_THEME")
        .unwrap_or_else(|_| preferred.theme.clone())
        .as_str()
    {
        "light" => ThemeChoice::Light,
        "dark" => ThemeChoice::Dark,
        _ => ThemeChoice::System,
    };
    let connection = match std::env::var("VEYRON_UI_CONNECTION")
        .unwrap_or_else(|_| preferred.connection.clone())
        .as_str()
    {
        "system" => ConnectionChoice::System,
        _ => ConnectionChoice::Session,
    };

    let state = Arc::new(Mutex::new(UiState {
        inventory: Vec::new(),
        machines,
        inventory_query: InventoryQuery::default(),
        runtime: Arc::new(runtime),
        selected_index,
        selected_id: None,
        starts_with_gpu: None,
        details: if preview {
            placeholder_details()
        } else {
            Vec::new()
        },
        connection,
        theme,
        preview,
        busy: !preview,
        generation: 0,
        inventory_message: if preview {
            "Layout preview is active. These rows are not registered virtual machines.".into()
        } else {
            format!("Connecting to {}…", connection.uri())
        },
        select_on_load: std::env::var("VEYRON_UI_SELECT")
            .ok()
            .and_then(|value| value.parse::<i32>().ok()),
        create_draft: CreateDraft::default(),
        create_busy: false,
        create_status: String::new(),
        create_error: String::new(),
        create_step: 0,
        lifecycle_busy: false,
        operation_status: String::new(),
        settings_draft: None,
        settings_busy: false,
        settings_status: String::new(),
        settings_error: String::new(),
        settings_category: 0,
        settings_review: Vec::new(),
        settings_host_usb: Vec::new(),
        settings_hardware: None,
        settings_selected_host_usb: -1,
        settings_selected_assigned_usb: -1,
        open_settings_on_load: std::env::var("VEYRON_UI_OPEN_SETTINGS").ok().as_deref()
            == Some("1"),
        storage_pools: Vec::new(),
        storage_volumes: Vec::new(),
        storage_vm: None,
        storage_host_nvme: Vec::new(),
        storage_selected_pool: -1,
        storage_selected_volume: -1,
        storage_selected_disk: -1,
        storage_selected_optical: -1,
        storage_volume_name: String::new(),
        storage_volume_size_gib: 8,
        storage_volume_format_index: 0,
        storage_resize_size_gib: 16,
        storage_create_confirmed: false,
        storage_disk_bus_index: 0,
        storage_cd_bus_index: 0,
        storage_iso_path: String::new(),
        storage_busy: false,
        storage_status: String::new(),
        storage_error: String::new(),
        storage_open: false,
        confirm_kind: ConfirmKind::ForceStop,
        confirm_subject: Vec::new(),
        removal_preview: None,
        open_storage_on_load: std::env::var("VEYRON_UI_OPEN_STORAGE").ok().as_deref() == Some("1"),
        networks: Vec::new(),
        host_bridges: Vec::new(),
        network_nics: None,
        network_nic_draft: Vec::new(),
        network_review: Vec::new(),
        network_selected: -1,
        network_selected_nic: -1,
        network_name: String::new(),
        network_mode_index: 0,
        network_subnet: "192.168.140.0/24".into(),
        network_prefix: 24,
        network_dhcp_enabled: true,
        network_dhcp_start: String::new(),
        network_dhcp_end: String::new(),
        network_reservation_mac: String::new(),
        network_reservation_ip: String::new(),
        network_dns_forwarder: String::new(),
        network_bridge_index: 0,
        network_confirmed: false,
        nic_attachment_index: 0,
        nic_model_index: 0,
        nic_source_index: 0,
        nic_mac: String::new(),
        nic_confirmed: false,
        network_busy: false,
        network_status: String::new(),
        network_error: String::new(),
        network_open: false,
        open_network_on_load: std::env::var("VEYRON_UI_OPEN_NETWORK").ok().as_deref() == Some("1"),
        network_window: network.as_weak(),
        snapshots: None,
        selected_snapshot: -1,
        snapshot_name: String::new(),
        snapshot_description: String::new(),
        snapshot_kind_index: 0,
        snapshot_include_memory: false,
        snapshot_rename: String::new(),
        snapshot_busy: false,
        snapshot_status: String::new(),
        snapshot_error: String::new(),
        clone_pools: Vec::new(),
        clone_storage: None,
        clone_source: None,
        clone_name: String::new(),
        clone_kind_index: 0,
        clone_pool_index: 0,
        clone_disk_names: String::new(),
        clone_confirmed: false,
        clone_busy: false,
        clone_progress: 0,
        clone_status: String::new(),
        clone_error: String::new(),
        clone_cancel: None,
        clone_window: clone.as_weak(),
        portability: Arc::clone(&portability),
        preferences: preferred,
        activity: activity.clone(),
        operations_window: operations.as_weak(),
        diagnostics_window: diagnostics.as_weak(),
        help_window: help.as_weak(),
        gpu_window: None,
        consoles: None,
    }));
    let consoles = Consoles::new(
        Arc::clone(&lock_state(&state).runtime),
        activity.clone(),
        Arc::new({
            let state = Arc::clone(&state);
            move || {
                let ui = lock_state(&state);
                crate::console_ui::Context {
                    theme: ui.theme.index(),
                    host_key: veyron_core::vm::ConsoleHostKey::parse(
                        &ui.preferences.console_host_key,
                    ),
                    open_after_start: ui.preferences.open_console,
                }
            }
        }),
    );
    lock_state(&state).consoles = Some(consoles.clone());
    crate::portability_ui::lock_portability(&portability).consoles = Some(consoles.clone());

    if let Ok(tab) = std::env::var("VEYRON_UI_TAB") {
        if let Ok(index) = tab.parse::<i32>() {
            window.set_details_tab(index);
        }
    }

    refresh_main(&window, &lock_state(&state));
    refresh_preferences(&preferences, &lock_state(&state));
    refresh_create(&create, &lock_state(&state));
    about.set_theme_index(lock_state(&state).theme.index());
    about.set_version(env!("CARGO_PKG_VERSION").into());
    preferences.set_version(env!("CARGO_PKG_VERSION").into());
    about.set_log_path(
        crate::app_log::path()
            .map(|path| path.display().to_string())
            .unwrap_or_default()
            .into(),
    );
    confirm.set_theme_index(lock_state(&state).theme.index());
    settings.set_theme_index(lock_state(&state).theme.index());
    storage.set_theme_index(lock_state(&state).theme.index());
    refresh_storage(&storage, &lock_state(&state));
    network.set_theme_index(lock_state(&state).theme.index());
    refresh_network(&network, &lock_state(&state));
    clone.set_theme_index(lock_state(&state).theme.index());
    refresh_clone(&clone, &lock_state(&state));
    {
        let ui = lock_state(&state);
        load_automation(
            &ui.runtime,
            &mut crate::portability_ui::lock_portability(&ui.portability),
        );
        refresh_preferences_automation(
            &preferences,
            &crate::portability_ui::lock_portability(&ui.portability),
        );
    }

    bind_main_window(
        &window,
        &preferences,
        &about,
        &create,
        &confirm,
        &settings,
        &storage,
        &network,
        &clone,
        &import,
        &export,
        &templates,
        Arc::clone(&state),
    );
    bind_preferences_window(
        &window,
        &preferences,
        &about,
        &confirm,
        &settings,
        &storage,
        Arc::clone(&state),
    );
    bind_about_window(&about);
    bind_information_windows(
        &window,
        &operations,
        &diagnostics,
        &help,
        Arc::clone(&state),
    );
    bind_create_window(
        &window,
        &preferences,
        &create,
        &settings,
        Arc::clone(&state),
    );
    bind_confirm_window(
        &window,
        &preferences,
        &confirm,
        &settings,
        &storage,
        &network,
        Arc::clone(&state),
    );
    bind_clone_window(&window, &preferences, &clone, Arc::clone(&state));
    bind_settings_window(&window, &preferences, &settings, Arc::clone(&state));
    // Lives as long as the event loop, or a stopped machine keeps its GPU.
    let _gpu_watch;
    {
        let state_for_selection = Arc::clone(&state);
        let selection = Arc::new(move || {
            let ui = lock_state(&state_for_selection);
            let name = ui
                .selected_id
                .as_ref()
                .and_then(|id| ui.machines.iter().find(|machine| &machine.id == id))
                .map(|machine| machine.name.clone())
                .unwrap_or_default();
            (
                ui.selected_id.clone(),
                name,
                ui.connection.uri().to_string(),
                ui.theme.index(),
            )
        });
        let state_for_refresh = Arc::clone(&state);
        let window_weak = window.as_weak();
        let preferences_weak = preferences.as_weak();
        let settings_weak = settings.as_weak();
        let storage_weak = storage.as_weak();
        let refresh_inventory = Arc::new(move || {
            if let (Some(window), Some(preferences)) =
                (window_weak.upgrade(), preferences_weak.upgrade())
            {
                let uri = lock_state(&state_for_refresh).connection.uri().to_string();
                request_inventory(
                    &window,
                    &preferences,
                    settings_weak.clone(),
                    storage_weak.clone(),
                    Arc::clone(&state_for_refresh),
                    uri,
                );
            }
        });
        let state_for_gpus = Arc::clone(&state);
        let (gpu_window, watch) = crate::gpu_ui::bind(
            &window,
            &gpus,
            &gpu_review,
            Arc::clone(&lock_state(&state).runtime),
            activity.clone(),
            Arc::new(move || {
                let ui = lock_state(&state_for_gpus);
                crate::gpu_ui::Context {
                    uri: ui.connection.uri().to_string(),
                    theme: ui.theme.index(),
                    selected_machine: ui.selected_id.clone(),
                    preview: ui.preview,
                }
            }),
            refresh_inventory.clone(),
            consoles,
        );
        _gpu_watch = watch;
        lock_state(&state).gpu_window = Some(gpu_window);
        bind_portability_windows(
            &import,
            &export,
            &templates,
            &preferences,
            &settings,
            &window,
            Arc::clone(&lock_state(&state).runtime),
            Arc::clone(&portability),
            selection,
            refresh_inventory,
            activity.clone(),
        );
    }
    bind_storage_window(
        &window,
        &preferences,
        &confirm,
        &storage,
        Arc::clone(&state),
    );
    bind_network_window(
        &window,
        &preferences,
        &confirm,
        &network,
        Arc::clone(&state),
    );

    notice.on_close_requested({
        let notice = notice.as_weak();
        move || {
            if let Some(notice) = notice.upgrade() {
                let _ = notice.hide();
            }
        }
    });
    look_for_dynamicgpu(&state, &window.as_weak(), &preferences.as_weak());

    window.window().on_close_requested({
        let state = Arc::clone(&state);
        move || {
            prepare_to_quit(&state);
            let _ = slint::quit_event_loop();
            slint::CloseRequestResponse::HideWindow
        }
    });
    // Logging out sends SIGTERM: quit the same way as closing the window, so
    // partial copies are removed and machines shut down as configured.
    let quit_signal_timer = watch_quit_signals(Arc::clone(&state));

    *step = "showing the main window";
    crate::startup::watch_first_frame(&window);
    window.show()?;
    // The first start, and every start with a required component missing,
    // opens the System Check. It only reads; it never fixes anything itself.
    if !preview {
        let first = !lock_state(&state).preferences.system_check_seen;
        let missing = veyron_virt::collect_host_checks().iter().any(|check| {
            !check.available && check.kind == veyron_core::diagnostics::DependencyKind::Required
        });
        if first || missing {
            diagnostics.set_first_launch(first);
            window.invoke_open_diagnostics();
            if first {
                store_preferences(&state, |preferences| preferences.system_check_seen = true);
            }
        }
    }
    if std::env::var("VEYRON_UI_OPEN_PREFERENCES").ok().as_deref() == Some("1") {
        if let Ok(page) = std::env::var("VEYRON_UI_PREFS_PAGE") {
            if let Ok(index) = page.parse::<i32>() {
                preferences.set_category_index(index);
            }
        }
        preferences.show()?;
    }
    if std::env::var("VEYRON_UI_OPEN_CREATE").ok().as_deref() == Some("1") {
        if let Ok(step) = std::env::var("VEYRON_UI_CREATE_STEP") {
            if let Ok(index) = step.parse::<i32>() {
                lock_state(&state).create_step = index.clamp(0, 8);
            }
        }
        refresh_create(&create, &lock_state(&state));
        create.show()?;
    }
    if std::env::var("VEYRON_UI_OPEN_CLONE").ok().as_deref() == Some("1") {
        open_clone_window(&window.as_weak(), &clone.as_weak(), Arc::clone(&state));
    }

    if !preview {
        request_inventory(
            &window,
            &preferences,
            settings.as_weak(),
            storage.as_weak(),
            Arc::clone(&state),
            connection.uri().to_string(),
        );
    }

    let usb_refresh_timer = slint::Timer::default();
    usb_refresh_timer.start(
        slint::TimerMode::Repeated,
        std::time::Duration::from_secs(5),
        {
            let state = Arc::clone(&state);
            let settings = settings.as_weak();
            move || {
                let should_refresh = {
                    let ui = lock_state(&state);
                    !ui.preview
                        && ui.settings_category == 6
                        && !ui.settings_busy
                        && ui.settings_draft.is_some()
                };
                if should_refresh {
                    if let Some(settings) = settings.upgrade() {
                        settings.invoke_usb_refresh_requested();
                    }
                }
            }
        },
    );

    let machine_watch = watch_machines(
        &window,
        &preferences,
        settings.as_weak(),
        Arc::clone(&state),
    );

    *step = "running the event loop";
    slint::run_event_loop()?;
    drop(quit_signal_timer);
    drop(machine_watch);
    window.hide()?;
    Ok(())
}

fn bind_main_window(
    window: &AppWindow,
    preferences: &PreferencesWindow,
    about: &AboutWindow,
    create: &CreateWindow,
    confirm: &ConfirmWindow,
    settings: &SettingsWindow,
    storage: &StorageWindow,
    network: &NetworkWindow,
    clone: &CloneWindow,
    import: &ImportWindow,
    export: &ExportWindow,
    templates: &TemplatesWindow,
    state: Arc<Mutex<UiState>>,
) {
    let window_weak = window.as_weak();
    let preferences_weak = preferences.as_weak();
    let about_weak = about.as_weak();
    let create_weak = create.as_weak();
    let confirm_weak = confirm.as_weak();
    let settings_weak = settings.as_weak();
    let storage_weak = storage.as_weak();
    let network_weak = network.as_weak();

    window.on_vm_selected({
        let state = Arc::clone(&state);
        let window_weak = window_weak.clone();
        let preferences_weak = preferences_weak.clone();
        move |index| {
            lock_state(&state).select(index);
            load_selection(&window_weak, &preferences_weak, &state);
        }
    });

    window.on_move_selection({
        let state = Arc::clone(&state);
        let window_weak = window_weak.clone();
        let preferences_weak = preferences_weak.clone();
        // A held key passes many machines. Only the last one is loaded.
        let settle = slint::Timer::default();
        move |step| {
            {
                let mut ui = lock_state(&state);
                let Some(index) =
                    moved_selection(ui.selected_index, step, ui.machines.len() as i32)
                else {
                    return;
                };
                ui.select(index);
                if let Some(window) = window_weak.upgrade() {
                    refresh_main(&window, &ui);
                }
            }
            let state = Arc::clone(&state);
            let window_weak = window_weak.clone();
            let preferences_weak = preferences_weak.clone();
            settle.start(
                slint::TimerMode::SingleShot,
                std::time::Duration::from_millis(150),
                move || load_selection(&window_weak, &preferences_weak, &state),
            );
        }
    });

    window.on_dismiss_notification({
        let activity = lock_state(&state).activity.clone();
        move || activity.dismiss()
    });
    window.on_open_notification({
        let activity = lock_state(&state).activity.clone();
        move || activity.open_notice()
    });
    window.on_start_with_gpu_requested({
        let state = Arc::clone(&state);
        move || {
            let (gpus, machine) = {
                let ui = lock_state(&state);
                (ui.gpu_window.clone(), ui.selected_id.clone())
            };
            if let (Some(gpus), Some(machine)) = (gpus, machine) {
                gpus.start(machine);
            }
        }
    });
    window.on_open_dynamicgpu_settings({
        let window_weak = window_weak.clone();
        let preferences_weak = preferences_weak.clone();
        move || {
            if let (Some(window), Some(preferences)) =
                (window_weak.upgrade(), preferences_weak.upgrade())
            {
                preferences.set_category_index(GPU_PREFERENCES);
                window.invoke_open_preferences();
            }
        }
    });

    window.on_connection_changed({
        let state = Arc::clone(&state);
        let window_weak = window_weak.clone();
        let preferences_weak = preferences_weak.clone();
        let settings_weak = settings_weak.clone();
        let storage_weak = storage_weak.clone();
        move |index| {
            apply_connection(
                ConnectionChoice::from_index(index),
                &state,
                &window_weak,
                &preferences_weak,
                settings_weak.clone(),
                storage_weak.clone(),
            );
        }
    });

    window.on_search_changed({
        let state = Arc::clone(&state);
        let window_weak = window_weak.clone();
        move |text| {
            change_inventory_query(&window_weak, &state, |query| query.search = text.into());
        }
    });
    window.on_filter_changed({
        let state = Arc::clone(&state);
        let window_weak = window_weak.clone();
        move |index| {
            change_inventory_query(&window_weak, &state, |query| {
                query.filter = VmStateFilter::from_index(index);
            });
        }
    });
    window.on_sort_changed({
        let state = Arc::clone(&state);
        let window_weak = window_weak.clone();
        move |index| {
            change_inventory_query(&window_weak, &state, |query| {
                query.sort = VmSortKey::from_index(index);
            });
        }
    });
    // Opens a new connection to the same URI and reads the inventory again.
    window.on_reconnect_requested({
        let state = Arc::clone(&state);
        let window_weak = window_weak.clone();
        let preferences_weak = preferences_weak.clone();
        let settings_weak = settings_weak.clone();
        let storage_weak = storage_weak.clone();
        move || {
            let connection = {
                let ui = lock_state(&state);
                if ui.preview || ui.busy {
                    return;
                }
                ui.runtime.disconnect_hypervisor();
                ui.connection
            };
            apply_connection(
                connection,
                &state,
                &window_weak,
                &preferences_weak,
                settings_weak.clone(),
                storage_weak.clone(),
            );
        }
    });

    window.on_refresh_requested({
        let state = Arc::clone(&state);
        let window_weak = window_weak.clone();
        let preferences_weak = preferences_weak.clone();
        let settings_weak = settings_weak.clone();
        let storage_weak = storage_weak.clone();
        move || {
            if lock_state(&state).preview {
                return;
            }
            if let Some(window) = window_weak.upgrade() {
                let uri = lock_state(&state).connection.uri().to_string();
                if let Some(preferences) = preferences_weak.upgrade() {
                    request_inventory(
                        &window,
                        &preferences,
                        settings_weak.clone(),
                        storage_weak.clone(),
                        Arc::clone(&state),
                        uri,
                    );
                }
            }
        }
    });

    window.on_theme_changed({
        let state = Arc::clone(&state);
        let window_weak = window_weak.clone();
        let preferences_weak = preferences_weak.clone();
        let about_weak = about_weak.clone();
        let confirm_weak = confirm_weak.clone();
        let settings_weak = settings_weak.clone();
        move |index| {
            apply_theme(
                ThemeChoice::from_index(index),
                &state,
                &window_weak,
                &preferences_weak,
                &about_weak,
                &confirm_weak,
                &settings_weak,
            );
        }
    });

    window.on_start_requested({
        let state = Arc::clone(&state);
        let window_weak = window_weak.clone();
        let preferences_weak = preferences_weak.clone();
        let settings_weak = settings_weak.clone();
        move || {
            request_lifecycle(
                &window_weak,
                &preferences_weak,
                settings_weak.clone(),
                Arc::clone(&state),
                LifecycleOp::Start,
                false,
            );
        }
    });

    window.on_pause_requested({
        let state = Arc::clone(&state);
        let window_weak = window_weak.clone();
        let preferences_weak = preferences_weak.clone();
        let settings_weak = settings_weak.clone();
        move || {
            request_lifecycle(
                &window_weak,
                &preferences_weak,
                settings_weak.clone(),
                Arc::clone(&state),
                LifecycleOp::Pause,
                false,
            );
        }
    });

    window.on_resume_requested({
        let state = Arc::clone(&state);
        let window_weak = window_weak.clone();
        let preferences_weak = preferences_weak.clone();
        let settings_weak = settings_weak.clone();
        move || {
            request_lifecycle(
                &window_weak,
                &preferences_weak,
                settings_weak.clone(),
                Arc::clone(&state),
                LifecycleOp::Resume,
                false,
            );
        }
    });

    window.on_shutdown_requested({
        let state = Arc::clone(&state);
        let window_weak = window_weak.clone();
        let preferences_weak = preferences_weak.clone();
        let settings_weak = settings_weak.clone();
        move || {
            request_lifecycle(
                &window_weak,
                &preferences_weak,
                settings_weak.clone(),
                Arc::clone(&state),
                LifecycleOp::Shutdown,
                false,
            );
        }
    });

    window.on_console_requested({
        let state = Arc::clone(&state);
        move || {
            open_console(&state);
        }
    });

    window.on_force_stop_requested({
        let state = Arc::clone(&state);
        let confirm_weak = confirm_weak.clone();
        move || {
            let Some(confirm) = confirm_weak.upgrade() else {
                return;
            };
            let ui = lock_state(&state);
            let Some(machine) = usize::try_from(ui.selected_index)
                .ok()
                .and_then(|index| ui.machines.get(index))
            else {
                return;
            };
            if ui.preview || ui.busy || ui.lifecycle_busy {
                return;
            }
            confirm.set_theme_index(ui.theme.index());
            confirm.invoke_apply_theme();
            confirm.set_vm_name(machine.name.as_str().into());
            confirm.set_heading(format!("Force stop {}?", machine.name).into());
            confirm.set_body(
                "Force stop immediately powers off the virtual machine. Unsaved guest work can be lost."
                    .into(),
            );
            confirm.set_note(
                "This does not change the virtual machine definition or disk contents.".into(),
            );
            confirm.set_show_delete_storage(false);
            confirm.set_delete_storage(false);
            confirm.set_confirm_label("Force Stop".into());
            drop(ui);
            lock_state(&state).ask_to_confirm(ConfirmKind::ForceStop);
            let _ = confirm.show();
        }
    });

    window.on_remove_requested({
        let state = Arc::clone(&state);
        let window_weak = window_weak.clone();
        let confirm_weak = confirm_weak.clone();
        move || {
            request_vm_removal_preview(&window_weak, &confirm_weak, Arc::clone(&state));
        }
    });

    window.on_discard_saved_requested({
        let state = Arc::clone(&state);
        let confirm_weak = confirm_weak.clone();
        move || {
            let Some(confirm) = confirm_weak.upgrade() else {
                return;
            };
            let ui = lock_state(&state);
            let Some(machine) = usize::try_from(ui.selected_index)
                .ok()
                .and_then(|index| ui.machines.get(index))
            else {
                return;
            };
            if ui.preview || ui.busy || ui.lifecycle_busy || machine.state != VmPowerState::Saved {
                return;
            }
            confirm.set_theme_index(ui.theme.index());
            confirm.invoke_apply_theme();
            confirm.set_vm_name(machine.name.as_str().into());
            confirm.set_heading(format!("Discard saved state for {}?", machine.name).into());
            confirm.set_body(
                "This permanently discards the saved guest memory and device state. The VM disk files and definition will be preserved.".into(),
            );
            confirm.set_note("The guest will return to powered off state.".into());
            confirm.set_confirm_label("Discard Saved State".into());
            confirm.set_show_delete_storage(false);
            confirm.set_delete_storage(false);
            drop(ui);
            lock_state(&state).ask_to_confirm(ConfirmKind::DiscardSavedState);
            let _ = confirm.show();
        }
    });

    window.on_open_clone({
        let state = Arc::clone(&state);
        let window_weak = window_weak.clone();
        let clone_weak = clone.as_weak();
        move || {
            open_clone_window(&window_weak, &clone_weak, Arc::clone(&state));
        }
    });

    window.on_open_import({
        let state = Arc::clone(&state);
        let import_weak = import.as_weak();
        move || {
            let Some(window) = import_weak.upgrade() else {
                return;
            };
            let ui = lock_state(&state);
            if ui.preview {
                return;
            }
            open_import(
                &window,
                &ui.portability,
                ui.connection.uri(),
                ui.theme.index(),
            );
        }
    });

    window.on_open_export({
        let state = Arc::clone(&state);
        let export_weak = export.as_weak();
        move || {
            let Some(window) = export_weak.upgrade() else {
                return;
            };
            let ui = lock_state(&state);
            let Some(id) = ui.selected_id.clone() else {
                return;
            };
            let name = ui
                .machines
                .iter()
                .find(|machine| machine.id == id)
                .map(|machine| machine.name.clone())
                .unwrap_or_default();
            open_export(
                &window,
                &ui.runtime,
                &ui.portability,
                &id,
                &name,
                ui.connection.uri(),
                ui.theme.index(),
            );
        }
    });

    window.on_open_templates({
        let state = Arc::clone(&state);
        let templates_weak = templates.as_weak();
        move || {
            let Some(window) = templates_weak.upgrade() else {
                return;
            };
            let ui = lock_state(&state);
            let selected = ui.selected_id.clone().map(|id| {
                let name = machine_name(&ui, Some(&VmId::new(id.clone())));
                (id, name, ui.connection.uri().to_string())
            });
            open_templates(
                &window,
                &ui.runtime,
                &ui.portability,
                selected,
                ui.theme.index(),
            );
        }
    });

    window.on_snapshot_selected({
        let state = Arc::clone(&state);
        let window_weak = window_weak.clone();
        move |index| {
            {
                let mut ui = lock_state(&state);
                ui.selected_snapshot = index;
                if let Some(snapshot) = selected_snapshot_summary(&ui) {
                    ui.snapshot_rename = snapshot.name.clone();
                }
            }
            if let Some(window) = window_weak.upgrade() {
                refresh_main(&window, &lock_state(&state));
            }
        }
    });

    window.on_snapshot_refresh_requested({
        let state = Arc::clone(&state);
        let window_weak = window_weak.clone();
        move || {
            if let Some(window) = window_weak.upgrade() {
                request_snapshots(&window, Arc::clone(&state));
            }
        }
    });

    window.on_details_tab_changed({
        let state = Arc::clone(&state);
        let window_weak = window_weak.clone();
        move |index| {
            if index == 1 {
                if let Some(window) = window_weak.upgrade() {
                    request_snapshots(&window, Arc::clone(&state));
                }
            }
        }
    });

    window.on_snapshot_create_requested({
        let state = Arc::clone(&state);
        let window_weak = window_weak.clone();
        let preferences_weak = preferences_weak.clone();
        move || {
            if let Some(window) = window_weak.upgrade() {
                sync_snapshot_form(&window, &state);
            }
            request_create_snapshot(&window_weak, &preferences_weak, Arc::clone(&state));
        }
    });

    window.on_snapshot_restore_requested({
        let state = Arc::clone(&state);
        let confirm_weak = confirm_weak.clone();
        move || {
            show_restore_confirmation(&confirm_weak, Arc::clone(&state));
        }
    });

    window.on_snapshot_rename_requested({
        let state = Arc::clone(&state);
        let window_weak = window_weak.clone();
        let preferences_weak = preferences_weak.clone();
        move || {
            if let Some(window) = window_weak.upgrade() {
                sync_snapshot_form(&window, &state);
            }
            request_rename_snapshot(&window_weak, &preferences_weak, Arc::clone(&state));
        }
    });

    window.on_snapshot_delete_requested({
        let state = Arc::clone(&state);
        let confirm_weak = confirm_weak.clone();
        move || {
            show_delete_snapshot_confirmation(&confirm_weak, Arc::clone(&state));
        }
    });

    window.on_open_storage({
        let state = Arc::clone(&state);
        let window_weak = window_weak.clone();
        let preferences_weak = preferences_weak.clone();
        let storage_weak = storage_weak.clone();
        move || {
            open_storage(
                &window_weak,
                &preferences_weak,
                &storage_weak,
                Arc::clone(&state),
            );
        }
    });

    window.on_open_network({
        let state = Arc::clone(&state);
        let window_weak = window_weak.clone();
        let preferences_weak = preferences_weak.clone();
        let network_weak = network_weak.clone();
        move || {
            open_network(
                &window_weak,
                &preferences_weak,
                &network_weak,
                Arc::clone(&state),
            );
        }
    });

    window.on_open_settings({
        let state = Arc::clone(&state);
        let window_weak = window_weak.clone();
        let preferences_weak = preferences_weak.clone();
        let settings_weak = settings_weak.clone();
        move || {
            request_settings(
                &window_weak,
                &preferences_weak,
                &settings_weak,
                Arc::clone(&state),
            );
        }
    });

    window.on_open_create({
        let state = Arc::clone(&state);
        let create_weak = create_weak.clone();
        move || {
            if let Some(create) = create_weak.upgrade() {
                {
                    let mut state = lock_state(&state);
                    if !state.create_busy {
                        state.create_draft = CreateDraft::default();
                        // Only looks at installed files.
                        if let Ok(host) = state.runtime.host_hardware_capabilities() {
                            state.settings_hardware = Some(host);
                        }
                        state.create_step = 0;
                        state.create_status.clear();
                        state.create_error.clear();
                    }
                }
                refresh_create(&create, &lock_state(&state));
                let _ = create.show();
            }
        }
    });

    window.on_open_preferences({
        let state = Arc::clone(&state);
        let preferences_weak = preferences_weak.clone();
        move || {
            if let Some(preferences) = preferences_weak.upgrade() {
                let ui = lock_state(&state);
                refresh_preferences(&preferences, &ui);
                preferences.set_dynamicgpu_path(ui.preferences.dynamicgpu_path.as_str().into());
                drop(ui);
                let _ = preferences.show();
            }
        }
    });

    window.on_open_about({
        let state = Arc::clone(&state);
        let about_weak = about_weak.clone();
        move || {
            if let Some(about) = about_weak.upgrade() {
                about.set_theme_index(lock_state(&state).theme.index());
                about.invoke_apply_theme();
                let _ = about.show();
            }
        }
    });

    window.on_quit_app({
        let state = Arc::clone(&state);
        move || {
            prepare_to_quit(&state);
            let _ = slint::quit_event_loop();
        }
    });
}

/// Row after moving the selection, or `None` when it does not move.
fn moved_selection(current: i32, step: i32, rows: i32) -> Option<i32> {
    if rows == 0 {
        return None;
    }
    let next = match current {
        ..0 if step < 0 => rows - 1,
        ..0 => 0,
        _ => (current + step).clamp(0, rows - 1),
    };
    (next != current).then_some(next)
}

/// Show the selected machine and load its details and snapshots.
fn load_selection(
    window_weak: &slint::Weak<AppWindow>,
    preferences_weak: &slint::Weak<PreferencesWindow>,
    state: &Arc<Mutex<UiState>>,
) {
    let Some(window) = window_weak.upgrade() else {
        return;
    };
    refresh_main(&window, &lock_state(state));
    if !lock_state(state).preview {
        request_details(&window, preferences_weak, Arc::clone(state));
        request_snapshots(&window, Arc::clone(state));
    }
}

fn bind_preferences_window(
    window: &AppWindow,
    preferences: &PreferencesWindow,
    about: &AboutWindow,
    confirm: &ConfirmWindow,
    settings: &SettingsWindow,
    storage: &StorageWindow,
    state: Arc<Mutex<UiState>>,
) {
    let window_weak = window.as_weak();
    let preferences_weak = preferences.as_weak();
    let about_weak = about.as_weak();
    let confirm_weak = confirm.as_weak();
    let settings_weak = settings.as_weak();
    let storage_weak = storage.as_weak();

    preferences.on_connection_changed({
        let state = Arc::clone(&state);
        let window_weak = window_weak.clone();
        let preferences_weak = preferences_weak.clone();
        let settings_weak = settings_weak.clone();
        let storage_weak = storage_weak.clone();
        move |index| {
            apply_connection(
                ConnectionChoice::from_index(index),
                &state,
                &window_weak,
                &preferences_weak,
                settings_weak.clone(),
                storage_weak.clone(),
            );
        }
    });

    preferences.on_theme_changed({
        let state = Arc::clone(&state);
        let window_weak = window_weak.clone();
        let preferences_weak = preferences_weak.clone();
        let about_weak = about_weak.clone();
        let confirm_weak = confirm_weak.clone();
        let settings_weak = settings_weak.clone();
        move |index| {
            apply_theme(
                ThemeChoice::from_index(index),
                &state,
                &window_weak,
                &preferences_weak,
                &about_weak,
                &confirm_weak,
                &settings_weak,
            );
        }
    });

    preferences.on_appearance_changed({
        let state = Arc::clone(&state);
        let window_weak = window_weak.clone();
        let preferences_weak = preferences_weak.clone();
        move || {
            let Some(preferences) = preferences_weak.upgrade() else {
                return;
            };
            store_preferences(&state, |stored| {
                stored.compact_ui = preferences.get_compact_ui();
                stored.large_text = preferences.get_large_text();
                stored.open_console = preferences.get_open_console();
                stored.console_host_key = veyron_core::vm::ConsoleHostKey::from_index(
                    preferences.get_console_key_index(),
                )
                .as_str()
                .into();
            });
            let consoles = lock_state(&state).consoles.clone();
            if let Some(consoles) = consoles {
                consoles.refresh_hints();
            }
            if let Some(window) = window_weak.upgrade() {
                refresh_main(&window, &lock_state(&state));
            }
        }
    });

    preferences.on_dynamicgpu_location_changed({
        let state = Arc::clone(&state);
        let window_weak = window_weak.clone();
        let preferences_weak = preferences_weak.clone();
        move |path| set_dynamicgpu_location(&path, &state, &window_weak, &preferences_weak)
    });
    preferences.on_dynamicgpu_browse({
        let state = Arc::clone(&state);
        let window_weak = window_weak.clone();
        let preferences_weak = preferences_weak.clone();
        move || {
            let state = Arc::clone(&state);
            let window_weak = window_weak.clone();
            let preferences_weak = preferences_weak.clone();
            crate::file_dialog::browse(
                crate::file_dialog::Pick::Folder,
                move |picked| match picked {
                    Ok(Some(path)) => {
                        set_dynamicgpu_location(&path, &state, &window_weak, &preferences_weak);
                    }
                    Ok(None) => {}
                    Err(error) => lock_state(&state).activity.fail("Choose folder", &error),
                },
            );
        }
    });

    preferences.on_close_requested({
        let preferences_weak = preferences.as_weak();
        move || {
            if let Some(preferences) = preferences_weak.upgrade() {
                let _ = preferences.hide();
            }
        }
    });
}

fn bind_create_window(
    window: &AppWindow,
    preferences: &PreferencesWindow,
    create: &CreateWindow,
    settings: &SettingsWindow,
    state: Arc<Mutex<UiState>>,
) {
    let window_weak = window.as_weak();
    let preferences_weak = preferences.as_weak();
    let create_weak = create.as_weak();
    let settings_weak = settings.as_weak();

    create.on_draft_changed({
        let state = Arc::clone(&state);
        let create_weak = create_weak.clone();
        move || {
            if let Some(create) = create_weak.upgrade() {
                sync_draft_from_window(&create, &state);
                refresh_create(&create, &lock_state(&state));
            }
        }
    });

    create.on_os_changed({
        let state = Arc::clone(&state);
        let create_weak = create_weak.clone();
        move || {
            if let Some(create) = create_weak.upgrade() {
                sync_draft_from_window(&create, &state);
                {
                    let mut state = lock_state(&state);
                    let host = state.settings_hardware.clone();
                    state.create_draft.apply_os_defaults(host.as_ref());
                    state.create_draft.check_media(CreateDraft::find_drivers);
                }
                refresh_create(&create, &lock_state(&state));
            }
        }
    });

    let browse_disc = |pick: Pick, choose: fn(&mut CreateDraft, String)| {
        let state = Arc::clone(&state);
        let create_weak = create_weak.clone();
        move || {
            let state = Arc::clone(&state);
            let create_weak = create_weak.clone();
            if let Some(create) = create_weak.upgrade() {
                sync_draft_from_window(&create, &state);
            }
            browse(pick, move |picked| {
                let Some(create) = create_weak.upgrade() else {
                    return;
                };
                sync_draft_from_window(&create, &state);
                {
                    let mut ui = lock_state(&state);
                    match picked {
                        Ok(Some(path)) => {
                            choose(&mut ui.create_draft, path);
                            ui.create_draft.check_media(CreateDraft::find_drivers);
                            ui.create_error.clear();
                        }
                        Ok(None) => return,
                        Err(error) => ui.create_error = error,
                    }
                }
                refresh_create(&create, &lock_state(&state));
            });
        }
    };
    create.on_browse_iso(browse_disc(Pick::Iso, |draft, path| {
        draft.iso_path = path;
        draft.use_iso = true;
    }));
    create.on_browse_drivers(browse_disc(Pick::DriverIso, |draft, path| {
        draft.driver_iso = path;
        draft.use_drivers = true;
    }));
    create.on_search_drivers({
        let state = Arc::clone(&state);
        let create_weak = create_weak.clone();
        move || {
            if let Some(create) = create_weak.upgrade() {
                sync_draft_from_window(&create, &state);
                lock_state(&state)
                    .create_draft
                    .search_drivers(CreateDraft::find_drivers);
                refresh_create(&create, &lock_state(&state));
            }
        }
    });
    create.on_open_driver_page({
        let create_weak = create_weak.clone();
        move || {
            let create_weak = create_weak.clone();
            open_page(veyron_core::windows_media::DOWNLOAD_PAGE, move |error| {
                if let Some(create) = create_weak.upgrade() {
                    create.set_error_text(error.into());
                }
            });
        }
    });

    create.on_step_selected({
        let state = Arc::clone(&state);
        let create_weak = create_weak.clone();
        move |step| {
            if let Some(create) = create_weak.upgrade() {
                sync_draft_from_window(&create, &state);
                lock_state(&state).create_step = step.clamp(0, 8);
                refresh_create(&create, &lock_state(&state));
            }
        }
    });

    create.on_back_requested({
        let state = Arc::clone(&state);
        let create_weak = create_weak.clone();
        move || {
            if let Some(create) = create_weak.upgrade() {
                sync_draft_from_window(&create, &state);
                {
                    let mut ui = lock_state(&state);
                    if ui.create_step > 0 {
                        ui.create_step -= 1;
                    }
                }
                refresh_create(&create, &lock_state(&state));
            }
        }
    });

    create.on_next_requested({
        let state = Arc::clone(&state);
        let create_weak = create_weak.clone();
        move || {
            if let Some(create) = create_weak.upgrade() {
                sync_draft_from_window(&create, &state);
                {
                    let mut ui = lock_state(&state);
                    if ui.create_step < 8 {
                        ui.create_step += 1;
                    }
                }
                refresh_create(&create, &lock_state(&state));
            }
        }
    });

    create.on_create_requested({
        let state = Arc::clone(&state);
        let window_weak = window_weak.clone();
        let preferences_weak = preferences_weak.clone();
        let create_weak = create_weak.clone();
        let settings_weak = settings_weak.clone();
        move || {
            let Some(create) = create_weak.upgrade() else {
                return;
            };
            sync_draft_from_window(&create, &state);
            request_create(
                &create,
                &window_weak,
                &preferences_weak,
                settings_weak.clone(),
                Arc::clone(&state),
            );
        }
    });

    create.on_close_requested({
        let create_weak = create.as_weak();
        move || {
            if let Some(create) = create_weak.upgrade() {
                let _ = create.hide();
            }
        }
    });
}

fn bind_confirm_window(
    window: &AppWindow,
    preferences: &PreferencesWindow,
    confirm: &ConfirmWindow,
    settings: &SettingsWindow,
    storage: &StorageWindow,
    network: &NetworkWindow,
    state: Arc<Mutex<UiState>>,
) {
    let window_weak = window.as_weak();
    let preferences_weak = preferences.as_weak();
    let confirm_weak = confirm.as_weak();
    let settings_weak = settings.as_weak();
    let storage_weak = storage.as_weak();
    let network_weak = network.as_weak();

    confirm.on_cancelled({
        let confirm_weak = confirm_weak.clone();
        move || {
            if let Some(confirm) = confirm_weak.upgrade() {
                let _ = confirm.hide();
            }
        }
    });

    confirm.on_confirmed({
        let state = Arc::clone(&state);
        let window_weak = window_weak.clone();
        let preferences_weak = preferences_weak.clone();
        let confirm_weak = confirm_weak.clone();
        let settings_weak = settings_weak.clone();
        let storage_weak = storage_weak.clone();
        let network_weak = network_weak.clone();
        move || {
            if let Some(confirm) = confirm_weak.upgrade() {
                let _ = confirm.hide();
            }
            // Release the lock first: the requests below take it again.
            let kind = {
                let ui = lock_state(&state);
                if ui.confirm_subject != ui.confirm_subject_now(ui.confirm_kind) {
                    ui.activity.fail(
                        "Confirmation",
                        "The selection changed after the question was asked, so nothing was done. Select the item and try again.",
                    );
                    return;
                }
                ui.confirm_kind
            };
            match kind {
                ConfirmKind::ForceStop => {
                    request_lifecycle(
                        &window_weak,
                        &preferences_weak,
                        settings_weak.clone(),
                        Arc::clone(&state),
                        LifecycleOp::ForceStop,
                        true,
                    );
                }
                ConfirmKind::RemoveVm => {
                    let delete_storage = confirm_weak
                        .upgrade()
                        .is_some_and(|confirm| confirm.get_delete_storage());
                    request_remove_vm(
                        &window_weak,
                        &preferences_weak,
                        settings_weak.clone(),
                        storage_weak.clone(),
                        Arc::clone(&state),
                        delete_storage,
                    );
                }
                ConfirmKind::DiscardSavedState => {
                    request_discard_saved_state(
                        &window_weak,
                        &preferences_weak,
                        settings_weak.clone(),
                        storage_weak.clone(),
                        Arc::clone(&state),
                    );
                }
                ConfirmKind::DeleteVolume => {
                    request_delete_volume(
                        &window_weak,
                        &preferences_weak,
                        &storage_weak,
                        Arc::clone(&state),
                    );
                }
                ConfirmKind::DeleteNetwork => {
                    request_delete_network(
                        &window_weak,
                        &preferences_weak,
                        &network_weak,
                        Arc::clone(&state),
                    );
                }
                ConfirmKind::DetachNic => {
                    request_detach_nic(
                        &window_weak,
                        &preferences_weak,
                        &network_weak,
                        Arc::clone(&state),
                    );
                }
                ConfirmKind::AttachLiveNic => {
                    request_attach_live_nic(
                        &window_weak,
                        &preferences_weak,
                        &network_weak,
                        Arc::clone(&state),
                    );
                }
                ConfirmKind::DetachDisk => {
                    request_detach_disk(
                        &window_weak,
                        &preferences_weak,
                        &storage_weak,
                        Arc::clone(&state),
                    );
                }
                ConfirmKind::RestoreSnapshot => {
                    request_restore_snapshot(&window_weak, &preferences_weak, Arc::clone(&state));
                }
                ConfirmKind::DeleteSnapshot => {
                    request_delete_snapshot(&window_weak, &preferences_weak, Arc::clone(&state));
                }
            }
        }
    });
}

fn bind_settings_window(
    window: &AppWindow,
    preferences: &PreferencesWindow,
    settings: &SettingsWindow,
    state: Arc<Mutex<UiState>>,
) {
    let window_weak = window.as_weak();
    let preferences_weak = preferences.as_weak();
    let settings_weak = settings.as_weak();

    settings.on_category_selected({
        let state = Arc::clone(&state);
        let settings_weak = settings_weak.clone();
        move |category| {
            if let Some(settings) = settings_weak.upgrade() {
                sync_settings_from_window(&settings, &state);
                lock_state(&state).settings_category = category.clamp(0, 10);
                if category == 8 {
                    refresh_settings_review(&state);
                }
                refresh_settings(&settings, &lock_state(&state));
            }
        }
    });

    settings.on_secure_boot_toggled({
        let state = Arc::clone(&state);
        let settings_weak = settings.as_weak();
        move || {
            if let Some(settings) = settings_weak.upgrade() {
                sync_settings_from_window(&settings, &state);
                if let Some(draft) = lock_state(&state).settings_draft.as_mut() {
                    draft.secure_boot_toggled();
                }
                refresh_settings_review(&state);
                refresh_settings(&settings, &lock_state(&state));
            }
        }
    });

    settings.on_draft_changed({
        let state = Arc::clone(&state);
        let settings_weak = settings_weak.clone();
        move || {
            if let Some(settings) = settings_weak.upgrade() {
                sync_settings_from_window(&settings, &state);
                refresh_settings_review(&state);
                refresh_settings(&settings, &lock_state(&state));
            }
        }
    });

    let browse_disc = |pick: Pick, choose: fn(&mut SettingsDraft, String)| {
        let state = Arc::clone(&state);
        let settings_weak = settings.as_weak();
        move || {
            let state = Arc::clone(&state);
            let settings_weak = settings_weak.clone();
            // The window can show another machine when the dialog closes.
            let id = |ui: &UiState| {
                ui.settings_draft
                    .as_ref()
                    .map(|draft| draft.original.id.clone())
            };
            let machine = id(&lock_state(&state));
            browse(pick, move |picked| {
                let Some(settings) = settings_weak.upgrade() else {
                    return;
                };
                if machine.is_none() || id(&lock_state(&state)) != machine {
                    return;
                }
                sync_settings_from_window(&settings, &state);
                let mut failed = None;
                match picked {
                    Ok(Some(path)) => {
                        if let Some(draft) = lock_state(&state).settings_draft.as_mut() {
                            choose(draft, path);
                        }
                    }
                    Ok(None) => return,
                    Err(error) => failed = Some(error),
                }
                refresh_settings_review(&state);
                if let Some(error) = failed {
                    lock_state(&state).settings_error = error;
                }
                refresh_settings(&settings, &lock_state(&state));
            });
        }
    };
    settings.on_browse_iso(browse_disc(Pick::Iso, |draft, path| draft.iso_path = path));
    settings.on_browse_drivers(browse_disc(Pick::DriverIso, |draft, path| {
        draft.driver_iso = path;
    }));
    let change_drivers = |change: fn(&mut SettingsDraft) -> Option<&'static str>| {
        let state = Arc::clone(&state);
        let settings_weak = settings.as_weak();
        move || {
            let Some(settings) = settings_weak.upgrade() else {
                return;
            };
            sync_settings_from_window(&settings, &state);
            let failed = lock_state(&state).settings_draft.as_mut().and_then(change);
            refresh_settings_review(&state);
            if let Some(error) = failed {
                lock_state(&state).settings_error = error.into();
            }
            refresh_settings(&settings, &lock_state(&state));
        }
    };
    settings.on_search_drivers(change_drivers(|draft| match draft.find_drivers() {
        Some(path) => {
            draft.driver_iso = path;
            None
        }
        None => Some("No driver disc was found on this computer. Download virtio-win.iso, or select the file with Browse."),
    }));
    settings.on_detach_drivers(change_drivers(|draft| {
        draft.driver_iso.clear();
        None
    }));
    settings.on_open_driver_page({
        let settings_weak = settings.as_weak();
        move || {
            let settings_weak = settings_weak.clone();
            open_page(veyron_core::windows_media::DOWNLOAD_PAGE, move |error| {
                if let Some(settings) = settings_weak.upgrade() {
                    settings.set_error_text(error.into());
                }
            });
        }
    });

    settings.on_shared_folder_selected({
        let state = Arc::clone(&state);
        let settings_weak = settings_weak.clone();
        move |index| {
            if let Some(draft) = lock_state(&state).settings_draft.as_mut() {
                draft.selected_shared_folder = index;
            }
            if let Some(settings) = settings_weak.upgrade() {
                refresh_settings(&settings, &lock_state(&state));
            }
        }
    });
    settings.on_shared_folder_add_requested({
        let state = Arc::clone(&state);
        let settings_weak = settings_weak.clone();
        move || {
            if let Some(settings) = settings_weak.upgrade() {
                sync_settings_from_window(&settings, &state);
            }
            {
                let mut ui = lock_state(&state);
                if let Some(draft) = ui.settings_draft.as_mut().filter(|draft| draft.editable) {
                    match draft.add_shared_folder() {
                        Ok(()) => {
                            ui.settings_error.clear();
                            ui.settings_status =
                                "Shared folder added to the draft. Review and save to apply."
                                    .into();
                        }
                        Err(error) => ui.settings_error = error,
                    }
                }
            }
            refresh_settings_review_after_action(&state);
            if let Some(settings) = settings_weak.upgrade() {
                refresh_settings(&settings, &lock_state(&state));
            }
        }
    });
    settings.on_shared_folder_remove_requested({
        let state = Arc::clone(&state);
        let settings_weak = settings_weak.clone();
        move || {
            if let Some(settings) = settings_weak.upgrade() {
                sync_settings_from_window(&settings, &state);
            }
            {
                let mut ui = lock_state(&state);
                let selected = ui
                    .settings_draft
                    .as_ref()
                    .map(|draft| draft.selected_shared_folder)
                    .unwrap_or(-1);
                if let Some(draft) = ui.settings_draft.as_mut().filter(|draft| draft.editable) {
                    match usize::try_from(selected)
                        .map_err(|_| "select a shared folder to remove".to_string())
                        .and_then(|index| draft.remove_shared_folder(index))
                    {
                        Ok(()) => {
                            ui.settings_error.clear();
                            ui.settings_status =
                                "Shared folder removed from the draft. Save to apply.".into();
                        }
                        Err(error) => ui.settings_error = error,
                    }
                }
            }
            refresh_settings_review_after_action(&state);
            if let Some(settings) = settings_weak.upgrade() {
                refresh_settings(&settings, &lock_state(&state));
            }
        }
    });

    settings.on_review_requested({
        let state = Arc::clone(&state);
        let settings_weak = settings_weak.clone();
        move || {
            if let Some(settings) = settings_weak.upgrade() {
                sync_settings_from_window(&settings, &state);
                refresh_settings_review(&state);
                lock_state(&state).settings_category = 8;
                refresh_settings(&settings, &lock_state(&state));
            }
        }
    });

    settings.on_save_requested({
        let state = Arc::clone(&state);
        let window_weak = window_weak.clone();
        let preferences_weak = preferences_weak.clone();
        let settings_weak = settings_weak.clone();
        move || {
            if let Some(settings) = settings_weak.upgrade() {
                sync_settings_from_window(&settings, &state);
            }
            request_save_settings(
                &window_weak,
                &preferences_weak,
                &settings_weak,
                Arc::clone(&state),
            );
        }
    });

    settings.on_close_requested({
        let state = Arc::clone(&state);
        let settings_weak = settings_weak.clone();
        move || {
            lock_state(&state).settings_category = -1;
            if let Some(settings) = settings_weak.upgrade() {
                let _ = settings.hide();
            }
        }
    });

    settings.on_usb_host_selected({
        let state = Arc::clone(&state);
        let settings_weak = settings_weak.clone();
        move |index| {
            lock_state(&state).settings_selected_host_usb = index;
            if let Some(settings) = settings_weak.upgrade() {
                refresh_settings(&settings, &lock_state(&state));
            }
        }
    });

    settings.on_usb_assigned_selected({
        let state = Arc::clone(&state);
        let settings_weak = settings_weak.clone();
        move |index| {
            lock_state(&state).settings_selected_assigned_usb = index;
            if let Some(settings) = settings_weak.upgrade() {
                refresh_settings(&settings, &lock_state(&state));
            }
        }
    });

    settings.on_usb_attach_requested({
        let state = Arc::clone(&state);
        let settings_weak = settings_weak.clone();
        move || {
            if let Some(settings) = settings_weak.upgrade() {
                sync_settings_from_window(&settings, &state);
            }
            let mut ui = lock_state(&state);
            let index = ui.settings_selected_host_usb;
            let device = usize::try_from(index)
                .ok()
                .and_then(|index| ui.settings_host_usb.get(index).cloned());
            match (ui.settings_draft.as_mut(), device) {
                (Some(draft), Some(device)) if draft.editable => match draft.attach_usb(&device) {
                    Ok(()) => {
                        ui.settings_error.clear();
                        ui.settings_status =
                            "USB device attached to the draft. Save to apply.".into();
                    }
                    Err(error) => ui.settings_error = error,
                },
                (Some(_), None) => {
                    ui.settings_error = "select a host USB device to attach".into();
                }
                _ => {
                    ui.settings_error =
                        "USB device assignment can be changed only while the virtual machine is powered off"
                            .into();
                }
            }
            drop(ui);
            refresh_settings_review_after_action(&state);
            if let Some(settings) = settings_weak.upgrade() {
                refresh_settings(&settings, &lock_state(&state));
            }
        }
    });

    settings.on_usb_detach_requested({
        let state = Arc::clone(&state);
        let settings_weak = settings_weak.clone();
        move || {
            if let Some(settings) = settings_weak.upgrade() {
                sync_settings_from_window(&settings, &state);
            }
            let mut ui = lock_state(&state);
            let index = ui.settings_selected_assigned_usb;
            match ui.settings_draft.as_mut() {
                Some(draft) if draft.editable => match usize::try_from(index)
                    .map_err(|_| "select an assigned USB device to detach".to_string())
                    .and_then(|index| draft.detach_usb(index))
                {
                    Ok(()) => {
                        ui.settings_error.clear();
                        ui.settings_status =
                            "USB device detached from the draft. Save to apply.".into();
                        ui.settings_selected_assigned_usb = -1;
                    }
                    Err(error) => ui.settings_error = error,
                },
                _ => {
                    ui.settings_error =
                        "USB device assignment can be changed only while the virtual machine is powered off"
                            .into();
                }
            }
            drop(ui);
            refresh_settings_review_after_action(&state);
            if let Some(settings) = settings_weak.upgrade() {
                refresh_settings(&settings, &lock_state(&state));
            }
        }
    });

    settings.on_usb_refresh_requested({
        let window_weak = window_weak.clone();
        let preferences_weak = preferences_weak.clone();
        let settings_weak = settings_weak.clone();
        let state = Arc::clone(&state);
        move || {
            let (uri, runtime) = {
                let mut ui = lock_state(&state);
                if ui.settings_busy {
                    return;
                }
                ui.settings_busy = true;
                ui.settings_status = "Refreshing USB devices…".into();
                (ui.connection.uri().to_string(), Arc::clone(&ui.runtime))
            };
            if let Some(settings) = settings_weak.upgrade() {
                refresh_settings(&settings, &lock_state(&state));
            }
            let window_weak = window_weak.clone();
            let preferences_weak = preferences_weak.clone();
            let settings_weak = settings_weak.clone();
            let state_for_ui = Arc::clone(&state);
            std::thread::spawn(move || {
                let result = runtime
                    .connect_hypervisor(&uri)
                    .and_then(|_| runtime.list_host_usb_devices())
                    .map_err(|error| crate::session::error_message(&error));
                let _ = slint::invoke_from_event_loop(move || {
                    apply_worker_result(
                        &state_for_ui,
                        &window_weak,
                        &preferences_weak,
                        WorkerResult::UsbDevicesLoaded { result },
                    );
                    if let Some(settings) = settings_weak.upgrade() {
                        refresh_settings(&settings, &lock_state(&state_for_ui));
                    }
                });
            });
        }
    });
}

/// Stop running copies, so that no half-written disk stays behind, and run the
/// shutdown automation.
static QUIT_SIGNAL: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);

extern "C" fn on_quit_signal(signal: libc::c_int) {
    // Only an atomic store is safe in a signal handler.
    QUIT_SIGNAL.store(signal, std::sync::atomic::Ordering::SeqCst);
}

/// Quit cleanly on SIGTERM, SIGINT, or SIGHUP. The handler only records the
/// signal; the event loop notices it within a fifth of a second.
fn watch_quit_signals(state: Arc<Mutex<UiState>>) -> slint::Timer {
    let handler = on_quit_signal as extern "C" fn(libc::c_int) as libc::sighandler_t;
    for signal in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
        // SAFETY: the handler is async-signal-safe.
        unsafe { libc::signal(signal, handler) };
    }
    let timer = slint::Timer::default();
    timer.start(
        slint::TimerMode::Repeated,
        std::time::Duration::from_millis(200),
        move || {
            let signal = QUIT_SIGNAL.swap(0, std::sync::atomic::Ordering::SeqCst);
            if signal != 0 {
                crate::app_log::write(&format!("quitting on signal {signal}"));
                prepare_to_quit(&state);
                let _ = slint::quit_event_loop();
            }
        },
    );
    timer
}

fn prepare_to_quit(state: &Arc<Mutex<UiState>>) {
    let (runtime, activity) = {
        let ui = lock_state(state);
        (Arc::clone(&ui.runtime), ui.activity.clone())
    };
    activity.cancel_copies(std::time::Duration::from_secs(20));
    run_shutdown_on_quit(&runtime);
}

fn bind_information_windows(
    window: &AppWindow,
    operations: &OperationsWindow,
    diagnostics: &DiagnosticsWindow,
    help: &HelpWindow,
    state: Arc<Mutex<UiState>>,
) {
    let activity = lock_state(&state).activity.clone();
    window.on_open_operations({
        let activity = activity.clone();
        let operations = operations.as_weak();
        let state = Arc::clone(&state);
        move || {
            if let Some(operations) = operations.upgrade() {
                operations.set_theme_index(lock_state(&state).theme.index());
                activity.publish();
                let _ = operations.show();
            }
        }
    });
    operations.on_details_requested({
        let activity = activity.clone();
        move |id| activity.open_record(id)
    });
    operations.on_clear_requested(move || activity.clear());
    operations.on_close_requested({
        let operations = operations.as_weak();
        move || {
            if let Some(operations) = operations.upgrade() {
                let _ = operations.hide();
            }
        }
    });

    window.on_open_help({
        let help = help.as_weak();
        let state = Arc::clone(&state);
        move || {
            if let Some(help) = help.upgrade() {
                help.set_theme_index(lock_state(&state).theme.index());
                let _ = help.show();
            }
        }
    });
    help.on_close_requested({
        let help = help.as_weak();
        move || {
            if let Some(help) = help.upgrade() {
                let _ = help.hide();
            }
        }
    });

    window.on_open_diagnostics({
        let diagnostics = diagnostics.as_weak();
        let state = Arc::clone(&state);
        move || {
            if let Some(diagnostics) = diagnostics.upgrade() {
                diagnostics.set_theme_index(lock_state(&state).theme.index());
                let _ = diagnostics.show();
                run_diagnostics(&diagnostics, &state);
            }
        }
    });
    diagnostics.on_refresh_requested({
        let diagnostics = diagnostics.as_weak();
        move || {
            if let Some(diagnostics) = diagnostics.upgrade() {
                run_diagnostics(&diagnostics, &state);
            }
        }
    });
    diagnostics.on_export_requested({
        let diagnostics = diagnostics.as_weak();
        move || {
            let Some(diagnostics) = diagnostics.upgrade() else {
                return;
            };
            match crate::diagnostics::export_report(diagnostics.get_report_text().as_str()) {
                Ok(path) => {
                    diagnostics.set_export_path(path.into());
                    diagnostics.set_error_text("".into());
                }
                Err(error) => diagnostics.set_error_text(error.into()),
            }
        }
    });
    diagnostics.on_close_requested({
        let diagnostics = diagnostics.as_weak();
        move || {
            if let Some(diagnostics) = diagnostics.upgrade() {
                let _ = diagnostics.hide();
            }
        }
    });
}

/// Check the host in the background and show the result.
fn run_diagnostics(window: &DiagnosticsWindow, state: &Arc<Mutex<UiState>>) {
    if window.get_busy() {
        return;
    }
    window.set_busy(true);
    window.set_status_text("Checking this computer…".into());
    window.set_error_text("".into());
    let (runtime, connection, logs) = {
        let ui = lock_state(state);
        (Arc::clone(&ui.runtime), ui.connection, ui.activity.lines())
    };
    let window = window.as_weak();
    std::thread::spawn(move || {
        let report = crate::diagnostics::collect_report(Some(&runtime), connection, &logs);
        let checks = crate::diagnostics::check_entries(&report);
        let summary = crate::diagnostics::summary(&report);
        let text = report.render();
        let _ = slint::invoke_from_event_loop(move || {
            let Some(window) = window.upgrade() else {
                return;
            };
            window.set_busy(false);
            window.set_checks(detail_model(checks));
            window.set_report_text(text.into());
            match summary {
                Ok(text) => window.set_status_text(text.into()),
                Err(text) => {
                    window.set_status_text("".into());
                    window.set_error_text(text.into());
                }
            }
        });
    });
}

/// Page of the preferences window.
const GPU_PREFERENCES: i32 = 2;

/// Remember where DynamicGPU is and look there. Empty means to search.
fn set_dynamicgpu_location(
    path: &str,
    state: &Arc<Mutex<UiState>>,
    window: &slint::Weak<AppWindow>,
    preferences: &slint::Weak<PreferencesWindow>,
) {
    let path = path.trim().to_string();
    store_preferences(state, |stored| stored.dynamicgpu_path = path.clone());
    if let Some(preferences) = preferences.upgrade() {
        preferences.set_dynamicgpu_path(path.as_str().into());
    }
    lock_state(state)
        .runtime
        .dynamic_gpu()
        .set_location((!path.is_empty()).then(|| path.into()));
    look_for_dynamicgpu(state, window, preferences);
}

/// Look for DynamicGPU in the background. Only files are read, and nothing of
/// DynamicGPU keeps running.
fn look_for_dynamicgpu(
    state: &Arc<Mutex<UiState>>,
    window: &slint::Weak<AppWindow>,
    preferences: &slint::Weak<PreferencesWindow>,
) {
    let runtime = {
        let ui = lock_state(state);
        if ui.preview {
            return;
        }
        Arc::clone(&ui.runtime)
    };
    let state = Arc::clone(state);
    let window = window.clone();
    let preferences = preferences.clone();
    std::thread::spawn(move || {
        runtime.dynamic_gpu().probe();
        let _ = slint::invoke_from_event_loop(move || {
            let ui = lock_state(&state);
            if let Some(window) = window.upgrade() {
                refresh_main(&window, &ui);
            }
            if let Some(preferences) = preferences.upgrade() {
                refresh_preferences(&preferences, &ui);
            }
        });
    });
}

/// Remember a changed preference.
fn store_preferences(state: &Arc<Mutex<UiState>>, change: impl FnOnce(&mut AppPreferences)) {
    let mut ui = lock_state(state);
    change(&mut ui.preferences);
    if ui.preview {
        return;
    }
    if let Err(error) = save_preferences(&ui.preferences) {
        ui.activity.fail("Preferences", &error_message(&error));
    }
}

fn bind_about_window(about: &AboutWindow) {
    about.on_close_requested({
        let about_weak = about.as_weak();
        move || {
            if let Some(about) = about_weak.upgrade() {
                let _ = about.hide();
            }
        }
    });
}

fn apply_connection(
    connection: ConnectionChoice,
    state: &Arc<Mutex<UiState>>,
    window_weak: &slint::Weak<AppWindow>,
    preferences_weak: &slint::Weak<PreferencesWindow>,
    settings_weak: slint::Weak<SettingsWindow>,
    storage_weak: slint::Weak<StorageWindow>,
) {
    store_preferences(state, |preferences| {
        preferences.connection = match connection {
            ConnectionChoice::Session => "session",
            ConnectionChoice::System => "system",
        }
        .into();
    });
    let preview = {
        let mut state = lock_state(state);
        state.connection = connection;
        if !state.preview {
            state.inventory.clear();
            state.machines.clear();
            state.select(-1);
            state.inventory_message = format!("Connecting to {}…", connection.uri());
            state.operation_status.clear();
        }
        state.preview
    };
    let gpus = lock_state(state).gpu_window.clone();
    if let Some(gpus) = gpus {
        gpus.connection_changed();
    }
    if let Some(window) = window_weak.upgrade() {
        refresh_main(&window, &lock_state(state));
        if !preview {
            if let Some(preferences) = preferences_weak.upgrade() {
                request_inventory(
                    &window,
                    &preferences,
                    settings_weak,
                    storage_weak,
                    Arc::clone(state),
                    connection.uri().to_string(),
                );
            }
        }
    }
    if let Some(preferences) = preferences_weak.upgrade() {
        refresh_preferences(&preferences, &lock_state(state));
    }
}

fn apply_theme(
    theme: ThemeChoice,
    state: &Arc<Mutex<UiState>>,
    window_weak: &slint::Weak<AppWindow>,
    preferences_weak: &slint::Weak<PreferencesWindow>,
    about_weak: &slint::Weak<AboutWindow>,
    confirm_weak: &slint::Weak<ConfirmWindow>,
    settings_weak: &slint::Weak<SettingsWindow>,
) {
    lock_state(state).theme = theme;
    store_preferences(state, |preferences| {
        preferences.theme = match theme {
            ThemeChoice::System => "system",
            ThemeChoice::Light => "light",
            ThemeChoice::Dark => "dark",
        }
        .into();
    });
    let (gpus, operations, diagnostics, help) = {
        let ui = lock_state(state);
        (
            ui.gpu_window.clone(),
            ui.operations_window.upgrade(),
            ui.diagnostics_window.upgrade(),
            ui.help_window.upgrade(),
        )
    };
    if let Some(gpus) = gpus {
        gpus.set_theme(theme.index());
    }
    let consoles = lock_state(state).consoles.clone();
    if let Some(consoles) = consoles {
        consoles.set_theme(theme.index());
    }
    if let Some(window) = operations {
        window.set_theme_index(theme.index());
    }
    if let Some(window) = diagnostics {
        window.set_theme_index(theme.index());
    }
    if let Some(window) = help {
        window.set_theme_index(theme.index());
    }
    if let Some(window) = window_weak.upgrade() {
        window.set_theme_index(theme.index());
        window.invoke_apply_theme();
    }
    if let Some(preferences) = preferences_weak.upgrade() {
        preferences.set_theme_index(theme.index());
        preferences.invoke_apply_theme();
    }
    if let Some(about) = about_weak.upgrade() {
        about.set_theme_index(theme.index());
        about.invoke_apply_theme();
    }
    if let Some(confirm) = confirm_weak.upgrade() {
        confirm.set_theme_index(theme.index());
        confirm.invoke_apply_theme();
    }
    if let Some(settings) = settings_weak.upgrade() {
        settings.set_theme_index(theme.index());
        settings.invoke_apply_theme();
    }
    if let Some(network) = lock_state(state).network_window.upgrade() {
        network.set_theme_index(theme.index());
        network.invoke_apply_theme();
    }
    if let Some(clone) = lock_state(state).clone_window.upgrade() {
        clone.set_theme_index(theme.index());
        clone.invoke_apply_theme();
    }
}

fn request_inventory(
    window: &AppWindow,
    preferences: &PreferencesWindow,
    settings_weak: slint::Weak<SettingsWindow>,
    storage_weak: slint::Weak<StorageWindow>,
    state: Arc<Mutex<UiState>>,
    uri: String,
) {
    let (generation, runtime, selected_id) = {
        let mut state = lock_state(&state);
        state.generation += 1;
        state.busy = true;
        state.inventory_message = format!("Refreshing inventory from {uri}…");
        (
            state.generation,
            Arc::clone(&state.runtime),
            state.selected_id.clone(),
        )
    };
    refresh_main(window, &lock_state(&state));
    refresh_preferences(preferences, &lock_state(&state));

    let window_weak = window.as_weak();
    let preferences_weak = preferences.as_weak();
    let state_for_ui = Arc::clone(&state);
    let settings_weak = settings_weak;

    std::thread::spawn(move || {
        let summaries = connect_and_list(&runtime, &uri);
        let details = match (&summaries, selected_id.as_deref()) {
            (Ok(vms), Some(id)) if vms.iter().any(|vm| vm.id.as_str() == id) => {
                load_details(&runtime, id)
                    .ok()
                    .map(|entries| (id.to_string(), entries))
            }
            _ => None,
        };
        let _ = slint::invoke_from_event_loop(move || {
            apply_worker_result(
                &state_for_ui,
                &window_weak,
                &preferences_weak,
                WorkerResult::Inventory {
                    generation,
                    summaries,
                    details,
                },
            );
            let should_open = {
                let mut ui = lock_state(&state_for_ui);
                let open = ui.open_settings_on_load && ui.selected_id.is_some();
                if open {
                    ui.open_settings_on_load = false;
                }
                open
            };
            if should_open {
                request_settings(
                    &window_weak,
                    &preferences_weak,
                    &settings_weak,
                    Arc::clone(&state_for_ui),
                );
            }
            let open_storage_now = {
                let mut ui = lock_state(&state_for_ui);
                let open = ui.open_storage_on_load;
                if open {
                    ui.open_storage_on_load = false;
                }
                open || ui.storage_open
            };
            if open_storage_now {
                open_storage(
                    &window_weak,
                    &preferences_weak,
                    &storage_weak,
                    Arc::clone(&state_for_ui),
                );
            }
            let open_network_now = {
                let mut ui = lock_state(&state_for_ui);
                let open = ui.open_network_on_load;
                if open {
                    ui.open_network_on_load = false;
                }
                open || ui.network_open
            };
            if open_network_now {
                let network_weak = lock_state(&state_for_ui).network_window.clone();
                open_network(
                    &window_weak,
                    &preferences_weak,
                    &network_weak,
                    Arc::clone(&state_for_ui),
                );
            }
        });
    });
}

fn request_details(
    window: &AppWindow,
    preferences_weak: &slint::Weak<PreferencesWindow>,
    state: Arc<Mutex<UiState>>,
) {
    let (id, generation, runtime) = {
        let state = lock_state(&state);
        let Some(id) = state.selected_id.clone() else {
            return;
        };
        (id, state.generation, Arc::clone(&state.runtime))
    };
    let window_weak = window.as_weak();
    let preferences_weak = preferences_weak.clone();
    let state_for_ui = Arc::clone(&state);

    std::thread::spawn(move || {
        let details = load_details(&runtime, &id);
        let _ = slint::invoke_from_event_loop(move || {
            apply_worker_result(
                &state_for_ui,
                &window_weak,
                &preferences_weak,
                WorkerResult::Details {
                    generation,
                    id,
                    details,
                },
            );
        });
    });
}

/// Notice what happens to machines without Veyron: a guest that goes to sleep,
/// or QEMU that stops one. This only reads. It works while the window is
/// minimized, and no console has to be open.
fn watch_machines(
    window: &AppWindow,
    preferences: &PreferencesWindow,
    settings: slint::Weak<SettingsWindow>,
    state: Arc<Mutex<UiState>>,
) -> slint::Timer {
    let window = window.as_weak();
    let preferences = preferences.as_weak();
    let seen = Arc::new(Mutex::new(crate::vm_watch::Seen::default()));
    let reading = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let timer = slint::Timer::default();
    timer.start(
        slint::TimerMode::Repeated,
        crate::vm_watch::INTERVAL,
        move || {
            use std::sync::atomic::Ordering::SeqCst;
            let (runtime, uri) = {
                let ui = lock_state(&state);
                if ui.preview {
                    return;
                }
                (Arc::clone(&ui.runtime), ui.connection.uri().to_string())
            };
            if reading.swap(true, SeqCst) {
                return;
            }
            let (window, preferences) = (window.clone(), preferences.clone());
            let (state, settings) = (Arc::clone(&state), settings.clone());
            let (seen, reading) = (Arc::clone(&seen), Arc::clone(&reading));
            std::thread::spawn(move || {
                // Never connects by itself; that is for the user to ask.
                let machines = (runtime.hypervisor_uri().as_deref() == Some(uri.as_str()))
                    .then(|| runtime.refresh_inventory().ok())
                    .flatten();
                reading.store(false, SeqCst);
                let Some(machines) = machines else {
                    return;
                };
                let changes = crate::state_lock::lock(&seen).update(&uri, &machines);
                for change in &changes {
                    crate::app_log::write(&change.line());
                }
                let _ = slint::invoke_from_event_loop(move || {
                    let outdated = {
                        let ui = lock_state(&state);
                        for change in changes.iter().filter(|change| change.needs_attention()) {
                            ui.activity.fail(&change.name, &change.message());
                        }
                        !ui.busy
                            && !ui.lifecycle_busy
                            && ui.connection.uri() == uri
                            && ui.inventory != machines
                    };
                    if let (true, Some(window), Some(preferences)) =
                        (outdated, window.upgrade(), preferences.upgrade())
                    {
                        request_inventory(
                            &window,
                            &preferences,
                            settings,
                            slint::Weak::default(),
                            state,
                            uri,
                        );
                    }
                });
            });
        },
    );
    timer
}

fn connect_and_list(runtime: &AppRuntime, uri: &str) -> Result<Vec<VmSummary>, String> {
    runtime
        .connect_hypervisor(uri)
        .map_err(|error| error_message(&error))?;
    runtime
        .refresh_inventory()
        .map_err(|error| error_message(&error))
}

/// What the main window shows about the selected machine.
struct LoadedDetails {
    entries: Vec<(String, String)>,
    start: StartMode,
}

fn load_details(runtime: &AppRuntime, id: &str) -> Result<LoadedDetails, String> {
    let id = VmId::new(id);
    let details = runtime
        .vm_details(&id)
        .map_err(|error| error_message(&error))?;
    let mut entries = details_entries(&details);
    if details.state == VmPowerState::Running {
        // Guest data is optional; its absence must not hide the VM details.
        if let Ok(guest) = runtime.guest_information(&id) {
            entries.extend(guest_entries(&guest));
        }
    }
    // If this cannot be read, the start itself still checks the machine.
    let start = runtime.start_mode(&id).unwrap_or(StartMode::Normal);
    if start == StartMode::WithGpu {
        entries.insert(
            0,
            (
                "Start".into(),
                "With GPU. DynamicGPU moves the GPU from the host to this machine first.".into(),
            ),
        );
    }
    Ok(LoadedDetails { entries, start })
}

fn apply_worker_result(
    state: &Arc<Mutex<UiState>>,
    window_weak: &slint::Weak<AppWindow>,
    preferences_weak: &slint::Weak<PreferencesWindow>,
    result: WorkerResult,
) {
    let mut fetch_details = false;
    {
        let mut state = lock_state(state);
        match result {
            WorkerResult::Inventory {
                generation,
                summaries,
                details,
            } => {
                if generation != state.generation {
                    return;
                }
                state.busy = false;
                match &summaries {
                    Ok(_) => state.activity.resolve("Connection"),
                    Err(error) => state.activity.fail("Connection", error),
                }
                match summaries {
                    Ok(vms) => {
                        state.inventory = vms;
                        show_inventory(&mut state);
                        if state.selected_id.is_none() {
                            if let Some(index) = state.select_on_load {
                                let selected = usize::try_from(index).ok().and_then(|row| {
                                    state.machines.get(row).map(|machine| machine.id.clone())
                                });
                                if let Some(id) = selected {
                                    state.selected_index = index;
                                    state.selected_id = Some(id);
                                    fetch_details = true;
                                }
                            }
                        }
                        if let Some((id, details)) = details {
                            if state.selected_id.as_deref() == Some(id.as_str()) {
                                state.show_details(details);
                            }
                        } else if state.selected_id.is_none() {
                            state.details.clear();
                        }
                        state.inventory_message = if state.inventory.is_empty() {
                            format!(
                                "Connected to {}. No virtual machines are registered yet. Choose New to create one, or switch the connection in Preferences.",
                                state.connection.uri()
                            )
                        } else {
                            format!(
                                "Connected to {}. {} virtual machine(s).",
                                state.connection.uri(),
                                state.inventory.len()
                            )
                        };
                    }
                    Err(error) => {
                        state.inventory.clear();
                        state.machines.clear();
                        state.select(-1);
                        state.inventory_message = connection_failed(state.connection, &error);
                    }
                }
            }
            WorkerResult::Details {
                generation,
                id,
                details,
            } => {
                if generation != state.generation {
                    return;
                }
                if state.selected_id.as_deref() != Some(id.as_str()) {
                    return;
                }
                match details {
                    Ok(details) => state.show_details(details),
                    Err(error) => {
                        state.details = vec![("Details".into(), error)];
                    }
                }
            }
            WorkerResult::Created { result } => {
                state.create_busy = false;
                match result {
                    Ok((id, message)) => {
                        state.create_status = message;
                        state.create_error.clear();
                        state.select_id(id);
                        state.inventory_message = state.create_status.clone();
                    }
                    Err(error) => {
                        state.create_error = error;
                        state.create_status.clear();
                    }
                }
            }
            WorkerResult::Lifecycle { result } => {
                state.lifecycle_busy = false;
                match result {
                    Ok(message) => {
                        state.operation_status = message.clone();
                        state.inventory_message = message;
                    }
                    Err(error) => {
                        state.operation_status = error.clone();
                        state.inventory_message = error;
                    }
                }
            }
            WorkerResult::SettingsLoaded { result } => {
                state.settings_busy = false;
                match result {
                    Ok((settings, power, host_usb, hardware)) => {
                        state.settings_draft = Some(SettingsDraft::from_settings(settings, power));
                        state.settings_host_usb = host_usb;
                        state.settings_hardware = hardware;
                        state.settings_selected_host_usb = -1;
                        state.settings_selected_assigned_usb = -1;
                        state.settings_error.clear();
                        state.settings_status = if veyron_core::vm::VmSettings::editable_when(power)
                        {
                            "Settings are loaded from the inactive domain definition.".into()
                        } else {
                            "This virtual machine is not powered off. Settings are read-only."
                                .into()
                        };
                        state.settings_review.clear();
                        if let Ok(category) = std::env::var("VEYRON_UI_SETTINGS_CATEGORY") {
                            if let Ok(index) = category.parse::<i32>() {
                                state.settings_category = index.clamp(0, 8);
                            }
                        }
                    }
                    Err(error) => {
                        state.settings_error = error;
                        state.settings_status.clear();
                    }
                }
            }
            WorkerResult::UsbDevicesLoaded { result } => {
                state.settings_busy = false;
                match result {
                    Ok(devices) => {
                        state.settings_host_usb = devices;
                        state.settings_status = "Host USB devices refreshed.".into();
                        state.settings_error.clear();
                    }
                    Err(error) => {
                        state.settings_error = error;
                    }
                }
            }
            WorkerResult::SettingsSaved { result } => {
                state.settings_busy = false;
                match result {
                    Ok(message) => {
                        state.settings_status = message.clone();
                        state.settings_error.clear();
                        state.operation_status = message.clone();
                        state.inventory_message = message;
                        if let Some(draft) = state.settings_draft.as_mut() {
                            draft.confirmed = false;
                            if let Ok(edited) = draft.to_settings() {
                                draft.original = edited;
                            }
                        }
                    }
                    Err(error) => {
                        state.settings_status = "The settings were not saved.".into();
                        state.settings_error = error;
                    }
                }
            }
        }
    }

    if let Some(window) = window_weak.upgrade() {
        refresh_main(&window, &lock_state(state));
        if fetch_details {
            request_details(&window, preferences_weak, Arc::clone(state));
        }
        request_snapshots(&window, Arc::clone(state));
        let (runtime, portability) = {
            let ui = lock_state(state);
            (Arc::clone(&ui.runtime), Arc::clone(&ui.portability))
        };
        maybe_run_startup(runtime, portability, window.as_weak());
    }
    if let Some(preferences) = preferences_weak.upgrade() {
        refresh_preferences(&preferences, &lock_state(state));
    }
}

/// Rebuild the list rows from the inventory and the search, filter, and sort.
fn show_inventory(state: &mut UiState) {
    state.machines = visible_vm_indices(&state.inventory, &state.inventory_query)
        .into_iter()
        .map(|index| machine_row(&state.inventory[index]))
        .collect();
    restore_selection(state);
}

fn change_inventory_query(
    window_weak: &slint::Weak<AppWindow>,
    state: &Arc<Mutex<UiState>>,
    change: impl FnOnce(&mut InventoryQuery),
) {
    let mut ui = lock_state(state);
    if ui.preview {
        return;
    }
    let mut query = ui.inventory_query.clone();
    change(&mut query);
    match query.validate() {
        Ok(()) => {
            ui.inventory_query = query;
            show_inventory(&mut ui);
        }
        Err(error) => ui.operation_status = error_message(&error),
    }
    if let Some(window) = window_weak.upgrade() {
        refresh_main(&window, &ui);
    }
}

fn restore_selection(state: &mut UiState) {
    if let Some(id) = state.selected_id.clone() {
        if let Some(index) = state.machines.iter().position(|machine| machine.id == id) {
            state.selected_index = index as i32;
            return;
        }
    }
    state.select(-1);
}

fn refresh_main(window: &AppWindow, state: &UiState) {
    let status = state.runtime.status();
    let items: Vec<VmListItem> = state
        .machines
        .iter()
        .map(|machine| VmListItem {
            id: SharedString::from(machine.id.as_str()),
            name: SharedString::from(machine.name.as_str()),
            state_label: SharedString::from(machine.state_label.as_str()),
            state_kind: SharedString::from(machine.state_kind.as_str()),
        })
        .collect();

    window.set_vms(ModelRc::new(VecModel::from(items)));
    window.set_connection_index(state.connection.index());
    window.set_connection_uri(state.connection.uri().into());
    window.set_theme_index(state.theme.index());
    window.set_compact_ui(state.preferences.compact_ui);
    window.set_large_text(state.preferences.large_text);
    window.set_privilege_hint(privilege_hint(state.connection).into());
    let hypervisor_ready = matches!(status.virtualization, veyron_core::BackendReadiness::Ready);
    let actions_blocked = state.preview || state.busy || state.create_busy || state.lifecycle_busy;
    window.set_refresh_enabled(!state.preview && !state.busy && !state.lifecycle_busy);
    window.set_reconnect_enabled(!state.preview && !state.busy && !state.lifecycle_busy);
    window.set_create_enabled(!actions_blocked && hypervisor_ready);
    window.set_settings_enabled(
        !actions_blocked && hypervisor_ready && state.selected_id.is_some() && !state.settings_busy,
    );
    window.set_lifecycle_busy(state.lifecycle_busy);
    window.set_operation_status(state.operation_status.as_str().into());
    window.set_hypervisor_status(status.virtualization.label().into());
    window.set_hypervisor_detail(hypervisor_detail(state).into());
    window.set_dynamicgpu_status(state.runtime.dynamic_gpu().availability().label().into());
    window.set_logs_placeholder(state.inventory_message.as_str().into());
    let detail = if state.operation_status.is_empty() {
        state.inventory_message.as_str()
    } else {
        state.operation_status.as_str()
    };
    window.set_status_line(
        format!(
            "Hypervisor: {}  ·  GPU inventory: {}  ·  {}",
            status.virtualization.label(),
            crate::gpu_ui::inventory_status(&status.gpu),
            detail
        )
        .into(),
    );

    let selected = usize::try_from(state.selected_index)
        .ok()
        .and_then(|index| state.machines.get(index));

    let selected_state = selected.map(|machine| machine.state);
    let actions = lifecycle_actions(selected_state, hypervisor_ready, actions_blocked);
    let with_gpu = state.selected_id.is_some() && state.starts_with_gpu == state.selected_id;
    window.set_start_enabled(actions.start && !with_gpu);
    window.set_starts_with_gpu(with_gpu);
    window.set_start_with_gpu_enabled(actions.start && with_gpu);
    window.set_pause_enabled(actions.pause);
    window.set_resume_enabled(actions.resume);
    window.set_shutdown_enabled(actions.shutdown);
    window.set_force_stop_enabled(actions.force_stop);
    window.set_remove_enabled(
        !actions_blocked && hypervisor_ready && selected_state == Some(VmPowerState::ShutOff),
    );
    window.set_discard_saved_enabled(
        !actions_blocked && hypervisor_ready && selected_state == Some(VmPowerState::Saved),
    );
    window.set_console_enabled(actions.console);
    window.set_clone_enabled(
        state.clone_cancel.is_some()
            || (!actions_blocked
                && hypervisor_ready
                && selected_state == Some(VmPowerState::ShutOff)
                && !state.clone_busy
                && !state.snapshot_busy),
    );
    window.set_export_enabled(
        !actions_blocked && hypervisor_ready && selected_state == Some(VmPowerState::ShutOff),
    );
    refresh_snapshot_panel(window, state);

    if let Some(machine) = selected {
        window.set_has_selection(true);
        window.set_selected_index(state.selected_index);
        window.set_selected_name(machine.name.as_str().into());
        window.set_selected_state_label(machine.state_label.as_str().into());
        window.set_selected_state_kind(machine.state_kind.as_str().into());
        let details = if state.details.is_empty() {
            vec![("Details".into(), "Loading virtual machine details…".into())]
        } else {
            state.details.clone()
        };
        window.set_detail_entries(ModelRc::new(VecModel::from(
            details
                .into_iter()
                .map(|(label, value)| DetailEntry {
                    label: label.into(),
                    value: value.into(),
                })
                .collect::<Vec<_>>(),
        )));
        window.set_empty_title("Select a virtual machine".into());
        window.set_empty_body("Choose a machine from the list to inspect its details.".into());
    } else {
        window.set_has_selection(false);
        window.set_selected_index(-1);
        window.set_selected_name("".into());
        window.set_selected_state_label("".into());
        window.set_selected_state_kind("undefined".into());
        window.set_detail_entries(ModelRc::new(VecModel::from(Vec::<DetailEntry>::new())));
        window.set_snapshot_items(ModelRc::new(VecModel::from(Vec::<SnapshotItem>::new())));
        window.set_snapshot_details(ModelRc::new(VecModel::from(Vec::<DetailEntry>::new())));
        if state.machines.is_empty() && state.inventory.is_empty() {
            window.set_empty_title("No virtual machines".into());
            window.set_empty_body(state.inventory_message.as_str().into());
        } else {
            window.set_empty_title("Select a virtual machine".into());
            window.set_empty_body("Choose a machine from the list to inspect its details.".into());
        }
    }
}

/// What to show when libvirt cannot be reached, with the way out.
fn connection_failed(connection: ConnectionChoice, error: &str) -> String {
    let start = match connection {
        ConnectionChoice::System => "Is the libvirt service running (sudo systemctl enable --now libvirtd.socket), and are you in the libvirt group?",
        ConnectionChoice::Session => "Is libvirt installed, and can it start for your user?",
    };
    format!(
        "Veyron could not connect to {}: {error}\n\n{start} Help > System Check shows what is missing. Preferences switches between qemu:///session and qemu:///system.",
        connection.uri()
    )
}

fn privilege_hint(connection: ConnectionChoice) -> &'static str {
    veyron_core::permissions::ConnectionPrivilege::from_uri(connection.uri()).explanation()
}

fn refresh_preferences(window: &PreferencesWindow, state: &UiState) {
    let status = state.runtime.status();
    window.set_connection_index(state.connection.index());
    window.set_theme_index(state.theme.index());
    window.set_compact_ui(state.preferences.compact_ui);
    window.set_large_text(state.preferences.large_text);
    window.set_open_console(state.preferences.open_console);
    window.set_console_key_index(
        veyron_core::vm::ConsoleHostKey::parse(&state.preferences.console_host_key).index(),
    );
    window.set_privilege_hint(privilege_hint(state.connection).into());
    window.set_hypervisor_status(status.virtualization.label().into());
    window.set_hypervisor_detail(hypervisor_detail(state).into());
    window.set_gpu_status(
        format!(
            "GPU inventory {}",
            crate::gpu_ui::inventory_status(&status.gpu)
        )
        .into(),
    );
    window.set_gpu_detail("open GPUs in the main window for compatibility and assignment".into());
    let dynamicgpu = state.runtime.dynamic_gpu().availability();
    window.set_dynamicgpu_status(dynamicgpu.label().into());
    window.set_dynamicgpu_detail(dynamicgpu.describe().into());
    window.set_dynamicgpu_saved_path(state.preferences.dynamicgpu_path.as_str().into());
    refresh_preferences_automation(
        window,
        &crate::portability_ui::lock_portability(&state.portability),
    );
}

fn sync_draft_from_window(create: &CreateWindow, state: &Arc<Mutex<UiState>>) {
    let mut state = lock_state(state);
    state.create_step = create.get_step();
    state.create_draft.name = create.get_vm_name().to_string();
    state.create_draft.os_index = create.get_os_index();
    state.create_draft.description = create.get_description().to_string();
    state.create_draft.use_iso = create.get_use_iso();
    state.create_draft.iso_path = create.get_iso_path().to_string();
    state.create_draft.use_drivers = create.get_use_drivers();
    state.create_draft.driver_iso = create.get_driver_iso().to_string();
    state.create_draft.accept_missing_drivers = create.get_accept_missing_drivers();
    state.create_draft.disk_bus_index = create.get_disk_bus_index();
    state.create_draft.vcpus = create.get_vcpus();
    state.create_draft.memory_mib = create.get_memory_mib();
    state.create_draft.disk_gib = create.get_disk_gib();
    state.create_draft.disk_format_index = create.get_disk_format_index();
    state.create_draft.firmware_index = create.get_firmware_index();
    state.create_draft.secure_boot = create.get_secure_boot();
    state.create_draft.tpm = create.get_tpm_enabled();
    state.create_draft.chipset_index = create.get_chipset_index();
    state.create_draft.network_index = create.get_network_index();
    state.create_draft.bridge = create.get_bridge_name().to_string();
    state.create_draft.display_index = create.get_display_index();
    state.create_draft.audio = create.get_audio_enabled();
    state.create_draft.assign_gpu = create.get_assign_gpu();
    state.create_draft.confirmed = create.get_confirmed();
    let host = state.settings_hardware.clone();
    state.create_draft.drop_unsupported(host.as_ref());
    state.create_draft.check_media(CreateDraft::find_drivers);
}

fn refresh_create(create: &CreateWindow, state: &UiState) {
    create.set_theme_index(state.theme.index());
    create.invoke_apply_theme();
    create.set_step(state.create_step);
    create.set_step_title(step_title(state.create_step).into());
    create.set_vm_name(state.create_draft.name.as_str().into());
    create.set_os_index(state.create_draft.os_index);
    create.set_description(state.create_draft.description.as_str().into());
    create.set_use_iso(state.create_draft.use_iso);
    create.set_iso_path(state.create_draft.iso_path.as_str().into());
    create.set_windows_guest(state.create_draft.is_windows());
    create.set_use_drivers(state.create_draft.use_drivers);
    create.set_driver_iso(state.create_draft.driver_iso.as_str().into());
    create.set_drivers_status(state.create_draft.drivers_status().into());
    create.set_disk_bus_index(state.create_draft.disk_bus_index);
    create.set_disk_bus_status(state.create_draft.disk_bus_status().into());
    create.set_missing_drivers(!state.create_draft.missing_driver_warning().is_empty());
    create.set_accept_missing_drivers(state.create_draft.accept_missing_drivers);
    create.set_can_create(state.create_draft.can_create());
    create.set_vcpus(state.create_draft.vcpus);
    create.set_memory_mib(state.create_draft.memory_mib);
    create.set_disk_gib(state.create_draft.disk_gib);
    create.set_disk_format_index(state.create_draft.disk_format_index);
    create.set_firmware_index(state.create_draft.firmware_index);
    let host = state.settings_hardware.as_ref();
    create.set_secure_boot(state.create_draft.secure_boot);
    create.set_secure_boot_available(state.create_draft.secure_boot_unavailable(host).is_none());
    create.set_secure_boot_status(state.create_draft.secure_boot_status(host).into());
    create.set_tpm_enabled(state.create_draft.tpm);
    create.set_tpm_available(crate::wizard::tpm_available(host));
    create.set_windows_11_status(state.create_draft.windows_11_status().into());
    create.set_chipset_index(state.create_draft.chipset_index);
    create.set_network_index(state.create_draft.network_index);
    create.set_bridge_name(state.create_draft.bridge.as_str().into());
    create.set_display_index(state.create_draft.display_index);
    create.set_audio_enabled(state.create_draft.audio);
    create.set_assign_gpu(state.create_draft.assign_gpu);
    create.set_confirmed(state.create_draft.confirmed);
    create.set_busy(state.create_busy);
    create.set_status_text(state.create_status.as_str().into());
    create.set_error_text(state.create_error.as_str().into());
    create.set_connection_uri(state.connection.uri().into());
    create.set_review_entries(ModelRc::new(VecModel::from(
        state
            .create_draft
            .review_lines()
            .into_iter()
            .map(|(label, value)| DetailEntry {
                label: label.into(),
                value: value.into(),
            })
            .collect::<Vec<_>>(),
    )));
}

fn request_create(
    create: &CreateWindow,
    window_weak: &slint::Weak<AppWindow>,
    preferences_weak: &slint::Weak<PreferencesWindow>,
    settings_weak: slint::Weak<SettingsWindow>,
    state: Arc<Mutex<UiState>>,
) {
    let (request, operation) = {
        let mut ui = lock_state(&state);
        match ui.create_draft.request() {
            Ok(request) => {
                ui.create_busy = true;
                ui.create_error.clear();
                ui.create_status = "Creating storage and defining the virtual machine…".into();
                let operation = ui.activity.begin("Create", &ui.create_draft.name);
                (request, operation)
            }
            Err(error) => {
                ui.create_error = error;
                drop(ui);
                refresh_create(create, &lock_state(&state));
                return;
            }
        }
    };
    refresh_create(create, &lock_state(&state));

    let runtime = Arc::clone(&lock_state(&state).runtime);
    let uri = lock_state(&state).connection.uri().to_string();
    let create_weak = create.as_weak();
    let window_weak = window_weak.clone();
    let preferences_weak = preferences_weak.clone();
    let state_for_ui = Arc::clone(&state);
    let settings_weak = settings_weak;
    let assign_gpu = lock_state(&state).create_draft.assign_gpu;
    let setup_hint = lock_state(&state).create_draft.setup_hint();

    std::thread::spawn(move || {
        let result = runtime
            .connect_hypervisor(&uri)
            .and_then(|_| runtime.create_vm(request))
            .map(|outcome| {
                (
                    outcome.summary.id.as_str().to_string(),
                    format!(
                        "Created {} as a powered-off virtual machine. Disk: {}. {} {setup_hint}",
                        outcome.summary.name,
                        outcome.disk_path,
                        runtime
                            .guest_network_warning(&outcome.summary.id)
                            .unwrap_or_default()
                    )
                    .replace("  ", " ")
                    .trim_end()
                    .to_string(),
                )
            })
            .map_err(|error| crate::session::error_message(&error));
        match &result {
            Ok((_, message)) => operation.succeed(message),
            Err(message) => operation.fail(message),
        }
        let created_ok = result.is_ok();
        let created_id = result.as_ref().ok().map(|(id, _)| id.clone());
        let _ = slint::invoke_from_event_loop(move || {
            apply_worker_result(
                &state_for_ui,
                &window_weak,
                &preferences_weak,
                WorkerResult::Created { result },
            );
            if let Some(create) = create_weak.upgrade() {
                refresh_create(&create, &lock_state(&state_for_ui));
                if created_ok {
                    let _ = create.hide();
                }
            }
            let gpus = {
                let ui = lock_state(&state_for_ui);
                ui.gpu_window
                    .clone()
                    .filter(|_| assign_gpu && ui.connection.uri() == uri)
            };
            if let (Some(gpus), Some(id)) = (gpus, created_id) {
                gpus.open(Some(id));
            }
            if created_ok {
                if let (Some(window), Some(preferences)) =
                    (window_weak.upgrade(), preferences_weak.upgrade())
                {
                    request_inventory(
                        &window,
                        &preferences,
                        settings_weak.clone(),
                        slint::Weak::default(),
                        Arc::clone(&state_for_ui),
                        uri,
                    );
                }
            }
        });
    });
}

fn request_vm_removal_preview(
    window_weak: &slint::Weak<AppWindow>,
    confirm_weak: &slint::Weak<ConfirmWindow>,
    state: Arc<Mutex<UiState>>,
) {
    let (id, uri, runtime) = {
        let mut ui = lock_state(&state);
        if ui.preview || ui.busy || ui.lifecycle_busy || ui.selected_id.is_none() {
            return;
        }
        let id = ui.selected_id.clone().unwrap();
        ui.lifecycle_busy = true;
        ui.operation_status = "Checking VM removal and storage…".into();
        (id, ui.connection.uri().to_string(), Arc::clone(&ui.runtime))
    };
    if let Some(window) = window_weak.upgrade() {
        refresh_main(&window, &lock_state(&state));
    }
    let window_weak = window_weak.clone();
    let confirm_weak = confirm_weak.clone();
    std::thread::spawn(move || {
        let result = runtime
            .connect_hypervisor(&uri)
            .and_then(|_| runtime.vm_removal_preview(&VmId::new(&id)))
            .map_err(|error| error_message(&error));
        let state_for_ui = Arc::clone(&state);
        let _ = slint::invoke_from_event_loop(move || {
            let result = {
                let mut ui = lock_state(&state_for_ui);
                ui.lifecycle_busy = false;
                match result {
                    Ok(preview) => {
                        ui.operation_status = format!("Removal review ready for {}.", preview.name);
                        ui.removal_preview = Some(preview.clone());
                        Ok((preview, ui.theme.index()))
                    }
                    Err(error) => {
                        ui.operation_status = error.clone();
                        ui.removal_preview = None;
                        Err(error)
                    }
                }
            };
            if let Some(window) = window_weak.upgrade() {
                refresh_main(&window, &lock_state(&state_for_ui));
            }
            let Ok((preview, theme)) = result else {
                return;
            };
            if let Some(confirm) = confirm_weak.upgrade() {
                let eligible = preview.storage.iter().filter(|disk| disk.deletable).count();
                let mut lines = vec!["Disk paths:".to_string()];
                if preview.storage.is_empty() {
                    lines.push("  No attached disk files".into());
                }
                for disk in &preview.storage {
                    lines.push(format!(
                        "  {} — {}",
                        disk.path,
                        if disk.deletable {
                            "eligible for explicit deletion"
                        } else {
                            disk.reason.as_str()
                        }
                    ));
                }
                confirm.set_theme_index(theme);
                confirm.invoke_apply_theme();
                confirm.set_vm_name(preview.name.as_str().into());
                confirm.set_heading(format!("Remove {}?", preview.name).into());
                confirm.set_body(
                    format!(
                        "This unregisters the powered-off VM. Storage is preserved by default.\n\n{}",
                        lines.join("\n")
                    )
                    .into(),
                );
                confirm.set_note(
                    "Snapshots, TPM state, firmware NVRAM, and external storage are preserved. Saved state must be discarded separately.".into(),
                );
                confirm.set_show_delete_storage(eligible > 0);
                confirm.set_delete_storage(false);
                confirm.set_delete_storage_label(
                    format!("Also delete {eligible} eligible disk(s) created by Veyron").into(),
                );
                confirm.set_confirm_label("Unregister VM".into());
                lock_state(&state_for_ui).ask_to_confirm(ConfirmKind::RemoveVm);
                let _ = confirm.show();
            }
        });
    });
}

fn request_remove_vm(
    window_weak: &slint::Weak<AppWindow>,
    preferences_weak: &slint::Weak<PreferencesWindow>,
    settings_weak: slint::Weak<SettingsWindow>,
    storage_weak: slint::Weak<StorageWindow>,
    state: Arc<Mutex<UiState>>,
    delete_storage: bool,
) {
    let (request, name, uri, runtime) = {
        let mut ui = lock_state(&state);
        let Some(preview) = ui.removal_preview.clone() else {
            return;
        };
        if ui.preview
            || ui.busy
            || ui.lifecycle_busy
            || ui.selected_id.as_deref() != Some(preview.id.as_str())
        {
            return;
        }
        let paths = if delete_storage {
            preview
                .storage
                .iter()
                .filter(|disk| disk.deletable)
                .map(|disk| disk.path.clone())
                .collect()
        } else {
            Vec::new()
        };
        let name = preview.name;
        let request = veyron_core::vm::RemoveVmRequest {
            vm_id: preview.id,
            delete_storage_paths: paths,
            confirmed: true,
        };
        ui.lifecycle_busy = true;
        ui.operation_status = format!("Unregistering {name}…");
        (
            request,
            name,
            ui.connection.uri().to_string(),
            Arc::clone(&ui.runtime),
        )
    };
    run_vm_cleanup(
        window_weak,
        preferences_weak,
        settings_weak,
        storage_weak,
        state,
        runtime,
        uri,
        VmCleanup::Remove { request, name },
    );
}

fn request_discard_saved_state(
    window_weak: &slint::Weak<AppWindow>,
    preferences_weak: &slint::Weak<PreferencesWindow>,
    settings_weak: slint::Weak<SettingsWindow>,
    storage_weak: slint::Weak<StorageWindow>,
    state: Arc<Mutex<UiState>>,
) {
    let (request, name, uri, runtime) = {
        let mut ui = lock_state(&state);
        let Some(id) = ui.selected_id.clone() else {
            return;
        };
        if ui.preview || ui.busy || ui.lifecycle_busy {
            return;
        }
        let name = ui
            .machines
            .iter()
            .find(|machine| machine.id == id)
            .map(|machine| machine.name.clone())
            .unwrap_or_else(|| id.clone());
        ui.lifecycle_busy = true;
        ui.operation_status = format!("Discarding saved state for {name}…");
        (
            veyron_core::vm::DiscardSavedStateRequest {
                vm_id: VmId::new(id),
                confirmed: true,
            },
            name,
            ui.connection.uri().to_string(),
            Arc::clone(&ui.runtime),
        )
    };
    run_vm_cleanup(
        window_weak,
        preferences_weak,
        settings_weak,
        storage_weak,
        state,
        runtime,
        uri,
        VmCleanup::DiscardSavedState { request, name },
    );
}

enum VmCleanup {
    Remove {
        request: veyron_core::vm::RemoveVmRequest,
        name: String,
    },
    DiscardSavedState {
        request: veyron_core::vm::DiscardSavedStateRequest,
        name: String,
    },
}

fn run_vm_cleanup(
    window_weak: &slint::Weak<AppWindow>,
    preferences_weak: &slint::Weak<PreferencesWindow>,
    settings_weak: slint::Weak<SettingsWindow>,
    storage_weak: slint::Weak<StorageWindow>,
    state: Arc<Mutex<UiState>>,
    runtime: Arc<veyron_core::AppRuntime>,
    uri: String,
    operation: VmCleanup,
) {
    if let Some(window) = window_weak.upgrade() {
        refresh_main(&window, &lock_state(&state));
    }
    let window_weak = window_weak.clone();
    let preferences_weak = preferences_weak.clone();
    let record = {
        let ui = lock_state(&state);
        match &operation {
            VmCleanup::Remove { name, .. } => ui.activity.begin("Remove", name),
            VmCleanup::DiscardSavedState { name, .. } => {
                ui.activity.begin("Discard saved state", name)
            }
        }
    };
    std::thread::spawn(move || {
        let result = runtime.connect_hypervisor(&uri).map_err(|error| error_message(&error)).and_then(|()| {
            match operation {
                VmCleanup::Remove { request, name } => {
                    let vm_id = request.vm_id.clone();
                    let deleted_storage = !request.delete_storage_paths.is_empty();
                    runtime.remove_vm(request)
                        .map_err(|error| error_message(&error))
                        .and_then(|()| runtime.refresh_inventory().map_err(|error| error_message(&error)))
                        .and_then(|machines| {
                            if machines.iter().any(|machine| machine.id == vm_id) {
                                Err(format!("{name} was reported removed but is still present in inventory"))
                            } else if deleted_storage {
                                Ok(format!("Unregistered {name} and deleted the explicitly selected disk volume(s)."))
                            } else {
                                Ok(format!("Unregistered {name}. All storage was preserved."))
                            }
                        })
                }
                VmCleanup::DiscardSavedState { request, name } => {
                    let vm_id = request.vm_id.clone();
                    runtime.discard_saved_state(request)
                    .and_then(|()| runtime.power_state(&vm_id))
                    .map_err(|error| error_message(&error))
                    .and_then(|state| {
                        if state == VmPowerState::ShutOff {
                            Ok(format!("Discarded saved state for {name}; disk files and VM definition were preserved."))
                        } else {
                            Err(format!("saved state was discarded, but {name} did not return to powered off state"))
                        }
                    })
                }
            }
        });
        record.record(&result);
        let state_for_ui = Arc::clone(&state);
        let _ = slint::invoke_from_event_loop(move || {
            apply_worker_result(
                &state_for_ui,
                &window_weak,
                &preferences_weak,
                WorkerResult::Lifecycle { result },
            );
            if let (Some(window), Some(preferences)) =
                (window_weak.upgrade(), preferences_weak.upgrade())
            {
                request_inventory(
                    &window,
                    &preferences,
                    settings_weak,
                    storage_weak,
                    state_for_ui,
                    uri,
                );
            }
        });
    });
}

fn request_lifecycle(
    window_weak: &slint::Weak<AppWindow>,
    preferences_weak: &slint::Weak<PreferencesWindow>,
    settings_weak: slint::Weak<SettingsWindow>,
    state: Arc<Mutex<UiState>>,
    op: LifecycleOp,
    confirmed: bool,
) {
    let (id, name, uri, runtime, operation) = {
        let mut ui = lock_state(&state);
        if ui.preview || ui.busy || ui.create_busy || ui.lifecycle_busy {
            return;
        }
        let Some(id) = ui.selected_id.clone() else {
            return;
        };
        let name = ui
            .machines
            .iter()
            .find(|machine| machine.id == id)
            .map(|machine| machine.name.clone())
            .unwrap_or_else(|| id.clone());
        ui.lifecycle_busy = true;
        ui.operation_status = lifecycle_progress(op, &name);
        ui.inventory_message = ui.operation_status.clone();
        let operation = ui.activity.begin(lifecycle_title(op), &name);
        (
            id,
            name,
            ui.connection.uri().to_string(),
            Arc::clone(&ui.runtime),
            operation,
        )
    };
    if let Some(window) = window_weak.upgrade() {
        refresh_main(&window, &lock_state(&state));
    }

    let window_weak = window_weak.clone();
    let preferences_weak = preferences_weak.clone();
    let state_for_ui = Arc::clone(&state);
    let settings_weak = settings_weak;

    std::thread::spawn(move || {
        let result = run_lifecycle(&runtime, &uri, &id, &name, op, confirmed);
        let result = match result {
            Ok(Outcome::Done(message)) => {
                operation.succeed(&message);
                Ok(message)
            }
            Ok(Outcome::Warned(message)) => {
                operation.warn(&message);
                Ok(message)
            }
            Err(message) => {
                operation.fail(&message);
                Err(message)
            }
        };
        let started = Machine {
            uri: uri.clone(),
            id,
            name,
        }
        .started_by(op, &result);
        let _ = slint::invoke_from_event_loop({
            let window_weak = window_weak.clone();
            let preferences_weak = preferences_weak.clone();
            let state_for_ui = Arc::clone(&state_for_ui);
            move || {
                apply_worker_result(
                    &state_for_ui,
                    &window_weak,
                    &preferences_weak,
                    WorkerResult::Lifecycle { result },
                );
                let consoles = lock_state(&state_for_ui).consoles.clone();
                if let (Some(consoles), Some(machine)) = (consoles, started) {
                    consoles.after_start(machine);
                }
            }
        });
        let _ = slint::invoke_from_event_loop(move || {
            if let (Some(window), Some(preferences)) =
                (window_weak.upgrade(), preferences_weak.upgrade())
            {
                request_inventory(
                    &window,
                    &preferences,
                    settings_weak.clone(),
                    slint::Weak::default(),
                    state_for_ui,
                    uri,
                );
            }
        });
    });
}

enum Outcome {
    Done(String),
    /// Done as far as Veyron can, with something the user should know: the
    /// guest has not shut down yet, or will have no network.
    Warned(String),
}

fn run_lifecycle(
    runtime: &AppRuntime,
    uri: &str,
    id: &str,
    name: &str,
    op: LifecycleOp,
    confirmed: bool,
) -> Result<Outcome, String> {
    runtime
        .connect_hypervisor(uri)
        .map_err(|error| error_message(&error))?;
    let vm_id = VmId::new(id);
    match op {
        LifecycleOp::Start => runtime.start_vm(&vm_id),
        LifecycleOp::Pause => runtime.pause_vm(&vm_id),
        LifecycleOp::Resume => runtime.resume_vm(&vm_id),
        LifecycleOp::Shutdown => runtime.shutdown_vm(&vm_id),
        LifecycleOp::ForceStop => runtime.force_stop_vm(&vm_id, confirmed),
    }
    .map_err(|error| error_message(&error))?;

    if op == LifecycleOp::Shutdown {
        for _ in 0..20 {
            std::thread::sleep(std::time::Duration::from_millis(500));
            match runtime.power_state(&vm_id) {
                Ok(VmPowerState::ShutOff) => {
                    return Ok(Outcome::Done(format!("{name} shut down.")));
                }
                Ok(_) => {}
                Err(error) => return Err(error_message(&error)),
            }
        }
        return Ok(Outcome::Warned(format!(
            "Shutdown requested for {name}. The guest is still running; force stop was not used."
        )));
    }

    let mut state = runtime
        .power_state(&vm_id)
        .map_err(|error| error_message(&error))?;
    if op == LifecycleOp::Resume {
        // A wake-up takes a moment, and may fail only after it began.
        for _ in 0..10 {
            if state == VmPowerState::Running {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(500));
            state = runtime
                .power_state(&vm_id)
                .map_err(|error| error_message(&error))?;
        }
        if state != VmPowerState::Running {
            return Ok(Outcome::Warned(format!(
                "{name} was asked to continue, but is {}.",
                crate::session::power_state_label(state).to_lowercase()
            )));
        }
    }
    let message = format!(
        "{} is now {}.",
        name,
        crate::session::power_state_label(state)
    );
    if op == LifecycleOp::Start {
        if let Some(warning) = runtime.guest_network_warning(&vm_id) {
            return Ok(Outcome::Warned(format!("{message} {warning}")));
        }
    }
    Ok(Outcome::Done(message))
}

/// Show the console of the selected machine. The main window stays usable.
fn open_console(state: &Arc<Mutex<UiState>>) {
    let (consoles, machine) = {
        let ui = lock_state(state);
        if ui.preview {
            return;
        }
        let machine = ui.selected_id.clone().map(|id| Machine {
            uri: ui.connection.uri().to_string(),
            name: ui
                .machines
                .iter()
                .find(|machine| machine.id == id)
                .map_or_else(|| id.clone(), |machine| machine.name.clone()),
            id,
        });
        (ui.consoles.clone(), machine)
    };
    if let (Some(consoles), Some(machine)) = (consoles, machine) {
        consoles.open(machine);
    }
}

fn lifecycle_title(op: LifecycleOp) -> &'static str {
    match op {
        LifecycleOp::Start => "Start",
        LifecycleOp::Pause => "Pause",
        LifecycleOp::Resume => "Resume",
        LifecycleOp::Shutdown => "Shut down",
        LifecycleOp::ForceStop => "Force stop",
    }
}

fn lifecycle_progress(op: LifecycleOp, name: &str) -> String {
    match op {
        LifecycleOp::Start => format!("Starting {name}…"),
        LifecycleOp::Pause => format!("Pausing {name}…"),
        LifecycleOp::Resume => format!("Resuming {name}…"),
        LifecycleOp::Shutdown => format!("Sending shutdown request to {name}…"),
        LifecycleOp::ForceStop => format!("Force stopping {name}…"),
    }
}

fn request_settings(
    window_weak: &slint::Weak<AppWindow>,
    preferences_weak: &slint::Weak<PreferencesWindow>,
    settings_weak: &slint::Weak<SettingsWindow>,
    state: Arc<Mutex<UiState>>,
) {
    let (id, uri, runtime) = {
        let mut ui = lock_state(&state);
        if ui.preview || ui.busy || ui.settings_busy {
            return;
        }
        let Some(id) = ui.selected_id.clone() else {
            return;
        };
        ui.settings_busy = true;
        ui.settings_error.clear();
        ui.settings_status = "Loading settings…".into();
        ui.settings_category = 0;
        (id, ui.connection.uri().to_string(), Arc::clone(&ui.runtime))
    };
    if let Some(window) = window_weak.upgrade() {
        refresh_main(&window, &lock_state(&state));
    }
    if let Some(settings) = settings_weak.upgrade() {
        refresh_settings(&settings, &lock_state(&state));
        let _ = settings.show();
    }

    let window_weak = window_weak.clone();
    let preferences_weak = preferences_weak.clone();
    let settings_weak = settings_weak.clone();
    let state_for_ui = Arc::clone(&state);
    std::thread::spawn(move || {
        let result = load_settings(&runtime, &uri, &id);
        let _ = slint::invoke_from_event_loop(move || {
            apply_worker_result(
                &state_for_ui,
                &window_weak,
                &preferences_weak,
                WorkerResult::SettingsLoaded { result },
            );
            if lock_state(&state_for_ui).settings_category == 8 {
                refresh_settings_review(&state_for_ui);
            }
            if let Some(settings) = settings_weak.upgrade() {
                refresh_settings(&settings, &lock_state(&state_for_ui));
            }
            let ui = lock_state(&state_for_ui);
            if let Some(draft) = ui.settings_draft.as_ref() {
                load_vm_automation(
                    &ui.runtime,
                    &mut crate::portability_ui::lock_portability(&ui.portability),
                    ui.connection.uri(),
                    draft.original.id.as_str(),
                    &draft.original.general.name,
                );
                if let Some(settings) = settings_weak.upgrade() {
                    refresh_settings_automation(
                        &settings,
                        &crate::portability_ui::lock_portability(&ui.portability),
                    );
                }
            }
        });
    });
}

fn request_save_settings(
    window_weak: &slint::Weak<AppWindow>,
    preferences_weak: &slint::Weak<PreferencesWindow>,
    settings_weak: &slint::Weak<SettingsWindow>,
    state: Arc<Mutex<UiState>>,
) {
    let (update, uri, runtime, operation) = {
        let mut ui = lock_state(&state);
        if ui.settings_busy {
            return;
        }
        let Some(draft) = ui.settings_draft.clone() else {
            return;
        };
        if !draft.editable {
            ui.settings_error =
                "settings can be changed only while the virtual machine is powered off".into();
            drop(ui);
            if let Some(settings) = settings_weak.upgrade() {
                refresh_settings(&settings, &lock_state(&state));
            }
            return;
        }
        let edited = match draft.to_settings() {
            Ok(edited) => edited,
            Err(error) => {
                ui.settings_error = error;
                drop(ui);
                if let Some(settings) = settings_weak.upgrade() {
                    refresh_settings(&settings, &lock_state(&state));
                }
                return;
            }
        };
        if let Err(error) = edited.validate() {
            ui.settings_error = error_message(&error);
            drop(ui);
            if let Some(settings) = settings_weak.upgrade() {
                refresh_settings(&settings, &lock_state(&state));
            }
            return;
        }
        ui.settings_busy = true;
        ui.settings_error.clear();
        ui.settings_status = "Saving settings…".into();
        let name = draft.original.general.name.clone();
        (
            veyron_core::vm::VmSettingsUpdate {
                original: draft.original,
                edited,
                confirmed: draft.confirmed,
            },
            ui.connection.uri().to_string(),
            Arc::clone(&ui.runtime),
            ui.activity.begin("Settings", &name),
        )
    };
    if let Some(settings) = settings_weak.upgrade() {
        refresh_settings(&settings, &lock_state(&state));
    }

    let window_weak = window_weak.clone();
    let preferences_weak = preferences_weak.clone();
    let settings_weak = settings_weak.clone();
    let state_for_ui = Arc::clone(&state);
    let id = update.original.id.clone();
    std::thread::spawn(move || {
        let result = save_settings(&runtime, &uri, update);
        let saved_ok = result.is_ok();
        operation.record(&result);
        let reloaded = if saved_ok {
            load_settings(&runtime, &uri, id.as_str()).ok()
        } else {
            None
        };
        let _ = slint::invoke_from_event_loop(move || {
            apply_worker_result(
                &state_for_ui,
                &window_weak,
                &preferences_weak,
                WorkerResult::SettingsSaved { result },
            );
            if let Some((settings, power, host_usb, hardware)) = reloaded {
                let mut ui = lock_state(&state_for_ui);
                ui.settings_draft = Some(SettingsDraft::from_settings(settings, power));
                ui.settings_host_usb = host_usb;
                ui.settings_hardware = hardware;
                ui.settings_review.clear();
            }
            if let Some(settings) = settings_weak.upgrade() {
                refresh_settings(&settings, &lock_state(&state_for_ui));
            }
            if saved_ok {
                if let (Some(window), Some(preferences)) =
                    (window_weak.upgrade(), preferences_weak.upgrade())
                {
                    let uri = lock_state(&state_for_ui).connection.uri().to_string();
                    request_inventory(
                        &window,
                        &preferences,
                        settings_weak.clone(),
                        slint::Weak::default(),
                        Arc::clone(&state_for_ui),
                        uri,
                    );
                }
            }
        });
    });
}

fn load_settings(
    runtime: &veyron_core::AppRuntime,
    uri: &str,
    id: &str,
) -> Result<
    (
        veyron_core::vm::VmSettings,
        veyron_core::vm::VmPowerState,
        Vec<veyron_core::usb::HostUsbDevice>,
        Option<veyron_core::hardware::HostHardwareCapabilities>,
    ),
    String,
> {
    runtime
        .connect_hypervisor(uri)
        .map_err(|error| error_message(&error))?;
    let vm_id = VmId::new(id);
    let settings = runtime
        .vm_settings(&vm_id)
        .map_err(|error| error_message(&error))?;
    let power = runtime
        .power_state(&vm_id)
        .map_err(|error| error_message(&error))?;
    let host_usb = runtime.list_host_usb_devices().unwrap_or_default();
    let hardware = runtime.host_hardware_capabilities().ok();
    Ok((settings, power, host_usb, hardware))
}

fn save_settings(
    runtime: &veyron_core::AppRuntime,
    uri: &str,
    update: veyron_core::vm::VmSettingsUpdate,
) -> Result<String, String> {
    runtime
        .connect_hypervisor(uri)
        .map_err(|error| error_message(&error))?;
    let name = update.edited.general.name.clone();
    runtime
        .update_settings(update)
        .map_err(|error| error_message(&error))?;
    Ok(format!("Saved settings for {name}."))
}

fn sync_settings_from_window(settings: &SettingsWindow, state: &Arc<Mutex<UiState>>) {
    let mut ui = lock_state(state);
    ui.settings_category = settings.get_category();
    if let Some(draft) = ui.settings_draft.as_mut() {
        draft.name = settings.get_name().to_string();
        draft.description = settings.get_description().to_string();
        draft.vcpus = settings.get_vcpus();
        draft.sockets = settings.get_sockets();
        draft.cores = settings.get_cores();
        draft.threads = settings.get_threads();
        draft.host_passthrough = settings.get_host_passthrough();
        draft.cpu_model_index = settings.get_cpu_model_index();
        draft.cpu_pinning = settings.get_cpu_pinning().to_string();
        draft.numa_config = settings.get_numa_config().to_string();
        draft.memory_mib = settings.get_memory_mib();
        draft.current_memory_mib = settings.get_current_memory_mib();
        draft.ballooning = settings.get_ballooning();
        draft.scsi_controller = settings.get_scsi_controller();
        draft.sata_controller = settings.get_sata_controller();
        draft.chipset_index = settings.get_chipset_index();
        draft.firmware_index = settings.get_firmware_index();
        draft.secure_boot = settings.get_secure_boot();
        draft.enroll_keys = settings.get_enroll_keys();
        draft.drop_unsupported();
        draft.boot1_index = settings.get_boot1_index();
        draft.boot2_index = settings.get_boot2_index();
        draft.display_index = settings.get_display_index();
        draft.video_index = settings.get_video_index();
        draft.disk_bus_index = settings.get_disk_bus_index();
        draft.iso_path = settings.get_iso_path().to_string();
        draft.driver_iso = settings.get_driver_iso().to_string();
        draft.audio_enabled = settings.get_audio_enabled();
        draft.audio_index = settings.get_audio_index();
        draft.network_attachment_index = settings.get_network_attachment_index();
        draft.network_model_index = settings.get_network_model_index();
        draft.network_source = settings.get_network_source().to_string();
        draft.network_mac = settings.get_network_mac().to_string();
        draft.usb_index = settings.get_usb_index();
        draft.selected_shared_folder = settings.get_selected_shared_folder();
        draft.new_folder_path = settings.get_shared_folder_host_path().to_string();
        draft.new_folder_tag = settings.get_shared_folder_mount_tag().to_string();
        draft.folder_access_index = settings.get_shared_folder_access_index();
        draft.folder_transport_index = settings.get_shared_folder_transport_index();
        draft.clipboard_enabled = settings.get_guest_clipboard_enabled();
        draft.guest_agent_channel = settings.get_guest_agent_enabled();
        draft.spice_agent_channel = settings.get_spice_agent_enabled();
        draft.time_sync = settings.get_guest_time_sync();
        draft.tpm_enabled = settings.get_tpm_enabled();
        draft.tpm_model_index = settings.get_tpm_model_index();
        draft.clock_index = settings.get_clock_index();
        draft.rtc_index = settings.get_rtc_index();
        draft.pit_index = settings.get_pit_index();
        draft.hpet_present = settings.get_hpet_present();
        draft.pointing_index = settings.get_pointing_index();
        draft.serial_ports = settings.get_serial_ports();
        draft.parallel_ports = settings.get_parallel_ports();
        draft.watchdog_index = settings.get_watchdog_index();
        draft.watchdog_action_index = settings.get_watchdog_action_index();
        draft.rng_enabled = settings.get_rng_enabled();
        draft.guest_sleep = settings.get_guest_sleep();
        draft.on_poweroff = settings.get_on_poweroff().to_string();
        draft.on_reboot = settings.get_on_reboot().to_string();
        draft.on_crash = settings.get_on_crash().to_string();
        draft.confirmed = settings.get_confirmed();
    }
}

/// Refresh the review without losing the error of the action that just ran.
fn refresh_settings_review_after_action(state: &Arc<Mutex<UiState>>) {
    let error = lock_state(state).settings_error.clone();
    refresh_settings_review(state);
    if !error.is_empty() {
        let mut ui = lock_state(state);
        ui.settings_error = error;
        ui.settings_status.clear();
    }
}

fn refresh_settings_review(state: &Arc<Mutex<UiState>>) {
    let mut ui = lock_state(state);
    let Some(draft) = ui.settings_draft.as_ref() else {
        ui.settings_review.clear();
        return;
    };
    let edited = match draft.to_settings() {
        Ok(edited) => edited,
        Err(error) => {
            ui.settings_review = vec![("Changes".into(), error.clone())];
            ui.settings_error = error;
            return;
        }
    };
    let media = draft.original.storage.validate_new_media(&edited.storage);
    match draft.original.review_against(&edited) {
        review if review.changes.is_empty() => {
            ui.settings_review = vec![("Changes".into(), "No settings changes.".into())];
            ui.settings_error.clear();
        }
        review => {
            ui.settings_review = review
                .changes
                .into_iter()
                .map(|change| {
                    (
                        format!("{} · {}", change.section, change.label),
                        format!("{} → {}", change.before, change.after),
                    )
                })
                .collect();
            if let Err(error) = edited.validate().and(media) {
                ui.settings_error = error_message(&error);
            } else {
                ui.settings_error.clear();
            }
        }
    }
}

fn refresh_settings(window: &SettingsWindow, state: &UiState) {
    window.set_theme_index(state.theme.index());
    window.set_category(state.settings_category);
    window.set_busy(state.settings_busy);
    window.set_status_text(state.settings_status.as_str().into());
    window.set_error_text(state.settings_error.as_str().into());
    window.invoke_apply_theme();
    let Some(draft) = state.settings_draft.as_ref() else {
        window.set_vm_name("".into());
        window.set_editable(false);
        return;
    };
    window.set_vm_name(draft.original.general.name.as_str().into());
    window.set_editable(draft.editable);
    window.set_offline_message(if draft.editable {
        "Offline configuration. Saving updates the inactive libvirt definition after confirmation."
            .into()
    } else {
        "Power off the virtual machine to edit settings. Current values are shown read-only.".into()
    });
    window.set_name(draft.name.as_str().into());
    window.set_description(draft.description.as_str().into());
    window.set_vcpus(draft.vcpus);
    window.set_sockets(draft.sockets);
    window.set_cores(draft.cores);
    window.set_threads(draft.threads);
    window.set_host_passthrough(draft.host_passthrough);
    window.set_cpu_model_index(draft.cpu_model_index);
    window.set_cpu_pinning(draft.cpu_pinning.as_str().into());
    window.set_numa_config(draft.numa_config.as_str().into());
    window.set_memory_mib(draft.memory_mib);
    window.set_current_memory_mib(draft.current_memory_mib);
    window.set_ballooning(draft.ballooning);
    window.set_scsi_controller(draft.scsi_controller);
    window.set_sata_controller(draft.sata_controller);
    window.set_chipset_index(draft.chipset_index);
    window.set_firmware_index(draft.firmware_index);
    window.set_firmware_status(
        firmware_status(draft.firmware(), state.settings_hardware.as_ref()).into(),
    );
    let host = state.settings_hardware.as_ref();
    window.set_secure_boot(draft.secure_boot);
    window.set_secure_boot_available(draft.secure_boot_unavailable(host).is_none());
    window.set_secure_boot_status(draft.secure_boot_status(host).into());
    window.set_keys_can_be_added(draft.keys_can_be_added());
    window.set_enroll_keys(draft.enroll_keys);
    window.set_firmware_notes(draft.firmware_notes().into());
    window.set_hardware_notes(hardware_notes(state.settings_hardware.as_ref()).into());
    window.set_boot1_index(draft.boot1_index);
    window.set_boot2_index(draft.boot2_index);
    window.set_display_index(draft.display_index);
    window.set_video_index(draft.video_index);
    window.set_disk_bus_index(draft.disk_bus_index);
    window.set_iso_path(draft.iso_path.as_str().into());
    window.set_driver_iso(draft.driver_iso.as_str().into());
    window.set_drivers_status(draft.drivers_status().into());
    window.set_audio_enabled(draft.audio_enabled);
    window.set_audio_index(draft.audio_index);
    window.set_network_attachment_index(draft.network_attachment_index);
    window.set_network_model_index(draft.network_model_index);
    window.set_network_source(draft.network_source.as_str().into());
    window.set_network_mac(draft.network_mac.as_str().into());
    window.set_usb_index(draft.usb_index);
    window.set_selected_host_usb(state.settings_selected_host_usb);
    window.set_selected_assigned_usb(state.settings_selected_assigned_usb);
    window.set_host_usb_entries(detail_model(host_usb_entries(&state.settings_host_usb)));
    window.set_assigned_usb_entries(detail_model(draft.assigned_usb_entries()));
    window.set_shared_folder_entries(detail_model(draft.shared_folder_entries()));
    window.set_selected_shared_folder(draft.selected_shared_folder);
    window.set_shared_folder_host_path(draft.new_folder_path.as_str().into());
    window.set_shared_folder_mount_tag(draft.new_folder_tag.as_str().into());
    window.set_shared_folder_access_index(draft.folder_access_index);
    window.set_shared_folder_transport_index(draft.folder_transport_index);
    window.set_guest_clipboard_enabled(draft.clipboard_enabled);
    window.set_guest_agent_enabled(draft.guest_agent_channel);
    window.set_spice_agent_enabled(draft.spice_agent_channel);
    window.set_guest_time_sync(draft.time_sync);
    window.set_tpm_enabled(draft.tpm_enabled);
    window.set_tpm_model_index(draft.tpm_model_index);
    window.set_tpm_status(draft.tpm_status().into());
    window.set_clock_index(draft.clock_index);
    window.set_rtc_index(draft.rtc_index);
    window.set_pit_index(draft.pit_index);
    window.set_hpet_present(draft.hpet_present);
    window.set_pointing_index(draft.pointing_index);
    window.set_serial_ports(draft.serial_ports);
    window.set_parallel_ports(draft.parallel_ports);
    window.set_watchdog_index(draft.watchdog_index);
    window.set_watchdog_action_index(draft.watchdog_action_index);
    window.set_rng_enabled(draft.rng_enabled);
    window.set_guest_sleep(draft.guest_sleep);
    window.set_on_poweroff(draft.on_poweroff.as_str().into());
    window.set_on_reboot(draft.on_reboot.as_str().into());
    window.set_on_crash(draft.on_crash.as_str().into());
    window.set_confirmed(draft.confirmed);
    window.set_disk_entries(detail_model(draft.disk_entries()));
    window.set_unsupported_entries(detail_model(draft.unsupported_entries()));
    window.set_review_entries(detail_model(state.settings_review.clone()));
    refresh_settings_automation(
        window,
        &crate::portability_ui::lock_portability(&state.portability),
    );
}

fn detail_model(entries: Vec<(String, String)>) -> slint::ModelRc<DetailEntry> {
    slint::ModelRc::new(slint::VecModel::from(
        entries
            .into_iter()
            .map(|(label, value)| DetailEntry {
                label: label.into(),
                value: value.into(),
            })
            .collect::<Vec<_>>(),
    ))
}

fn hypervisor_detail(state: &UiState) -> String {
    let status = state.runtime.status();
    match status.virtualization {
        veyron_core::BackendReadiness::Ready => state
            .runtime
            .hypervisor_uri()
            .unwrap_or_else(|| state.connection.uri().to_string()),
        _ => status.virtualization.detail().to_string(),
    }
}

fn bind_storage_window(
    window: &AppWindow,
    preferences: &PreferencesWindow,
    confirm: &ConfirmWindow,
    storage: &StorageWindow,
    state: Arc<Mutex<UiState>>,
) {
    let window_weak = window.as_weak();
    let preferences_weak = preferences.as_weak();
    let confirm_weak = confirm.as_weak();
    let storage_weak = storage.as_weak();

    storage.on_pool_selected({
        let state = Arc::clone(&state);
        let window_weak = window_weak.clone();
        let preferences_weak = preferences_weak.clone();
        let storage_weak = storage_weak.clone();
        move |index| {
            lock_state(&state).storage_selected_pool = index;
            lock_state(&state).storage_selected_volume = -1;
            request_storage(
                &window_weak,
                &preferences_weak,
                &storage_weak,
                Arc::clone(&state),
            );
        }
    });
    storage.on_volume_selected({
        let state = Arc::clone(&state);
        let storage_weak = storage_weak.clone();
        move |index| {
            lock_state(&state).storage_selected_volume = index;
            if let Some(storage) = storage_weak.upgrade() {
                refresh_storage(&storage, &lock_state(&state));
            }
        }
    });
    storage.on_disk_selected({
        let state = Arc::clone(&state);
        let storage_weak = storage_weak.clone();
        move |index| {
            lock_state(&state).storage_selected_disk = index;
            if let Some(storage) = storage_weak.upgrade() {
                refresh_storage(&storage, &lock_state(&state));
            }
        }
    });
    storage.on_optical_selected({
        let state = Arc::clone(&state);
        let storage_weak = storage_weak.clone();
        move |index| {
            lock_state(&state).storage_selected_optical = index;
            if let Some(storage) = storage_weak.upgrade() {
                refresh_storage(&storage, &lock_state(&state));
            }
        }
    });
    storage.on_refresh_requested({
        let state = Arc::clone(&state);
        let window_weak = window_weak.clone();
        let preferences_weak = preferences_weak.clone();
        let storage_weak = storage_weak.clone();
        move || {
            request_storage(
                &window_weak,
                &preferences_weak,
                &storage_weak,
                Arc::clone(&state),
            );
        }
    });
    storage.on_create_volume({
        let state = Arc::clone(&state);
        let window_weak = window_weak.clone();
        let preferences_weak = preferences_weak.clone();
        let storage_weak = storage_weak.clone();
        move || {
            if let Some(storage) = storage_weak.upgrade() {
                sync_storage_from_window(&storage, &state);
            }
            request_create_volume(
                &window_weak,
                &preferences_weak,
                &storage_weak,
                Arc::clone(&state),
            );
        }
    });
    storage.on_resize_volume({
        let state = Arc::clone(&state);
        let window_weak = window_weak.clone();
        let preferences_weak = preferences_weak.clone();
        let storage_weak = storage_weak.clone();
        move || {
            if let Some(storage) = storage_weak.upgrade() {
                sync_storage_from_window(&storage, &state);
            }
            request_resize_volume(
                &window_weak,
                &preferences_weak,
                &storage_weak,
                Arc::clone(&state),
            );
        }
    });
    storage.on_delete_volume({
        let state = Arc::clone(&state);
        let confirm_weak = confirm_weak.clone();
        let storage_weak = storage_weak.clone();
        move || {
            if let Some(storage) = storage_weak.upgrade() {
                sync_storage_from_window(&storage, &state);
            }
            let ui = lock_state(&state);
            let Some(volume) = selected_volume(&ui) else {
                return;
            };
            let Some(confirm) = confirm_weak.upgrade() else {
                return;
            };
            confirm.set_theme_index(ui.theme.index());
            confirm.invoke_apply_theme();
            confirm.set_heading(format!("Delete volume {}?", volume.name).into());
            confirm.set_body(
                if veyron_core::storage::volume_contains_data(volume.allocation_bytes) {
                    format!(
                        "This volume currently allocates {}. Deleting it permanently removes the disk image.",
                        veyron_core::storage::format_bytes(volume.allocation_bytes)
                    )
                    .into()
                } else {
                    "This permanently removes the selected storage volume.".into()
                },
            );
            confirm.set_note(
                "Detach the volume from any virtual machine first. Deletion requires this confirmation."
                    .into(),
            );
            confirm.set_show_delete_storage(false);
            confirm.set_delete_storage(false);
            confirm.set_confirm_label("Delete Volume".into());
            drop(ui);
            lock_state(&state).ask_to_confirm(ConfirmKind::DeleteVolume);
            let _ = confirm.show();
        }
    });
    storage.on_attach_volume({
        let state = Arc::clone(&state);
        let window_weak = window_weak.clone();
        let preferences_weak = preferences_weak.clone();
        let storage_weak = storage_weak.clone();
        move || {
            if let Some(storage) = storage_weak.upgrade() {
                sync_storage_from_window(&storage, &state);
            }
            request_attach_volume(
                &window_weak,
                &preferences_weak,
                &storage_weak,
                Arc::clone(&state),
                false,
            );
        }
    });
    storage.on_attach_new_disk({
        let state = Arc::clone(&state);
        let window_weak = window_weak.clone();
        let preferences_weak = preferences_weak.clone();
        let storage_weak = storage_weak.clone();
        move || {
            if let Some(storage) = storage_weak.upgrade() {
                sync_storage_from_window(&storage, &state);
            }
            request_attach_volume(
                &window_weak,
                &preferences_weak,
                &storage_weak,
                Arc::clone(&state),
                true,
            );
        }
    });
    storage.on_detach_disk({
        let state = Arc::clone(&state);
        let confirm_weak = confirm_weak.clone();
        move || {
            let Some(confirm) = confirm_weak.upgrade() else { return; };
            let ui = lock_state(&state);
            let Some(disk) = selected_disk(&ui) else { return; };
            confirm.set_theme_index(ui.theme.index());
            confirm.invoke_apply_theme();
            confirm.set_heading(format!("Detach {}?", disk.target).into());
            confirm.set_body("The disk will be removed from this powered-off VM definition. Its storage file will be preserved.".into());
            confirm.set_note("Live disk removal is unavailable with the current QEMU/libvirt device support.".into());
            confirm.set_show_delete_storage(false);
            confirm.set_confirm_label("Detach disk".into());
            drop(ui);
            lock_state(&state).ask_to_confirm(ConfirmKind::DetachDisk);
            let _ = confirm.show();
        }
    });
    storage.on_add_cdrom({
        let state = Arc::clone(&state);
        let window_weak = window_weak.clone();
        let preferences_weak = preferences_weak.clone();
        let storage_weak = storage_weak.clone();
        move || {
            if let Some(storage) = storage_weak.upgrade() {
                sync_storage_from_window(&storage, &state);
            }
            request_add_cdrom(
                &window_weak,
                &preferences_weak,
                &storage_weak,
                Arc::clone(&state),
            );
        }
    });
    storage.on_remove_cdrom({
        let state = Arc::clone(&state);
        let window_weak = window_weak.clone();
        let preferences_weak = preferences_weak.clone();
        let storage_weak = storage_weak.clone();
        move || {
            request_remove_cdrom(
                &window_weak,
                &preferences_weak,
                &storage_weak,
                Arc::clone(&state),
            );
        }
    });
    storage.on_browse_iso({
        let state = Arc::clone(&state);
        let storage_weak = storage_weak.clone();
        move || {
            let storage_weak = storage_weak.clone();
            let state_for_ui = Arc::clone(&state);
            browse(Pick::Iso, move |picked| {
                let mut ui = lock_state(&state_for_ui);
                match picked {
                    Ok(Some(path)) => {
                        ui.storage_iso_path = path;
                        ui.storage_error.clear();
                    }
                    Ok(None) => return,
                    Err(error) => ui.storage_error = error,
                }
                if let Some(storage) = storage_weak.upgrade() {
                    refresh_storage(&storage, &ui);
                }
            });
        }
    });
    storage.on_attach_iso({
        let state = Arc::clone(&state);
        let window_weak = window_weak.clone();
        let preferences_weak = preferences_weak.clone();
        let storage_weak = storage_weak.clone();
        move || {
            if let Some(storage) = storage_weak.upgrade() {
                sync_storage_from_window(&storage, &state);
            }
            request_attach_iso(
                &window_weak,
                &preferences_weak,
                &storage_weak,
                Arc::clone(&state),
            );
        }
    });
    storage.on_detach_iso({
        let state = Arc::clone(&state);
        let window_weak = window_weak.clone();
        let preferences_weak = preferences_weak.clone();
        let storage_weak = storage_weak.clone();
        move || {
            request_detach_iso(
                &window_weak,
                &preferences_weak,
                &storage_weak,
                Arc::clone(&state),
            );
        }
    });
    storage.on_close_requested({
        let state = Arc::clone(&state);
        let storage_weak = storage_weak.clone();
        move || {
            lock_state(&state).storage_open = false;
            if let Some(storage) = storage_weak.upgrade() {
                let _ = storage.hide();
            }
        }
    });
}

fn open_storage(
    window_weak: &slint::Weak<AppWindow>,
    preferences_weak: &slint::Weak<PreferencesWindow>,
    storage_weak: &slint::Weak<StorageWindow>,
    state: Arc<Mutex<UiState>>,
) {
    if lock_state(&state).preview {
        return;
    }
    lock_state(&state).storage_open = true;
    if let Some(storage) = storage_weak.upgrade() {
        storage.set_theme_index(lock_state(&state).theme.index());
        storage.invoke_apply_theme();
        refresh_storage(&storage, &lock_state(&state));
        let _ = storage.show();
    }
    request_storage(window_weak, preferences_weak, storage_weak, state);
}

fn request_storage(
    window_weak: &slint::Weak<AppWindow>,
    preferences_weak: &slint::Weak<PreferencesWindow>,
    storage_weak: &slint::Weak<StorageWindow>,
    state: Arc<Mutex<UiState>>,
) {
    let (runtime, uri, pool, vm_id) = {
        let mut ui = lock_state(&state);
        if ui.preview {
            return;
        }
        ui.storage_busy = true;
        ui.storage_error.clear();
        ui.storage_status = format!("Loading storage from {}…", ui.connection.uri());
        (
            Arc::clone(&ui.runtime),
            ui.connection.uri().to_string(),
            selected_pool_name(&ui),
            ui.selected_id.clone(),
        )
    };
    if let Some(storage) = storage_weak.upgrade() {
        refresh_storage(&storage, &lock_state(&state));
    }
    let window_weak = window_weak.clone();
    let preferences_weak = preferences_weak.clone();
    let storage_weak = storage_weak.clone();
    let state_for_ui = Arc::clone(&state);
    std::thread::spawn(move || {
        let result = load_storage(&runtime, &uri, pool.as_deref(), vm_id.as_deref());
        let _ = slint::invoke_from_event_loop(move || {
            apply_storage_result(&state_for_ui, &storage_weak, result);
            let _ = (&window_weak, &preferences_weak);
        });
    });
}

fn load_storage(
    runtime: &AppRuntime,
    uri: &str,
    pool: Option<&str>,
    vm_id: Option<&str>,
) -> Result<
    (
        Vec<veyron_core::storage::StoragePoolSummary>,
        Vec<veyron_core::storage::StorageVolumeSummary>,
        Option<veyron_core::storage::VmStorageInventory>,
        Vec<veyron_core::storage::HostNvmeNamespace>,
    ),
    String,
> {
    runtime
        .connect_hypervisor(uri)
        .map_err(|error| error_message(&error))?;
    let host_nvme = runtime.list_host_nvme_namespaces().unwrap_or_default();
    let pools = runtime
        .list_storage_pools()
        .map_err(|error| error_message(&error))?;
    let pool_name = pool
        .map(str::to_string)
        .or_else(|| pools.first().map(|item| item.name.clone()));
    let volumes = if let Some(name) = pool_name.as_deref() {
        runtime
            .list_storage_volumes(name)
            .map_err(|error| error_message(&error))?
    } else {
        Vec::new()
    };
    let inventory = if let Some(id) = vm_id {
        runtime.vm_storage(&VmId::new(id)).ok()
    } else {
        None
    };
    Ok((pools, volumes, inventory, host_nvme))
}

fn apply_storage_result(
    state: &Arc<Mutex<UiState>>,
    storage_weak: &slint::Weak<StorageWindow>,
    result: Result<
        (
            Vec<veyron_core::storage::StoragePoolSummary>,
            Vec<veyron_core::storage::StorageVolumeSummary>,
            Option<veyron_core::storage::VmStorageInventory>,
            Vec<veyron_core::storage::HostNvmeNamespace>,
        ),
        String,
    >,
) {
    {
        let mut ui = lock_state(state);
        ui.storage_busy = false;
        match result {
            Ok((pools, volumes, inventory, host_nvme)) => {
                if ui.storage_selected_pool < 0 && !pools.is_empty() {
                    ui.storage_selected_pool = 0;
                }
                ui.storage_status = format!(
                    "{} pool(s), {} volume(s) on {}.",
                    pools.len(),
                    volumes.len(),
                    ui.connection.uri()
                );
                ui.storage_pools = pools;
                ui.storage_volumes = volumes;
                ui.storage_vm = inventory;
                ui.storage_host_nvme = host_nvme;
            }
            Err(error) => {
                ui.storage_error = error;
                ui.storage_status.clear();
            }
        }
    }
    if let Some(storage) = storage_weak.upgrade() {
        refresh_storage(&storage, &lock_state(state));
    }
}

fn request_create_volume(
    window_weak: &slint::Weak<AppWindow>,
    preferences_weak: &slint::Weak<PreferencesWindow>,
    storage_weak: &slint::Weak<StorageWindow>,
    state: Arc<Mutex<UiState>>,
) {
    let request = {
        let ui = lock_state(&state);
        veyron_core::storage::CreateVolumeRequest {
            pool: selected_pool_name(&ui).unwrap_or_default(),
            name: ui.storage_volume_name.clone(),
            format: format_from_index(ui.storage_volume_format_index),
            size_gib: ui.storage_volume_size_gib.max(0) as u32,
            confirmed: ui.storage_create_confirmed,
        }
    };
    run_storage_mutation(
        window_weak,
        preferences_weak,
        storage_weak,
        state,
        "Creating volume…",
        move |runtime, _uri| {
            runtime
                .create_volume(request)
                .map(|volume| format!("Created volume {}.", volume.name))
                .map_err(|error| error_message(&error))
        },
    );
}

fn request_resize_volume(
    window_weak: &slint::Weak<AppWindow>,
    preferences_weak: &slint::Weak<PreferencesWindow>,
    storage_weak: &slint::Weak<StorageWindow>,
    state: Arc<Mutex<UiState>>,
) {
    let request = {
        let ui = lock_state(&state);
        let Some(volume) = selected_volume(&ui) else {
            return;
        };
        veyron_core::storage::ResizeVolumeRequest {
            pool: volume.pool.clone(),
            name: volume.name.clone(),
            size_gib: ui.storage_resize_size_gib.max(0) as u32,
        }
    };
    run_storage_mutation(
        window_weak,
        preferences_weak,
        storage_weak,
        state,
        "Resizing volume…",
        move |runtime, _uri| {
            runtime
                .resize_volume(request)
                .map(|volume| format!("Resized volume {}.", volume.name))
                .map_err(|error| error_message(&error))
        },
    );
}

fn request_delete_volume(
    window_weak: &slint::Weak<AppWindow>,
    preferences_weak: &slint::Weak<PreferencesWindow>,
    storage_weak: &slint::Weak<StorageWindow>,
    state: Arc<Mutex<UiState>>,
) {
    let request = {
        let ui = lock_state(&state);
        let Some(volume) = selected_volume(&ui) else {
            return;
        };
        veyron_core::storage::DeleteVolumeRequest {
            pool: volume.pool.clone(),
            name: volume.name.clone(),
            confirmed: true,
        }
    };
    run_storage_mutation(
        window_weak,
        preferences_weak,
        storage_weak,
        state,
        "Deleting volume…",
        move |runtime, _uri| {
            runtime
                .delete_volume(request)
                .map(|_| "Deleted the selected volume.".to_string())
                .map_err(|error| error_message(&error))
        },
    );
}

fn request_attach_volume(
    window_weak: &slint::Weak<AppWindow>,
    preferences_weak: &slint::Weak<PreferencesWindow>,
    storage_weak: &slint::Weak<StorageWindow>,
    state: Arc<Mutex<UiState>>,
    create_new: bool,
) {
    let request = {
        let ui = lock_state(&state);
        let Some(vm_id) = storage_machine(&ui) else {
            return;
        };
        let bus = disk_bus_from_index(ui.storage_disk_bus_index);
        if create_new {
            veyron_core::storage::AttachDiskRequest {
                vm_id,
                path: String::new(),
                format: format_from_index(ui.storage_volume_format_index),
                bus,
                create: Some(veyron_core::storage::CreateVolumeRequest {
                    pool: selected_pool_name(&ui).unwrap_or_default(),
                    name: ui.storage_volume_name.clone(),
                    format: format_from_index(ui.storage_volume_format_index),
                    size_gib: ui.storage_volume_size_gib.max(0) as u32,
                    confirmed: ui.storage_create_confirmed,
                }),
            }
        } else {
            let Some(volume) = selected_volume(&ui) else {
                return;
            };
            veyron_core::storage::AttachDiskRequest {
                vm_id,
                path: volume.path.clone(),
                format: volume.format,
                bus,
                create: None,
            }
        }
    };
    run_storage_mutation(
        window_weak,
        preferences_weak,
        storage_weak,
        state,
        "Attaching disk…",
        move |runtime, _uri| {
            let live = runtime.power_state(&request.vm_id).ok() == Some(VmPowerState::Running);
            runtime
                .attach_disk(request)
                .map(|_| if live {
                    "Attached disk to the running guest and saved it for next boot. The backing file is unchanged.".to_string()
                } else {
                    "Attached the disk. The volume stays in the pool.".to_string()
                })
                .map_err(|error| error_message(&error))
        },
    );
}

fn request_detach_disk(
    window_weak: &slint::Weak<AppWindow>,
    preferences_weak: &slint::Weak<PreferencesWindow>,
    storage_weak: &slint::Weak<StorageWindow>,
    state: Arc<Mutex<UiState>>,
) {
    let request = {
        let ui = lock_state(&state);
        let Some(vm_id) = storage_machine(&ui) else {
            return;
        };
        let Some(disk) = selected_disk(&ui) else {
            return;
        };
        veyron_core::storage::DetachDiskRequest {
            vm_id,
            target: disk.target.clone(),
            confirmed: true,
        }
    };
    run_storage_mutation(
        window_weak,
        preferences_weak,
        storage_weak,
        state,
        "Detaching disk…",
        move |runtime, _uri| {
            runtime
                .detach_disk(request)
                .map(|_| "Detached the disk. The volume was left in place.".to_string())
                .map_err(|error| error_message(&error))
        },
    );
}

fn request_add_cdrom(
    window_weak: &slint::Weak<AppWindow>,
    preferences_weak: &slint::Weak<PreferencesWindow>,
    storage_weak: &slint::Weak<StorageWindow>,
    state: Arc<Mutex<UiState>>,
) {
    let request = {
        let ui = lock_state(&state);
        let Some(vm_id) = storage_machine(&ui) else {
            return;
        };
        veyron_core::storage::AddCdromRequest {
            vm_id,
            bus: cd_bus_from_index(ui.storage_cd_bus_index),
        }
    };
    run_storage_mutation(
        window_weak,
        preferences_weak,
        storage_weak,
        state,
        "Adding CD/DVD drive…",
        move |runtime, _uri| {
            runtime
                .add_cdrom(request)
                .map(|_| "Added a CD/DVD drive.".to_string())
                .map_err(|error| error_message(&error))
        },
    );
}

fn request_remove_cdrom(
    window_weak: &slint::Weak<AppWindow>,
    preferences_weak: &slint::Weak<PreferencesWindow>,
    storage_weak: &slint::Weak<StorageWindow>,
    state: Arc<Mutex<UiState>>,
) {
    let request = {
        let ui = lock_state(&state);
        let Some(vm_id) = storage_machine(&ui) else {
            return;
        };
        let Some(disk) = selected_optical(&ui) else {
            return;
        };
        veyron_core::storage::RemoveCdromRequest {
            vm_id,
            target: disk.target.clone(),
        }
    };
    run_storage_mutation(
        window_weak,
        preferences_weak,
        storage_weak,
        state,
        "Removing CD/DVD drive…",
        move |runtime, _uri| {
            runtime
                .remove_cdrom(request)
                .map(|_| "Removed the CD/DVD drive.".to_string())
                .map_err(|error| error_message(&error))
        },
    );
}

fn request_attach_iso(
    window_weak: &slint::Weak<AppWindow>,
    preferences_weak: &slint::Weak<PreferencesWindow>,
    storage_weak: &slint::Weak<StorageWindow>,
    state: Arc<Mutex<UiState>>,
) {
    let request = {
        let ui = lock_state(&state);
        let Some(vm_id) = storage_machine(&ui) else {
            return;
        };
        let Some(disk) = selected_optical(&ui) else {
            return;
        };
        veyron_core::storage::AttachIsoRequest {
            vm_id,
            target: disk.target.clone(),
            iso_path: ui.storage_iso_path.clone(),
        }
    };
    run_storage_mutation(
        window_weak,
        preferences_weak,
        storage_weak,
        state,
        "Attaching ISO…",
        move |runtime, _uri| {
            runtime
                .attach_iso(request)
                .map(|_| "Attached installation media.".to_string())
                .map_err(|error| error_message(&error))
        },
    );
}

fn request_detach_iso(
    window_weak: &slint::Weak<AppWindow>,
    preferences_weak: &slint::Weak<PreferencesWindow>,
    storage_weak: &slint::Weak<StorageWindow>,
    state: Arc<Mutex<UiState>>,
) {
    let request = {
        let ui = lock_state(&state);
        let Some(vm_id) = storage_machine(&ui) else {
            return;
        };
        let Some(disk) = selected_optical(&ui) else {
            return;
        };
        veyron_core::storage::DetachIsoRequest {
            vm_id,
            target: disk.target.clone(),
        }
    };
    run_storage_mutation(
        window_weak,
        preferences_weak,
        storage_weak,
        state,
        "Ejecting ISO…",
        move |runtime, _uri| {
            runtime
                .detach_iso(request)
                .map(|_| "Ejected installation media.".to_string())
                .map_err(|error| error_message(&error))
        },
    );
}

fn run_storage_mutation(
    window_weak: &slint::Weak<AppWindow>,
    preferences_weak: &slint::Weak<PreferencesWindow>,
    storage_weak: &slint::Weak<StorageWindow>,
    state: Arc<Mutex<UiState>>,
    status: &str,
    op: impl FnOnce(&AppRuntime, &str) -> Result<String, String> + Send + 'static,
) {
    let (runtime, uri, operation) = {
        let mut ui = lock_state(&state);
        if ui.preview || ui.storage_busy {
            return;
        }
        ui.storage_busy = true;
        ui.storage_error.clear();
        ui.storage_status = status.into();
        (
            Arc::clone(&ui.runtime),
            ui.connection.uri().to_string(),
            ui.activity.begin("Storage", status),
        )
    };
    if let Some(storage) = storage_weak.upgrade() {
        refresh_storage(&storage, &lock_state(&state));
    }
    let window_weak = window_weak.clone();
    let preferences_weak = preferences_weak.clone();
    let storage_weak = storage_weak.clone();
    let state_for_ui = Arc::clone(&state);
    std::thread::spawn(move || {
        let result = runtime
            .connect_hypervisor(&uri)
            .map_err(|error| error_message(&error))
            .and_then(|_| op(&runtime, &uri));
        operation.record(&result);
        let _ = slint::invoke_from_event_loop(move || {
            {
                let mut ui = lock_state(&state_for_ui);
                ui.storage_busy = false;
                match &result {
                    Ok(message) => {
                        ui.storage_status = message.clone();
                        ui.storage_error.clear();
                    }
                    Err(error) => {
                        ui.storage_status = "The storage change was not applied.".into();
                        ui.storage_error = error.clone();
                    }
                }
            }
            if result.is_ok() {
                request_storage(
                    &window_weak,
                    &preferences_weak,
                    &storage_weak,
                    Arc::clone(&state_for_ui),
                );
                if let (Some(window), Some(preferences)) =
                    (window_weak.upgrade(), preferences_weak.upgrade())
                {
                    let uri = lock_state(&state_for_ui).connection.uri().to_string();
                    request_inventory(
                        &window,
                        &preferences,
                        slint::Weak::default(),
                        storage_weak.clone(),
                        Arc::clone(&state_for_ui),
                        uri,
                    );
                }
            } else if let Some(storage) = storage_weak.upgrade() {
                refresh_storage(&storage, &lock_state(&state_for_ui));
            }
        });
    });
}

fn sync_storage_from_window(storage: &StorageWindow, state: &Arc<Mutex<UiState>>) {
    let mut ui = lock_state(state);
    ui.storage_volume_name = storage.get_volume_name().to_string();
    ui.storage_volume_size_gib = storage.get_volume_size_gib();
    ui.storage_volume_format_index = storage.get_volume_format_index();
    ui.storage_resize_size_gib = storage.get_resize_size_gib();
    ui.storage_create_confirmed = storage.get_create_confirmed();
    ui.storage_disk_bus_index = storage.get_disk_bus_index();
    ui.storage_cd_bus_index = storage.get_cd_bus_index();
    ui.storage_iso_path = storage.get_iso_path().to_string();
}

fn refresh_storage(window: &StorageWindow, state: &UiState) {
    window.set_theme_index(state.theme.index());
    window.set_connection_uri(state.connection.uri().into());
    window.set_busy(state.storage_busy);
    window.set_status_text(state.storage_status.as_str().into());
    window.set_error_text(state.storage_error.as_str().into());
    window.set_selected_pool(state.storage_selected_pool);
    window.set_selected_volume(state.storage_selected_volume);
    window.set_selected_disk(state.storage_selected_disk);
    window.set_selected_optical(state.storage_selected_optical);
    window.set_volume_name(state.storage_volume_name.as_str().into());
    window.set_volume_size_gib(state.storage_volume_size_gib);
    window.set_volume_format_index(state.storage_volume_format_index);
    window.set_resize_size_gib(state.storage_resize_size_gib);
    window.set_create_confirmed(state.storage_create_confirmed);
    let machine = find_machine(state, storage_machine(state).as_ref());
    window.set_disk_bus_index(
        if machine.is_some_and(|item| item.state == VmPowerState::Running) {
            0 // Live disk hotplug currently supports the verified VirtIO bus only.
        } else {
            state.storage_disk_bus_index
        },
    );
    window.set_cd_bus_index(state.storage_cd_bus_index);
    window.set_iso_path(state.storage_iso_path.as_str().into());
    window.set_vm_selected(machine.is_some());
    window.set_vm_name(machine.map(|item| item.name.as_str()).unwrap_or("").into());
    window.set_editable(machine.is_some_and(|item| item.state == VmPowerState::ShutOff));
    window.set_live_editable(machine.is_some_and(|item| item.state == VmPowerState::Running));
    window.set_pool_entries(detail_model(pool_entries(&state.storage_pools)));
    window.set_volume_entries(detail_model(volume_entries(&state.storage_volumes)));
    let disks = state
        .storage_vm
        .as_ref()
        .map(|inventory| inventory.disks.as_slice())
        .unwrap_or(&[]);
    let optical = state
        .storage_vm
        .as_ref()
        .map(|inventory| inventory.optical.as_slice())
        .unwrap_or(&[]);
    window.set_disk_entries(detail_model(disk_entries(disks)));
    window.set_optical_entries(detail_model(disk_entries(optical)));
    window.set_host_nvme_entries(detail_model(host_nvme_entries(&state.storage_host_nvme)));
    window.set_attached_media(attached_media(state.storage_vm.as_ref()).into());
    window.invoke_apply_theme();
}

fn selected_pool_name(state: &UiState) -> Option<String> {
    usize::try_from(state.storage_selected_pool)
        .ok()
        .and_then(|index| state.storage_pools.get(index))
        .map(|pool| pool.name.clone())
}

fn selected_volume(state: &UiState) -> Option<&veyron_core::storage::StorageVolumeSummary> {
    usize::try_from(state.storage_selected_volume)
        .ok()
        .and_then(|index| state.storage_volumes.get(index))
}

fn selected_disk(state: &UiState) -> Option<&veyron_core::storage::VmDiskInfo> {
    usize::try_from(state.storage_selected_disk)
        .ok()
        .and_then(|index| state.storage_vm.as_ref()?.disks.get(index))
}

fn selected_optical(state: &UiState) -> Option<&veyron_core::storage::VmDiskInfo> {
    usize::try_from(state.storage_selected_optical)
        .ok()
        .and_then(|index| state.storage_vm.as_ref()?.optical.get(index))
}

fn bind_network_window(
    window: &AppWindow,
    preferences: &PreferencesWindow,
    confirm: &ConfirmWindow,
    network: &NetworkWindow,
    state: Arc<Mutex<UiState>>,
) {
    let window_weak = window.as_weak();
    let preferences_weak = preferences.as_weak();
    let confirm_weak = confirm.as_weak();
    let network_weak = network.as_weak();

    network.on_network_selected({
        let state = Arc::clone(&state);
        let network_weak = network_weak.clone();
        move |index| {
            {
                let mut ui = lock_state(&state);
                ui.network_selected = index;
                if let Some(selected) = selected_network(&ui).cloned() {
                    fill_network_form(&mut ui, &selected);
                }
            }
            if let Some(network) = network_weak.upgrade() {
                refresh_network(&network, &lock_state(&state));
            }
        }
    });
    network.on_nic_selected({
        let state = Arc::clone(&state);
        let network_weak = network_weak.clone();
        move |index| {
            {
                let mut ui = lock_state(&state);
                ui.network_selected_nic = index;
                if let Some(nic) = selected_draft_nic(&ui).cloned() {
                    let (attachment, model, source, mac) = nic_draft_from(&nic);
                    ui.nic_attachment_index = attachment;
                    ui.nic_model_index = model;
                    ui.nic_mac = mac;
                    ui.nic_source_index = source_index_for(&ui, &source);
                }
            }
            if let Some(network) = network_weak.upgrade() {
                refresh_network(&network, &lock_state(&state));
            }
        }
    });
    network.on_network_mode_changed({
        let state = Arc::clone(&state);
        let network_weak = network_weak.clone();
        move |index| {
            lock_state(&state).network_mode_index = index;
            if let Some(network) = network_weak.upgrade() {
                refresh_network(&network, &lock_state(&state));
            }
        }
    });
    network.on_nic_attachment_changed({
        let state = Arc::clone(&state);
        let network_weak = network_weak.clone();
        move |index| {
            {
                let mut ui = lock_state(&state);
                ui.nic_attachment_index = index;
                ui.nic_source_index = 0;
            }
            if let Some(network) = network_weak.upgrade() {
                refresh_network(&network, &lock_state(&state));
            }
        }
    });
    network.on_refresh_requested({
        let state = Arc::clone(&state);
        let window_weak = window_weak.clone();
        let preferences_weak = preferences_weak.clone();
        let network_weak = network_weak.clone();
        move || {
            request_network(
                &window_weak,
                &preferences_weak,
                &network_weak,
                Arc::clone(&state),
            );
        }
    });
    network.on_create_network({
        let state = Arc::clone(&state);
        let window_weak = window_weak.clone();
        let preferences_weak = preferences_weak.clone();
        let network_weak = network_weak.clone();
        move || {
            if let Some(network) = network_weak.upgrade() {
                sync_network_from_window(&network, &state);
            }
            request_create_network(
                &window_weak,
                &preferences_weak,
                &network_weak,
                Arc::clone(&state),
            );
        }
    });
    network.on_update_network({
        let state = Arc::clone(&state);
        let window_weak = window_weak.clone();
        let preferences_weak = preferences_weak.clone();
        let network_weak = network_weak.clone();
        move || {
            if let Some(network) = network_weak.upgrade() {
                sync_network_from_window(&network, &state);
            }
            request_update_network(
                &window_weak,
                &preferences_weak,
                &network_weak,
                Arc::clone(&state),
            );
        }
    });
    network.on_start_network({
        let state = Arc::clone(&state);
        let window_weak = window_weak.clone();
        let preferences_weak = preferences_weak.clone();
        let network_weak = network_weak.clone();
        move || {
            request_start_network(
                &window_weak,
                &preferences_weak,
                &network_weak,
                Arc::clone(&state),
            );
        }
    });
    network.on_repair_network({
        let state = Arc::clone(&state);
        let window_weak = window_weak.clone();
        let preferences_weak = preferences_weak.clone();
        let network_weak = network_weak.clone();
        move || {
            let Some(name) = selected_network(&lock_state(&state))
                .filter(|network| !network.health.missing_rules.is_empty())
                .map(|network| network.name.clone())
            else {
                return;
            };
            run_network_mutation(
                &window_weak,
                &preferences_weak,
                &network_weak,
                Arc::clone(&state),
                "Adding the missing firewall rules…",
                move |runtime, _| {
                    let network = runtime
                        .repair_network(&name)
                        .map_err(|error| error_message(&error))?;
                    if network.health.is_good() {
                        Ok(format!(
                            "The firewall now lets guests of {name} through. A running guest gets its address within a few minutes, or at once if you disconnect and reconnect its network."
                        ))
                    } else {
                        Err(network.health.summary())
                    }
                },
            );
        }
    });
    network.on_stop_network({
        let state = Arc::clone(&state);
        let window_weak = window_weak.clone();
        let preferences_weak = preferences_weak.clone();
        let network_weak = network_weak.clone();
        move || {
            request_stop_network(
                &window_weak,
                &preferences_weak,
                &network_weak,
                Arc::clone(&state),
            );
        }
    });
    network.on_delete_network({
        let state = Arc::clone(&state);
        let confirm_weak = confirm_weak.clone();
        let network_weak = network_weak.clone();
        move || {
            if let Some(network) = network_weak.upgrade() {
                sync_network_from_window(&network, &state);
            }
            let ui = lock_state(&state);
            let Some(selected) = selected_network(&ui) else {
                return;
            };
            let Some(confirm) = confirm_weak.upgrade() else {
                return;
            };
            confirm.set_theme_index(ui.theme.index());
            confirm.invoke_apply_theme();
            confirm.set_heading(format!("Delete network {}?", selected.name).into());
            confirm.set_body(
                "Deleting a virtual network removes its libvirt definition. Connected guests must be detached first."
                    .into(),
            );
            confirm.set_note(
                "Host bridges, interfaces, routes, and firewall rules stay unchanged.".into(),
            );
            confirm.set_show_delete_storage(false);
            confirm.set_delete_storage(false);
            confirm.set_confirm_label("Delete Network".into());
            drop(ui);
            lock_state(&state).ask_to_confirm(ConfirmKind::DeleteNetwork);
            let _ = confirm.show();
        }
    });
    network.on_attach_nic({
        let state = Arc::clone(&state);
        let network_weak = network_weak.clone();
        move || {
            if let Some(network) = network_weak.upgrade() {
                sync_network_from_window(&network, &state);
            }
            {
                let mut ui = lock_state(&state);
                match nic_from_editor(&ui) {
                    Ok(nic) => {
                        ui.network_nic_draft.push(nic);
                        ui.network_selected_nic = (ui.network_nic_draft.len() as i32) - 1;
                        ui.network_error.clear();
                        ui.network_status =
                            "Interface added to the draft. Review the changes before applying."
                                .into();
                    }
                    Err(error) => ui.network_error = error,
                }
            }
            if let Some(network) = network_weak.upgrade() {
                refresh_network(&network, &lock_state(&state));
            }
        }
    });
    network.on_update_nic({
        let state = Arc::clone(&state);
        let network_weak = network_weak.clone();
        move || {
            if let Some(network) = network_weak.upgrade() {
                sync_network_from_window(&network, &state);
            }
            {
                let mut ui = lock_state(&state);
                let index = ui.network_selected_nic;
                match nic_from_editor(&ui) {
                    Ok(mut nic) => {
                        if let Some(existing) = usize::try_from(index)
                            .ok()
                            .and_then(|index| ui.network_nic_draft.get_mut(index))
                        {
                            nic.index = existing.index;
                            *existing = nic;
                            ui.network_error.clear();
                            ui.network_status =
                                "Interface draft updated. Review the changes before applying."
                                    .into();
                        }
                    }
                    Err(error) => ui.network_error = error,
                }
            }
            if let Some(network) = network_weak.upgrade() {
                refresh_network(&network, &lock_state(&state));
            }
        }
    });
    network.on_detach_nic({
        let state = Arc::clone(&state);
        let confirm_weak = confirm_weak.clone();
        let network_weak = network_weak.clone();
        move || {
            if let Some(network) = network_weak.upgrade() {
                sync_network_from_window(&network, &state);
            }
            let ui = lock_state(&state);
            if selected_draft_nic(&ui).is_none() {
                return;
            }
            let Some(confirm) = confirm_weak.upgrade() else {
                return;
            };
            confirm.set_theme_index(ui.theme.index());
            confirm.invoke_apply_theme();
            confirm.set_heading("Detach network interface?".into());
            confirm.set_body(
                "The selected interface is removed from the powered-off virtual machine.".into(),
            );
            confirm.set_note(
                "Running guests are not disconnected. Disk identities and PCI assignments stay unchanged."
                    .into(),
            );
            confirm.set_show_delete_storage(false);
            confirm.set_delete_storage(false);
            confirm.set_confirm_label("Detach Interface".into());
            drop(ui);
            lock_state(&state).ask_to_confirm(ConfirmKind::DetachNic);
            let _ = confirm.show();
        }
    });
    network.on_attach_live_nic({
        let state = Arc::clone(&state);
        let confirm_weak = confirm_weak.clone();
        move || {
            let mut ui = lock_state(&state);
            let Some(machine) = running_machine(&ui) else {
                return;
            };
            let Some(confirm) = confirm_weak.upgrade() else {
                return;
            };
            confirm.set_theme_index(ui.theme.index());
            confirm.invoke_apply_theme();
            confirm.set_heading(format!("Attach an interface to {}?", machine.name).into());
            confirm.set_body(
                "A VirtIO interface with QEMU user-mode networking is added to the running virtual machine and to its saved definition."
                    .into(),
            );
            confirm.set_note(
                "It can be removed only after the virtual machine is powered off. Host bridges, interfaces, routes, and firewall rules stay unchanged."
                    .into(),
            );
            confirm.set_show_delete_storage(false);
            confirm.set_delete_storage(false);
            confirm.set_confirm_label("Attach Interface".into());
            ui.ask_to_confirm(ConfirmKind::AttachLiveNic);
            drop(ui);
            let _ = confirm.show();
        }
    });
    network.on_review_nics({
        let state = Arc::clone(&state);
        let network_weak = network_weak.clone();
        move || {
            {
                let mut ui = lock_state(&state);
                let original = ui
                    .network_nics
                    .as_ref()
                    .map(|inventory| inventory.interfaces.clone())
                    .unwrap_or_default();
                match ui
                    .runtime
                    .review_nic_changes(&original, &ui.network_nic_draft)
                {
                    Ok(review) => {
                        ui.network_review = review.changes;
                        ui.network_error.clear();
                        ui.network_status =
                            "Review the interface changes, then confirm apply.".into();
                    }
                    Err(error) => {
                        ui.network_review.clear();
                        ui.network_error = error_message(&error);
                    }
                }
            }
            if let Some(network) = network_weak.upgrade() {
                refresh_network(&network, &lock_state(&state));
            }
        }
    });
    network.on_apply_nics({
        let state = Arc::clone(&state);
        let window_weak = window_weak.clone();
        let preferences_weak = preferences_weak.clone();
        let network_weak = network_weak.clone();
        move || {
            if let Some(network) = network_weak.upgrade() {
                sync_network_from_window(&network, &state);
            }
            request_apply_nics(
                &window_weak,
                &preferences_weak,
                &network_weak,
                Arc::clone(&state),
            );
        }
    });
    network.on_close_requested({
        let state = Arc::clone(&state);
        let network_weak = network_weak.clone();
        move || {
            lock_state(&state).network_open = false;
            if let Some(network) = network_weak.upgrade() {
                let _ = network.hide();
            }
        }
    });
}

fn open_network(
    window_weak: &slint::Weak<AppWindow>,
    preferences_weak: &slint::Weak<PreferencesWindow>,
    network_weak: &slint::Weak<NetworkWindow>,
    state: Arc<Mutex<UiState>>,
) {
    if lock_state(&state).preview {
        return;
    }
    lock_state(&state).network_open = true;
    if let Some(network) = network_weak.upgrade() {
        network.set_theme_index(lock_state(&state).theme.index());
        network.invoke_apply_theme();
        refresh_network(&network, &lock_state(&state));
        let _ = network.show();
    }
    request_network(window_weak, preferences_weak, network_weak, state);
}

fn request_network(
    window_weak: &slint::Weak<AppWindow>,
    preferences_weak: &slint::Weak<PreferencesWindow>,
    network_weak: &slint::Weak<NetworkWindow>,
    state: Arc<Mutex<UiState>>,
) {
    let (runtime, uri, vm_id) = {
        let mut ui = lock_state(&state);
        if ui.preview {
            return;
        }
        ui.network_busy = true;
        ui.network_error.clear();
        ui.network_status = format!("Loading networks from {}…", ui.connection.uri());
        (
            Arc::clone(&ui.runtime),
            ui.connection.uri().to_string(),
            ui.selected_id.clone(),
        )
    };
    if let Some(network) = network_weak.upgrade() {
        refresh_network(&network, &lock_state(&state));
    }
    let window_weak = window_weak.clone();
    let preferences_weak = preferences_weak.clone();
    let network_weak = network_weak.clone();
    let state_for_ui = Arc::clone(&state);
    std::thread::spawn(move || {
        let result = load_network(&runtime, &uri, vm_id.as_deref());
        let _ = slint::invoke_from_event_loop(move || {
            apply_network_result(&state_for_ui, &network_weak, result);
            let _ = (&window_weak, &preferences_weak);
        });
    });
}

fn load_network(
    runtime: &AppRuntime,
    uri: &str,
    vm_id: Option<&str>,
) -> Result<
    (
        Vec<veyron_core::network::VirtualNetworkSummary>,
        Vec<veyron_core::network::HostBridge>,
        Option<veyron_core::network::VmNicInventory>,
    ),
    String,
> {
    runtime
        .connect_hypervisor(uri)
        .map_err(|error| error_message(&error))?;
    let networks = runtime
        .list_networks()
        .map_err(|error| error_message(&error))?;
    let bridges = runtime
        .list_host_bridges()
        .map_err(|error| error_message(&error))?;
    let nics = match vm_id {
        Some(id) => Some(
            runtime
                .vm_nics(&VmId::new(id))
                .map_err(|error| error_message(&error))?,
        ),
        None => None,
    };
    Ok((networks, bridges, nics))
}

fn apply_network_result(
    state: &Arc<Mutex<UiState>>,
    network_weak: &slint::Weak<NetworkWindow>,
    result: Result<
        (
            Vec<veyron_core::network::VirtualNetworkSummary>,
            Vec<veyron_core::network::HostBridge>,
            Option<veyron_core::network::VmNicInventory>,
        ),
        String,
    >,
) {
    {
        let mut ui = lock_state(state);
        ui.network_busy = false;
        match result {
            Ok((networks, bridges, nics)) => {
                ui.networks = networks;
                ui.host_bridges = bridges;
                ui.network_nics = nics.clone();
                ui.network_nic_draft = nics
                    .map(|inventory| inventory.interfaces)
                    .unwrap_or_default();
                ui.network_review.clear();
                ui.nic_confirmed = false;
                if ui.network_selected < 0 || ui.network_selected >= ui.networks.len() as i32 {
                    ui.network_selected = if ui.networks.is_empty() { -1 } else { 0 };
                }
                if ui.network_selected_nic >= ui.network_nic_draft.len() as i32 {
                    ui.network_selected_nic = if ui.network_nic_draft.is_empty() {
                        -1
                    } else {
                        0
                    };
                }
                if let Some(selected) = selected_network(&ui).cloned() {
                    fill_network_form(&mut ui, &selected);
                }
                ui.network_status = if ui.networks.is_empty() {
                    "No virtual networks are defined on this connection.".into()
                } else {
                    format!("Loaded {} virtual network(s).", ui.networks.len())
                };
                ui.network_error.clear();
            }
            Err(error) => {
                ui.network_error = error;
            }
        }
    }
    if let Some(network) = network_weak.upgrade() {
        refresh_network(&network, &lock_state(state));
    }
}

fn request_create_network(
    window_weak: &slint::Weak<AppWindow>,
    preferences_weak: &slint::Weak<PreferencesWindow>,
    network_weak: &slint::Weak<NetworkWindow>,
    state: Arc<Mutex<UiState>>,
) {
    let request = create_network_request(&lock_state(&state));
    let request = match request {
        Ok(request) => request,
        Err(error) => {
            lock_state(&state).network_error = error;
            if let Some(network) = network_weak.upgrade() {
                refresh_network(&network, &lock_state(&state));
            }
            return;
        }
    };
    run_network_mutation(
        window_weak,
        preferences_weak,
        network_weak,
        state,
        "Creating virtual network…",
        move |runtime, _uri| {
            runtime
                .create_network(request)
                .map(|network| format!("Created virtual network {}.", network.name))
                .map_err(|error| error_message(&error))
        },
    );
}

fn request_update_network(
    window_weak: &slint::Weak<AppWindow>,
    preferences_weak: &slint::Weak<PreferencesWindow>,
    network_weak: &slint::Weak<NetworkWindow>,
    state: Arc<Mutex<UiState>>,
) {
    let request = update_network_request(&lock_state(&state));
    let request = match request {
        Ok(request) => request,
        Err(error) => {
            lock_state(&state).network_error = error;
            if let Some(network) = network_weak.upgrade() {
                refresh_network(&network, &lock_state(&state));
            }
            return;
        }
    };
    run_network_mutation(
        window_weak,
        preferences_weak,
        network_weak,
        state,
        "Updating virtual network…",
        move |runtime, _uri| {
            runtime
                .update_network(request)
                .map(|network| format!("Updated inactive network {}.", network.name))
                .map_err(|error| error_message(&error))
        },
    );
}

fn request_start_network(
    window_weak: &slint::Weak<AppWindow>,
    preferences_weak: &slint::Weak<PreferencesWindow>,
    network_weak: &slint::Weak<NetworkWindow>,
    state: Arc<Mutex<UiState>>,
) {
    let Some(name) = selected_network(&lock_state(&state)).map(|network| network.name.clone())
    else {
        return;
    };
    run_network_mutation(
        window_weak,
        preferences_weak,
        network_weak,
        state,
        "Starting virtual network…",
        move |runtime, _uri| {
            runtime
                .start_network(veyron_core::network::StartNetworkRequest { name })
                .map(|network| format!("Started virtual network {}.", network.name))
                .map_err(|error| error_message(&error))
        },
    );
}

fn request_stop_network(
    window_weak: &slint::Weak<AppWindow>,
    preferences_weak: &slint::Weak<PreferencesWindow>,
    network_weak: &slint::Weak<NetworkWindow>,
    state: Arc<Mutex<UiState>>,
) {
    let Some(name) = selected_network(&lock_state(&state)).map(|network| network.name.clone())
    else {
        return;
    };
    run_network_mutation(
        window_weak,
        preferences_weak,
        network_weak,
        state,
        "Stopping virtual network…",
        move |runtime, _uri| {
            runtime
                .stop_network(veyron_core::network::StopNetworkRequest { name })
                .map(|network| format!("Stopped virtual network {}.", network.name))
                .map_err(|error| error_message(&error))
        },
    );
}

fn request_delete_network(
    window_weak: &slint::Weak<AppWindow>,
    preferences_weak: &slint::Weak<PreferencesWindow>,
    network_weak: &slint::Weak<NetworkWindow>,
    state: Arc<Mutex<UiState>>,
) {
    let Some(name) = selected_network(&lock_state(&state)).map(|network| network.name.clone())
    else {
        return;
    };
    run_network_mutation(
        window_weak,
        preferences_weak,
        network_weak,
        state,
        "Deleting virtual network…",
        move |runtime, _uri| {
            runtime
                .delete_network(veyron_core::network::DeleteNetworkRequest {
                    name: name.clone(),
                    confirmed: true,
                })
                .map(|_| format!("Deleted virtual network {name}."))
                .map_err(|error| error_message(&error))
        },
    );
}

/// The machine whose disks the storage window lists. Its actions apply to this
/// one, even when another machine has been selected in the meantime.
fn storage_machine(state: &UiState) -> Option<VmId> {
    state
        .storage_vm
        .as_ref()
        .map(|inventory| inventory.id.clone())
}

/// The machine whose interfaces the network window lists.
fn network_machine(state: &UiState) -> Option<VmId> {
    state
        .network_nics
        .as_ref()
        .map(|inventory| inventory.id.clone())
}

fn find_machine<'a>(state: &'a UiState, id: Option<&VmId>) -> Option<&'a VmSummary> {
    let id = id?;
    state.inventory.iter().find(|vm| vm.id == *id)
}

fn machine_name(state: &UiState, id: Option<&VmId>) -> String {
    find_machine(state, id)
        .map(|vm| vm.name.clone())
        .unwrap_or_default()
}

/// The machine of the network window, while it runs.
fn running_machine(state: &UiState) -> Option<&VmSummary> {
    let id = network_machine(state)?;
    state
        .inventory
        .iter()
        .find(|vm| vm.id == id && vm.state == VmPowerState::Running)
}

fn request_attach_live_nic(
    window_weak: &slint::Weak<AppWindow>,
    preferences_weak: &slint::Weak<PreferencesWindow>,
    network_weak: &slint::Weak<NetworkWindow>,
    state: Arc<Mutex<UiState>>,
) {
    let Some(vm_id) = running_machine(&lock_state(&state)).map(|machine| machine.id.clone()) else {
        return;
    };
    // The editor stays locked while the guest runs, so its MAC field describes
    // an existing interface. A new address is always generated.
    let request = veyron_core::network::AttachNicRequest {
        vm_id,
        attachment: veyron_core::vm::config::NetworkAttachment::Isolated,
        source: String::new(),
        model: veyron_core::vm::config::NetworkModel::Virtio,
        mac_address: String::new(),
        live: true,
        confirmed: true,
    };
    run_network_mutation(
        window_weak,
        preferences_weak,
        network_weak,
        state,
        "Attaching network interface to the running virtual machine…",
        move |runtime, _uri| {
            runtime
                .attach_nic(request)
                .map(|inventory| {
                    format!(
                        "Attached a live interface. {} interface(s) are present.",
                        inventory.interfaces.len()
                    )
                })
                .map_err(|error| error_message(&error))
        },
    );
}

fn request_detach_nic(
    window_weak: &slint::Weak<AppWindow>,
    preferences_weak: &slint::Weak<PreferencesWindow>,
    network_weak: &slint::Weak<NetworkWindow>,
    state: Arc<Mutex<UiState>>,
) {
    let request = {
        let mut ui = lock_state(&state);
        let Some(vm_id) = network_machine(&ui) else {
            return;
        };
        let Some(nic) = selected_draft_nic(&ui).cloned() else {
            return;
        };
        let live = ui.network_nics.as_ref().is_some_and(|inventory| {
            inventory.interfaces.iter().any(|item| {
                item.index == nic.index
                    && item.mac_address == nic.mac_address
                    && item.source == nic.source
            })
        });
        if !live {
            if let Ok(index) = usize::try_from(ui.network_selected_nic) {
                if index < ui.network_nic_draft.len() {
                    ui.network_nic_draft.remove(index);
                    ui.network_selected_nic = if ui.network_nic_draft.is_empty() {
                        -1
                    } else {
                        0
                    };
                    ui.network_status = "Removed the unapplied interface from the draft.".into();
                    ui.network_error.clear();
                }
            }
            drop(ui);
            if let Some(network) = network_weak.upgrade() {
                refresh_network(&network, &lock_state(&state));
            }
            return;
        }
        veyron_core::network::DetachNicRequest {
            vm_id,
            index: nic.index,
            confirmed: true,
        }
    };
    run_network_mutation(
        window_weak,
        preferences_weak,
        network_weak,
        state,
        "Detaching network interface…",
        move |runtime, _uri| {
            runtime
                .detach_nic(request)
                .map(|inventory| {
                    format!(
                        "Detached interface. {} interface(s) remain.",
                        inventory.interfaces.len()
                    )
                })
                .map_err(|error| error_message(&error))
        },
    );
}

fn request_apply_nics(
    window_weak: &slint::Weak<AppWindow>,
    preferences_weak: &slint::Weak<PreferencesWindow>,
    network_weak: &slint::Weak<NetworkWindow>,
    state: Arc<Mutex<UiState>>,
) {
    let request = {
        let ui = lock_state(&state);
        let Some(vm_id) = network_machine(&ui) else {
            return;
        };
        let original = ui
            .network_nics
            .as_ref()
            .map(|inventory| inventory.interfaces.clone())
            .unwrap_or_default();
        veyron_core::network::ApplyNicChangesRequest {
            vm_id,
            original,
            edited: ui.network_nic_draft.clone(),
            confirmed: ui.nic_confirmed,
        }
    };
    run_network_mutation(
        window_weak,
        preferences_weak,
        network_weak,
        state,
        "Applying interface changes…",
        move |runtime, _uri| {
            runtime
                .apply_nic_changes(request)
                .map(|inventory| {
                    format!(
                        "Applied interface changes. {} interface(s) attached.",
                        inventory.interfaces.len()
                    )
                })
                .map_err(|error| error_message(&error))
        },
    );
}

fn run_network_mutation(
    window_weak: &slint::Weak<AppWindow>,
    preferences_weak: &slint::Weak<PreferencesWindow>,
    network_weak: &slint::Weak<NetworkWindow>,
    state: Arc<Mutex<UiState>>,
    status: &str,
    op: impl FnOnce(&AppRuntime, &str) -> Result<String, String> + Send + 'static,
) {
    let (runtime, uri, operation) = {
        let mut ui = lock_state(&state);
        if ui.preview || ui.network_busy {
            return;
        }
        ui.network_busy = true;
        ui.network_error.clear();
        ui.network_status = status.to_string();
        (
            Arc::clone(&ui.runtime),
            ui.connection.uri().to_string(),
            ui.activity.begin("Network", status),
        )
    };
    if let Some(network) = network_weak.upgrade() {
        refresh_network(&network, &lock_state(&state));
    }
    let window_weak = window_weak.clone();
    let preferences_weak = preferences_weak.clone();
    let network_weak = network_weak.clone();
    let state_for_ui = Arc::clone(&state);
    std::thread::spawn(move || {
        let result = runtime
            .connect_hypervisor(&uri)
            .map_err(|error| error_message(&error))
            .and_then(|_| op(&runtime, &uri));
        operation.record(&result);
        let _ = slint::invoke_from_event_loop(move || {
            {
                let mut ui = lock_state(&state_for_ui);
                ui.network_busy = false;
                match &result {
                    Ok(message) => {
                        ui.network_status = message.clone();
                        ui.network_error.clear();
                        ui.network_confirmed = false;
                        ui.nic_confirmed = false;
                    }
                    Err(error) => {
                        ui.network_status = "The network change was not applied.".into();
                        ui.network_error = error.clone();
                    }
                }
            }
            if result.is_ok() {
                request_network(
                    &window_weak,
                    &preferences_weak,
                    &network_weak,
                    Arc::clone(&state_for_ui),
                );
                if let (Some(window), Some(preferences)) =
                    (window_weak.upgrade(), preferences_weak.upgrade())
                {
                    let uri = lock_state(&state_for_ui).connection.uri().to_string();
                    request_inventory(
                        &window,
                        &preferences,
                        slint::Weak::default(),
                        slint::Weak::default(),
                        Arc::clone(&state_for_ui),
                        uri,
                    );
                }
            } else if let Some(network) = network_weak.upgrade() {
                refresh_network(&network, &lock_state(&state_for_ui));
            }
        });
    });
}

fn sync_network_from_window(network: &NetworkWindow, state: &Arc<Mutex<UiState>>) {
    let mut ui = lock_state(state);
    ui.network_name = network.get_network_name().to_string();
    ui.network_mode_index = network.get_network_mode_index();
    ui.network_subnet = network.get_subnet().to_string();
    ui.network_prefix = network.get_prefix();
    ui.network_dhcp_enabled = network.get_dhcp_enabled();
    ui.network_dhcp_start = network.get_dhcp_start().to_string();
    ui.network_dhcp_end = network.get_dhcp_end().to_string();
    ui.network_reservation_mac = network.get_reservation_mac().to_string();
    ui.network_reservation_ip = network.get_reservation_ip().to_string();
    ui.network_dns_forwarder = network.get_dns_forwarder().to_string();
    ui.network_bridge_index = network.get_bridge_index();
    ui.network_confirmed = network.get_network_confirmed();
    ui.nic_attachment_index = network.get_nic_attachment_index();
    ui.nic_model_index = network.get_nic_model_index();
    ui.nic_source_index = network.get_nic_source_index();
    ui.nic_mac = network.get_nic_mac().to_string();
    ui.nic_confirmed = network.get_nic_confirmed();
}

fn refresh_network(window: &NetworkWindow, state: &UiState) {
    window.set_theme_index(state.theme.index());
    window.set_connection_uri(state.connection.uri().into());
    window.set_busy(state.network_busy);
    window.set_status_text(state.network_status.as_str().into());
    window.set_error_text(state.network_error.as_str().into());
    window.set_selected_network(state.network_selected);
    window.set_selected_nic(state.network_selected_nic);
    window.set_network_name(state.network_name.as_str().into());
    window.set_network_mode_index(state.network_mode_index);
    window.set_subnet(state.network_subnet.as_str().into());
    window.set_prefix(state.network_prefix);
    window.set_dhcp_enabled(state.network_dhcp_enabled);
    window.set_dhcp_start(state.network_dhcp_start.as_str().into());
    window.set_dhcp_end(state.network_dhcp_end.as_str().into());
    window.set_reservation_mac(state.network_reservation_mac.as_str().into());
    window.set_reservation_ip(state.network_reservation_ip.as_str().into());
    window.set_dns_forwarder(state.network_dns_forwarder.as_str().into());
    window.set_bridge_index(state.network_bridge_index);
    window.set_network_confirmed(state.network_confirmed);
    window.set_nic_attachment_index(state.nic_attachment_index);
    window.set_nic_model_index(state.nic_model_index);
    window.set_nic_source_index(state.nic_source_index);
    window.set_nic_mac(state.nic_mac.as_str().into());
    window.set_nic_confirmed(state.nic_confirmed);
    window.set_bridged_available(!state.host_bridges.is_empty());
    window.set_network_editable(selected_network(state).is_some_and(|network| !network.active));
    let machine = find_machine(state, network_machine(state).as_ref());
    window.set_vm_selected(machine.is_some());
    window.set_vm_name(machine.map(|item| item.name.as_str()).unwrap_or("").into());
    window.set_editable(machine.is_some_and(|item| item.state == VmPowerState::ShutOff));
    window.set_live_nic_attach_available(running_machine(state).is_some());
    window.set_network_entries(detail_model(network_entries(&state.networks)));
    window.set_network_details(detail_model(network_details(selected_network(state))));
    window.set_firewall_blocks(
        selected_network(state).is_some_and(|network| !network.health.missing_rules.is_empty()),
    );
    window.set_nic_entries(detail_model(nic_entries(Some(
        &veyron_core::network::VmNicInventory {
            id: VmId::new(state.selected_id.clone().unwrap_or_default()),
            interfaces: state.network_nic_draft.clone(),
        },
    ))));
    window.set_review_entries(detail_model(state.network_review.clone()));
    window.set_bridge_names(string_model(
        state
            .host_bridges
            .iter()
            .map(|bridge| bridge.name.clone())
            .collect(),
    ));
    window.set_source_names(string_model(source_names(state)));
    window.invoke_apply_theme();
}

fn string_model(values: Vec<String>) -> slint::ModelRc<SharedString> {
    slint::ModelRc::new(slint::VecModel::from(
        values
            .into_iter()
            .map(SharedString::from)
            .collect::<Vec<_>>(),
    ))
}

fn selected_network(state: &UiState) -> Option<&veyron_core::network::VirtualNetworkSummary> {
    usize::try_from(state.network_selected)
        .ok()
        .and_then(|index| state.networks.get(index))
}

fn selected_draft_nic(state: &UiState) -> Option<&veyron_core::network::VmNicInfo> {
    usize::try_from(state.network_selected_nic)
        .ok()
        .and_then(|index| state.network_nic_draft.get(index))
}

fn source_names(state: &UiState) -> Vec<String> {
    match attachment_from_index(state.nic_attachment_index) {
        veyron_core::vm::config::NetworkAttachment::Bridged
        | veyron_core::vm::config::NetworkAttachment::Macvtap => state
            .host_bridges
            .iter()
            .map(|bridge| bridge.name.clone())
            .collect(),
        veyron_core::vm::config::NetworkAttachment::Isolated => {
            let mut names = vec!["user-mode".into()];
            names.extend(
                state
                    .networks
                    .iter()
                    .filter(|network| {
                        network.mode == veyron_core::network::VirtualNetworkMode::Isolated
                    })
                    .map(|network| network.name.clone()),
            );
            names
        }
        _ => state
            .networks
            .iter()
            .map(|network| network.name.clone())
            .collect(),
    }
}

fn source_index_for(state: &UiState, source: &str) -> i32 {
    let names = source_names(state);
    names
        .iter()
        .position(|name| name == source || (source.is_empty() && name == "user-mode"))
        .map(|index| index as i32)
        .unwrap_or(0)
}

fn selected_source(state: &UiState) -> String {
    let names = source_names(state);
    names
        .get(state.nic_source_index.max(0) as usize)
        .cloned()
        .unwrap_or_default()
}

fn nic_from_editor(state: &UiState) -> Result<veyron_core::network::VmNicInfo, String> {
    let attachment = attachment_from_index(state.nic_attachment_index);
    let mut source = selected_source(state);
    if matches!(
        attachment,
        veyron_core::vm::config::NetworkAttachment::Isolated
    ) && source == "user-mode"
    {
        source.clear();
    }
    if matches!(
        attachment,
        veyron_core::vm::config::NetworkAttachment::Bridged
    ) && source.is_empty()
    {
        return Err("No host bridge is available for a bridged interface.".into());
    }
    if matches!(
        attachment,
        veyron_core::vm::config::NetworkAttachment::Nat
            | veyron_core::vm::config::NetworkAttachment::HostOnly
    ) && source.is_empty()
    {
        return Err("Select a virtual network for this interface.".into());
    }
    Ok(veyron_core::network::VmNicInfo {
        index: state.network_nic_draft.len(),
        mac_address: state.nic_mac.trim().to_string(),
        model: model_from_index(state.nic_model_index),
        attachment,
        source,
    })
}

fn fill_network_form(state: &mut UiState, network: &veyron_core::network::VirtualNetworkSummary) {
    state.network_name = network.name.clone();
    state.network_mode_index = mode_index(network.mode);
    state.network_subnet = if network.subnet.is_empty() {
        state.network_subnet.clone()
    } else {
        network.subnet.clone()
    };
    state.network_prefix = i32::from(network.prefix.max(1));
    state.network_dhcp_enabled = network.dhcp_enabled;
    state.network_dhcp_start = network
        .dhcp_ranges
        .first()
        .map(|range| range.start.clone())
        .unwrap_or_default();
    state.network_dhcp_end = network
        .dhcp_ranges
        .first()
        .map(|range| range.end.clone())
        .unwrap_or_default();
    state.network_reservation_mac = network
        .reservations
        .first()
        .map(|item| item.mac.clone())
        .unwrap_or_default();
    state.network_reservation_ip = network
        .reservations
        .first()
        .map(|item| item.ip.clone())
        .unwrap_or_default();
    state.network_dns_forwarder = network.dns.forwarders.first().cloned().unwrap_or_default();
    state.network_bridge_index = state
        .host_bridges
        .iter()
        .position(|bridge| bridge.name == network.bridge)
        .map(|index| index as i32)
        .unwrap_or(0);
}

fn reservations_from_form(
    state: &UiState,
    existing: &[veyron_core::network::DhcpReservation],
) -> Vec<veyron_core::network::DhcpReservation> {
    if state.network_reservation_mac.trim().is_empty()
        && state.network_reservation_ip.trim().is_empty()
    {
        return existing.to_vec();
    }
    let mut reservations = existing.to_vec();
    let updated = veyron_core::network::DhcpReservation {
        mac: state.network_reservation_mac.trim().to_string(),
        ip: state.network_reservation_ip.trim().to_string(),
        name: String::new(),
    };
    if let Some(first) = reservations.first_mut() {
        *first = updated;
    } else {
        reservations.push(updated);
    }
    reservations
}

fn dns_forwarders_from_form(state: &UiState) -> Vec<String> {
    if state.network_dns_forwarder.trim().is_empty() {
        Vec::new()
    } else {
        vec![state.network_dns_forwarder.trim().to_string()]
    }
}

fn selected_bridge_name(state: &UiState) -> String {
    state
        .host_bridges
        .get(state.network_bridge_index.max(0) as usize)
        .map(|bridge| bridge.name.clone())
        .unwrap_or_default()
}

fn create_network_request(
    state: &UiState,
) -> Result<veyron_core::network::CreateNetworkRequest, String> {
    Ok(veyron_core::network::CreateNetworkRequest {
        name: state.network_name.clone(),
        mode: mode_from_index(state.network_mode_index),
        subnet: state.network_subnet.clone(),
        prefix: state.network_prefix.max(0) as u8,
        ipv4_address: String::new(),
        netmask: String::new(),
        dhcp_enabled: state.network_dhcp_enabled,
        dhcp_start: state.network_dhcp_start.clone(),
        dhcp_end: state.network_dhcp_end.clone(),
        reservations: reservations_from_form(state, &[]),
        dns_forwarders: dns_forwarders_from_form(state),
        dns_hosts: Vec::new(),
        bridge: selected_bridge_name(state),
        available_bridges: state
            .host_bridges
            .iter()
            .map(|bridge| bridge.name.clone())
            .collect(),
        confirmed: state.network_confirmed,
    })
}

fn update_network_request(
    state: &UiState,
) -> Result<veyron_core::network::UpdateNetworkRequest, String> {
    let Some(selected) = selected_network(state) else {
        return Err("Select a virtual network to edit.".into());
    };
    Ok(veyron_core::network::UpdateNetworkRequest {
        name: selected.name.clone(),
        mode: mode_from_index(state.network_mode_index),
        subnet: state.network_subnet.clone(),
        prefix: state.network_prefix.max(0) as u8,
        ipv4_address: selected.ipv4_address.clone(),
        netmask: selected.netmask.clone(),
        dhcp_enabled: state.network_dhcp_enabled,
        dhcp_start: state.network_dhcp_start.clone(),
        dhcp_end: state.network_dhcp_end.clone(),
        reservations: reservations_from_form(state, &selected.reservations),
        dns_forwarders: dns_forwarders_from_form(state),
        dns_hosts: selected.dns.hosts.clone(),
        bridge: selected_bridge_name(state),
        available_bridges: state
            .host_bridges
            .iter()
            .map(|bridge| bridge.name.clone())
            .collect(),
        confirmed: state.network_confirmed,
    })
}

fn selected_snapshot_summary(state: &UiState) -> Option<veyron_core::snapshot::SnapshotSummary> {
    let inventory = state.snapshots.as_ref()?;
    usize::try_from(state.selected_snapshot)
        .ok()
        .and_then(|index| inventory.snapshots.get(index).cloned())
}

fn sync_snapshot_form(window: &AppWindow, state: &Arc<Mutex<UiState>>) {
    let mut ui = lock_state(state);
    ui.snapshot_name = window.get_snapshot_name().to_string();
    ui.snapshot_description = window.get_snapshot_description().to_string();
    ui.snapshot_kind_index = window.get_snapshot_kind_index();
    ui.snapshot_include_memory = window.get_snapshot_include_memory();
    ui.snapshot_rename = window.get_snapshot_rename().to_string();
}

fn refresh_snapshot_panel(window: &AppWindow, state: &UiState) {
    let selected = state.selected_id.is_some();
    window.set_snapshots_placeholder(if selected {
        "Snapshots for the selected virtual machine.".into()
    } else {
        "Select a virtual machine to manage snapshots.".into()
    });
    window.set_snapshot_busy(state.snapshot_busy);
    window.set_snapshot_status(state.snapshot_status.as_str().into());
    window.set_snapshot_error(state.snapshot_error.as_str().into());
    window.set_snapshot_name(state.snapshot_name.as_str().into());
    window.set_snapshot_description(state.snapshot_description.as_str().into());
    window.set_snapshot_kind_index(state.snapshot_kind_index);
    window.set_snapshot_include_memory(state.snapshot_include_memory);
    window.set_snapshot_rename(state.snapshot_rename.as_str().into());
    window.set_selected_snapshot(state.selected_snapshot);
    window.set_snapshot_rename_available(
        selected_snapshot_summary(state).is_some_and(|snapshot| snapshot.rename_supported()),
    );
    let capabilities = state
        .snapshots
        .as_ref()
        .map(|inventory| inventory.capabilities.clone());
    let actions_enabled = selected
        && !state.preview
        && !state.snapshot_busy
        && !state.clone_busy
        && capabilities
            .as_ref()
            .map(|item| item.internal || item.external)
            .unwrap_or(true);
    window.set_snapshot_actions_enabled(actions_enabled);
    window.set_snapshot_memory_available(
        capabilities
            .as_ref()
            .map(|item| item.memory)
            .unwrap_or(false),
    );
    if let Some(inventory) = &state.snapshots {
        window.set_snapshot_banner(inventory_banner(inventory).into());
        let items = snapshot_entries(inventory)
            .into_iter()
            .map(|(name, summary)| SnapshotItem {
                name: name.into(),
                summary: summary.into(),
            })
            .collect::<Vec<_>>();
        window.set_snapshot_items(ModelRc::new(VecModel::from(items)));
        let details = selected_snapshot_summary(state)
            .map(|snapshot| snapshot_details(&snapshot))
            .unwrap_or_default();
        window.set_snapshot_details(detail_model(details));
    } else if selected {
        window.set_snapshot_banner("Loading snapshots…".into());
        window.set_snapshot_items(ModelRc::new(VecModel::from(Vec::<SnapshotItem>::new())));
        window.set_snapshot_details(ModelRc::new(VecModel::from(Vec::<DetailEntry>::new())));
    } else {
        window.set_snapshot_banner("".into());
        window.set_snapshot_items(ModelRc::new(VecModel::from(Vec::<SnapshotItem>::new())));
        window.set_snapshot_details(ModelRc::new(VecModel::from(Vec::<DetailEntry>::new())));
    }
}

fn request_snapshots(window: &AppWindow, state: Arc<Mutex<UiState>>) {
    let (id, runtime, uri) = {
        let mut ui = lock_state(&state);
        if ui.preview {
            return;
        }
        let Some(id) = ui.selected_id.clone() else {
            ui.snapshots = None;
            ui.selected_snapshot = -1;
            return;
        };
        if ui.snapshot_busy {
            return;
        }
        ui.snapshot_busy = true;
        ui.snapshot_error.clear();
        (id, Arc::clone(&ui.runtime), ui.connection.uri().to_string())
    };
    refresh_main(window, &lock_state(&state));
    let window_weak = window.as_weak();
    let state_for_ui = Arc::clone(&state);
    std::thread::spawn(move || {
        let result = runtime
            .connect_hypervisor(&uri)
            .map_err(|error| error_message(&error))
            .and_then(|_| {
                runtime
                    .list_snapshots(&VmId::new(id.clone()))
                    .map_err(|error| error_message(&error))
            });
        let _ = slint::invoke_from_event_loop(move || {
            {
                let mut ui = lock_state(&state_for_ui);
                ui.snapshot_busy = false;
                if ui.selected_id.as_deref() != Some(id.as_str()) {
                    drop(ui);
                    // This request kept the one for the new selection waiting.
                    if let Some(window) = window_weak.upgrade() {
                        request_snapshots(&window, Arc::clone(&state_for_ui));
                        refresh_main(&window, &lock_state(&state_for_ui));
                    }
                    return;
                }
                match result {
                    Ok(inventory) => {
                        if ui.selected_snapshot < 0 && !inventory.snapshots.is_empty() {
                            ui.selected_snapshot = inventory
                                .snapshots
                                .iter()
                                .position(|snapshot| snapshot.current)
                                .unwrap_or(0)
                                as i32;
                        } else if ui.selected_snapshot >= 0
                            && ui.selected_snapshot as usize >= inventory.snapshots.len()
                        {
                            ui.selected_snapshot = if inventory.snapshots.is_empty() {
                                -1
                            } else {
                                0
                            };
                        }
                        if let Some(snapshot) = selected_snapshot_summary(&ui) {
                            if ui.snapshot_rename.trim().is_empty() {
                                ui.snapshot_rename = snapshot.name;
                            }
                        }
                        if !inventory.capabilities.internal && inventory.capabilities.external {
                            ui.snapshot_kind_index = 1;
                        }
                        if !inventory.capabilities.memory {
                            ui.snapshot_include_memory = false;
                        }
                        ui.snapshots = Some(inventory);
                        ui.snapshot_error.clear();
                    }
                    Err(error) => {
                        ui.snapshot_error = error;
                    }
                }
            }
            if let Some(window) = window_weak.upgrade() {
                refresh_main(&window, &lock_state(&state_for_ui));
            }
        });
    });
}

fn request_create_snapshot(
    window_weak: &slint::Weak<AppWindow>,
    preferences_weak: &slint::Weak<PreferencesWindow>,
    state: Arc<Mutex<UiState>>,
) {
    let request = {
        let ui = lock_state(&state);
        let Some(id) = ui.selected_id.clone() else {
            return;
        };
        veyron_core::snapshot::CreateSnapshotRequest {
            vm_id: VmId::new(id),
            name: ui.snapshot_name.clone(),
            description: ui.snapshot_description.clone(),
            kind: snapshot_kind_from_index(ui.snapshot_kind_index),
            include_memory: ui.snapshot_include_memory,
        }
    };
    run_snapshot_mutation(
        window_weak,
        preferences_weak,
        state,
        "Creating snapshot…",
        move |runtime| {
            runtime
                .create_snapshot(request)
                .map(|inventory| {
                    (
                        inventory,
                        "Snapshot created. Disk contents were recorded without changing existing volumes."
                            .to_string(),
                    )
                })
                .map_err(|error| error_message(&error))
        },
        false,
    );
}

fn request_rename_snapshot(
    window_weak: &slint::Weak<AppWindow>,
    preferences_weak: &slint::Weak<PreferencesWindow>,
    state: Arc<Mutex<UiState>>,
) {
    let request = {
        let ui = lock_state(&state);
        let Some(id) = ui.selected_id.clone() else {
            return;
        };
        let Some(snapshot) = selected_snapshot_summary(&ui) else {
            return;
        };
        veyron_core::snapshot::RenameSnapshotRequest {
            vm_id: VmId::new(id),
            current_name: snapshot.name,
            new_name: ui.snapshot_rename.clone(),
        }
    };
    run_snapshot_mutation(
        window_weak,
        preferences_weak,
        state,
        "Renaming snapshot…",
        move |runtime| {
            runtime
                .rename_snapshot(request)
                .map(|inventory| (inventory, "Snapshot renamed.".to_string()))
                .map_err(|error| error_message(&error))
        },
        false,
    );
}

fn show_restore_confirmation(
    confirm_weak: &slint::Weak<ConfirmWindow>,
    state: Arc<Mutex<UiState>>,
) {
    let Some(confirm) = confirm_weak.upgrade() else {
        return;
    };
    let ui = lock_state(&state);
    if ui.preview || ui.snapshot_busy {
        return;
    }
    let Some(machine) = usize::try_from(ui.selected_index)
        .ok()
        .and_then(|index| ui.machines.get(index))
    else {
        return;
    };
    let Some(snapshot) = selected_snapshot_summary(&ui) else {
        return;
    };
    confirm.set_theme_index(ui.theme.index());
    confirm.invoke_apply_theme();
    confirm.set_vm_name(machine.name.as_str().into());
    confirm.set_heading(format!("Restore snapshot {}?", snapshot.name).into());
    confirm.set_body(restore_confirmation(machine.state, &snapshot).into());
    confirm.set_note(
        "Restoration changes virtual machine disk contents and may change power state. Confirm only if this is intended."
            .into(),
    );
    confirm.set_show_delete_storage(false);
    confirm.set_delete_storage(false);
    confirm.set_confirm_label("Restore Snapshot".into());
    drop(ui);
    lock_state(&state).ask_to_confirm(ConfirmKind::RestoreSnapshot);
    let _ = confirm.show();
}

fn show_delete_snapshot_confirmation(
    confirm_weak: &slint::Weak<ConfirmWindow>,
    state: Arc<Mutex<UiState>>,
) {
    let Some(confirm) = confirm_weak.upgrade() else {
        return;
    };
    let ui = lock_state(&state);
    if ui.preview || ui.snapshot_busy {
        return;
    }
    let Some(snapshot) = selected_snapshot_summary(&ui) else {
        return;
    };
    confirm.set_theme_index(ui.theme.index());
    confirm.invoke_apply_theme();
    confirm.set_heading(format!("Delete snapshot {}?", snapshot.name).into());
    confirm.set_body(if snapshot.child_count > 0 {
        format!(
            "This snapshot has {} child snapshot(s). Deleting it also removes those child snapshots and their stored disk or memory data.",
            snapshot.child_count
        )
        .into()
    } else {
        "Deleting a snapshot permanently removes its stored disk and memory data.".into()
    });
    confirm.set_note(
        "This does not delete the virtual machine or its current disks. Confirmation is required."
            .into(),
    );
    confirm.set_show_delete_storage(false);
    confirm.set_delete_storage(false);
    confirm.set_confirm_label("Delete Snapshot".into());
    drop(ui);
    lock_state(&state).ask_to_confirm(ConfirmKind::DeleteSnapshot);
    let _ = confirm.show();
}

fn request_restore_snapshot(
    window_weak: &slint::Weak<AppWindow>,
    preferences_weak: &slint::Weak<PreferencesWindow>,
    state: Arc<Mutex<UiState>>,
) {
    let request = {
        let ui = lock_state(&state);
        let Some(id) = ui.selected_id.clone() else {
            return;
        };
        let Some(snapshot) = selected_snapshot_summary(&ui) else {
            return;
        };
        veyron_core::snapshot::RestoreSnapshotRequest {
            vm_id: VmId::new(id),
            name: snapshot.name,
            confirmed: true,
        }
    };
    run_snapshot_mutation(
        window_weak,
        preferences_weak,
        state,
        "Restoring snapshot…",
        move |runtime| {
            runtime
                .restore_snapshot(request)
                .map(|inventory| {
                    (
                        inventory,
                        "Snapshot restored. Inventory and virtual machine details were refreshed."
                            .to_string(),
                    )
                })
                .map_err(|error| error_message(&error))
        },
        true,
    );
}

fn request_delete_snapshot(
    window_weak: &slint::Weak<AppWindow>,
    preferences_weak: &slint::Weak<PreferencesWindow>,
    state: Arc<Mutex<UiState>>,
) {
    let request = {
        let ui = lock_state(&state);
        let Some(id) = ui.selected_id.clone() else {
            return;
        };
        let Some(snapshot) = selected_snapshot_summary(&ui) else {
            return;
        };
        veyron_core::snapshot::DeleteSnapshotRequest {
            vm_id: VmId::new(id),
            name: snapshot.name,
            delete_children: snapshot.child_count > 0,
            confirmed: true,
        }
    };
    run_snapshot_mutation(
        window_weak,
        preferences_weak,
        state,
        "Deleting snapshot…",
        move |runtime| {
            runtime
                .delete_snapshot(request)
                .map(|inventory| (inventory, "Snapshot deleted.".to_string()))
                .map_err(|error| error_message(&error))
        },
        false,
    );
}

fn run_snapshot_mutation(
    window_weak: &slint::Weak<AppWindow>,
    preferences_weak: &slint::Weak<PreferencesWindow>,
    state: Arc<Mutex<UiState>>,
    status: &str,
    op: impl FnOnce(&AppRuntime) -> Result<(veyron_core::snapshot::SnapshotInventory, String), String>
        + Send
        + 'static,
    refresh_inventory: bool,
) {
    let (runtime, uri, operation) = {
        let mut ui = lock_state(&state);
        if ui.preview || ui.snapshot_busy || ui.clone_busy {
            return;
        }
        ui.snapshot_busy = true;
        ui.snapshot_error.clear();
        ui.snapshot_status = status.to_string();
        (
            Arc::clone(&ui.runtime),
            ui.connection.uri().to_string(),
            ui.activity.begin("Snapshot", status),
        )
    };
    if let Some(window) = window_weak.upgrade() {
        refresh_main(&window, &lock_state(&state));
    }
    let window_weak = window_weak.clone();
    let preferences_weak = preferences_weak.clone();
    let state_for_ui = Arc::clone(&state);
    std::thread::spawn(move || {
        let result = runtime
            .connect_hypervisor(&uri)
            .map_err(|error| error_message(&error))
            .and_then(|_| op(&runtime));
        match &result {
            Ok((_, message)) => operation.succeed(message),
            Err(message) => operation.fail(message),
        }
        let _ = slint::invoke_from_event_loop(move || {
            {
                let mut ui = lock_state(&state_for_ui);
                ui.snapshot_busy = false;
                match result {
                    Ok((inventory, message)) => {
                        // Another machine may have been selected in the meantime.
                        if ui.selected_id.as_deref() == Some(inventory.vm_id.as_str()) {
                            ui.snapshots = Some(inventory);
                        }
                        ui.snapshot_status = message.clone();
                        ui.snapshot_error.clear();
                        ui.operation_status = message.clone();
                        ui.inventory_message = message;
                        ui.snapshot_name.clear();
                        ui.snapshot_description.clear();
                    }
                    Err(error) => {
                        ui.snapshot_status.clear();
                        ui.snapshot_error = error;
                    }
                }
            }
            if let Some(window) = window_weak.upgrade() {
                refresh_main(&window, &lock_state(&state_for_ui));
                if refresh_inventory {
                    if let Some(preferences) = preferences_weak.upgrade() {
                        request_inventory(
                            &window,
                            &preferences,
                            slint::Weak::default(),
                            slint::Weak::default(),
                            Arc::clone(&state_for_ui),
                            uri.clone(),
                        );
                    }
                    request_details(&window, &preferences_weak, Arc::clone(&state_for_ui));
                }
                request_snapshots(&window, Arc::clone(&state_for_ui));
            }
        });
    });
}

fn refresh_clone(window: &CloneWindow, state: &UiState) {
    window.set_theme_index(state.theme.index());
    window.invoke_apply_theme();
    let source_name = state.clone_source.as_ref().map_or("", |(_, name)| name);
    window.set_source_name(source_name.into());
    window.set_connection_uri(state.connection.uri().into());
    window.set_clone_name(state.clone_name.as_str().into());
    window.set_kind_index(state.clone_kind_index);
    window.set_pool_index(state.clone_pool_index);
    window.set_pool_names(string_model(
        state
            .clone_pools
            .iter()
            .map(|pool| pool.name.clone())
            .collect(),
    ));
    let disks = state
        .clone_storage
        .as_ref()
        .map(|inventory| inventory.disks.as_slice())
        .unwrap_or(&[]);
    window.set_disk_entries(detail_model(clone_disk_entries(disks)));
    window.set_disk_names(state.clone_disk_names.as_str().into());
    window.set_confirmed(state.clone_confirmed);
    window.set_busy(state.clone_busy);
    window.set_cancellable(
        state
            .clone_cancel
            .as_ref()
            .is_some_and(|cancel| !cancel.load(Ordering::SeqCst)),
    );
    window.set_progress(state.clone_progress);
    window.set_status_text(state.clone_status.as_str().into());
    window.set_error_text(state.clone_error.as_str().into());
    window.set_linked_supported(linked_supported(disks));
}

fn sync_clone_from_window(window: &CloneWindow, state: &Arc<Mutex<UiState>>) {
    let mut ui = lock_state(state);
    ui.clone_name = window.get_clone_name().to_string();
    ui.clone_kind_index = window.get_kind_index();
    ui.clone_pool_index = window.get_pool_index();
    ui.clone_disk_names = window.get_disk_names().to_string();
    ui.clone_confirmed = window.get_confirmed();
}

fn open_clone_window(
    window_weak: &slint::Weak<AppWindow>,
    clone_weak: &slint::Weak<CloneWindow>,
    state: Arc<Mutex<UiState>>,
) {
    let (id, name, runtime, uri) = {
        let ui = lock_state(&state);
        if ui.clone_cancel.is_some() {
            // Back to the running clone and its Cancel button.
            if let Some(clone) = clone_weak.upgrade() {
                refresh_clone(&clone, &ui);
                let _ = clone.show();
            }
            return;
        }
        if ui.preview || ui.clone_busy {
            return;
        }
        let Some(machine) = usize::try_from(ui.selected_index)
            .ok()
            .and_then(|index| ui.machines.get(index))
        else {
            return;
        };
        if machine.state != VmPowerState::ShutOff {
            return;
        }
        (
            machine.id.clone(),
            machine.name.clone(),
            Arc::clone(&ui.runtime),
            ui.connection.uri().to_string(),
        )
    };
    {
        let mut ui = lock_state(&state);
        ui.clone_name = suggested_name(&name);
        ui.clone_source = Some((id.clone(), name));
        ui.clone_storage = None;
        ui.clone_kind_index = 0;
        ui.clone_confirmed = false;
        ui.clone_busy = true;
        ui.clone_progress = 0;
        ui.clone_error.clear();
        ui.clone_status = "Loading clone destinations…".into();
    }
    if let Some(clone) = clone_weak.upgrade() {
        refresh_clone(&clone, &lock_state(&state));
        let _ = clone.show();
    }
    if let Some(window) = window_weak.upgrade() {
        refresh_main(&window, &lock_state(&state));
    }
    let clone_weak = clone_weak.clone();
    let window_weak = window_weak.clone();
    let state_for_ui = Arc::clone(&state);
    std::thread::spawn(move || {
        let result = runtime
            .connect_hypervisor(&uri)
            .map_err(|error| error_message(&error))
            .and_then(|_| {
                let pools = runtime
                    .list_storage_pools()
                    .map_err(|error| error_message(&error))?;
                let storage = runtime
                    .vm_storage(&VmId::new(id))
                    .map_err(|error| error_message(&error))?;
                Ok((pools, storage))
            });
        let _ = slint::invoke_from_event_loop(move || {
            {
                let mut ui = lock_state(&state_for_ui);
                ui.clone_busy = false;
                match result {
                    Ok((pools, storage)) => {
                        ui.clone_pool_index = pools
                            .iter()
                            .position(|pool| pool.name == "veyron" || pool.name == "default")
                            .unwrap_or(0) as i32;
                        ui.clone_disk_names = disk_lines(&ui.clone_name, &storage.disks);
                        if !linked_supported(&storage.disks) {
                            ui.clone_kind_index = 0;
                        }
                        ui.clone_pools = pools;
                        ui.clone_storage = Some(storage);
                        ui.clone_status =
                            "Choose a name, disk names, and storage pool, then confirm.".into();
                        ui.clone_error.clear();
                    }
                    Err(error) => {
                        ui.clone_error = error;
                        ui.clone_status.clear();
                    }
                }
            }
            if let Some(clone) = clone_weak.upgrade() {
                refresh_clone(&clone, &lock_state(&state_for_ui));
            }
            if let Some(window) = window_weak.upgrade() {
                refresh_main(&window, &lock_state(&state_for_ui));
            }
        });
    });
}

fn bind_clone_window(
    window: &AppWindow,
    preferences: &PreferencesWindow,
    clone: &CloneWindow,
    state: Arc<Mutex<UiState>>,
) {
    let window_weak = window.as_weak();
    let preferences_weak = preferences.as_weak();
    let clone_weak = clone.as_weak();

    clone.on_close_requested({
        let clone_weak = clone_weak.clone();
        move || {
            if let Some(clone) = clone_weak.upgrade() {
                let _ = clone.hide();
            }
        }
    });
    clone.on_kind_changed({
        let state = Arc::clone(&state);
        let clone_weak = clone_weak.clone();
        move |index| {
            if let Some(clone) = clone_weak.upgrade() {
                sync_clone_from_window(&clone, &state);
            }
            lock_state(&state).clone_kind_index = index;
        }
    });
    clone.on_pool_changed({
        let state = Arc::clone(&state);
        let clone_weak = clone_weak.clone();
        move |index| {
            if let Some(clone) = clone_weak.upgrade() {
                sync_clone_from_window(&clone, &state);
            }
            lock_state(&state).clone_pool_index = index;
        }
    });
    clone.on_cancel_requested({
        let state = Arc::clone(&state);
        let clone_weak = clone_weak.clone();
        move || {
            let mut ui = lock_state(&state);
            let Some(cancel) = ui.clone_cancel.clone() else {
                return;
            };
            cancel.store(true, Ordering::SeqCst);
            ui.clone_status = "Cancelling and removing copied disks…".into();
            if let Some(clone) = clone_weak.upgrade() {
                refresh_clone(&clone, &ui);
            }
        }
    });
    clone.on_clone_requested({
        let state = Arc::clone(&state);
        let window_weak = window_weak.clone();
        let preferences_weak = preferences_weak.clone();
        let clone_weak = clone_weak.clone();
        move || {
            if let Some(clone) = clone_weak.upgrade() {
                sync_clone_from_window(&clone, &state);
            }
            request_clone_vm(
                &window_weak,
                &preferences_weak,
                &clone_weak,
                Arc::clone(&state),
            );
        }
    });
}

struct UiCloneControl {
    state: Arc<Mutex<UiState>>,
    clone_weak: slint::Weak<CloneWindow>,
    cancel: Arc<AtomicBool>,
}

impl veyron_core::clone::CloneControl for UiCloneControl {
    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
    }

    fn report(&self, progress: veyron_core::clone::CloneProgress) {
        if self.cancelled() {
            return;
        }
        let state = Arc::clone(&self.state);
        let clone_weak = self.clone_weak.clone();
        let _ = slint::invoke_from_event_loop(move || {
            {
                let mut ui = lock_state(&state);
                ui.clone_progress = i32::from(progress.percent);
                ui.clone_status = progress.message;
            }
            if let Some(clone) = clone_weak.upgrade() {
                refresh_clone(&clone, &lock_state(&state));
            }
        });
    }
}

fn request_clone_vm(
    window_weak: &slint::Weak<AppWindow>,
    preferences_weak: &slint::Weak<PreferencesWindow>,
    clone_weak: &slint::Weak<CloneWindow>,
    state: Arc<Mutex<UiState>>,
) {
    let (request, source_name) = {
        let ui = lock_state(&state);
        if ui.preview || ui.clone_busy {
            return;
        }
        let Some((id, source_name)) = ui.clone_source.clone() else {
            return;
        };
        let Some(storage) = ui.clone_storage.as_ref() else {
            return;
        };
        let disks = match disk_targets(&storage.disks, &ui.clone_disk_names) {
            Ok(disks) => disks,
            Err(error) => {
                drop(ui);
                lock_state(&state).clone_error = error;
                if let Some(clone) = clone_weak.upgrade() {
                    refresh_clone(&clone, &lock_state(&state));
                }
                return;
            }
        };
        let pool = ui
            .clone_pools
            .get(ui.clone_pool_index.max(0) as usize)
            .map(|pool| pool.name.clone())
            .unwrap_or_default();
        let request = veyron_core::clone::CloneVmRequest {
            source_id: VmId::new(id),
            name: ui.clone_name.clone(),
            kind: clone_kind_from_index(ui.clone_kind_index),
            pool,
            disks,
            confirmed: ui.clone_confirmed,
        };
        (request, source_name)
    };
    let cancel = Arc::new(AtomicBool::new(false));
    let operation = {
        let mut ui = lock_state(&state);
        ui.clone_cancel = Some(Arc::clone(&cancel));
        ui.clone_busy = true;
        ui.clone_progress = 0;
        ui.clone_error.clear();
        ui.clone_status = "Starting clone…".into();
        ui.activity
            .begin("Clone", &format!("{} to {}", source_name, request.name))
    };
    operation.cancel_with({
        let cancel = Arc::clone(&cancel);
        move || cancel.store(true, Ordering::SeqCst)
    });
    if let Some(clone) = clone_weak.upgrade() {
        refresh_clone(&clone, &lock_state(&state));
    }
    if let Some(window) = window_weak.upgrade() {
        refresh_main(&window, &lock_state(&state));
    }
    let (runtime, uri) = {
        let ui = lock_state(&state);
        (Arc::clone(&ui.runtime), ui.connection.uri().to_string())
    };
    let window_weak = window_weak.clone();
    let preferences_weak = preferences_weak.clone();
    let clone_weak = clone_weak.clone();
    let state_for_ui = Arc::clone(&state);
    let control = UiCloneControl {
        state: Arc::clone(&state),
        clone_weak: clone_weak.clone(),
        cancel,
    };
    std::thread::spawn(move || {
        let result = runtime
            .connect_hypervisor(&uri)
            .and_then(|_| runtime.clone_vm_with_control(request, &control));
        match &result {
            Ok(outcome) => operation.succeed(&format!("Created {}.", outcome.summary.name)),
            Err(error) => operation.record_error(error),
        }
        let _ = slint::invoke_from_event_loop(move || {
            {
                let mut ui = lock_state(&state_for_ui);
                ui.clone_busy = false;
                ui.clone_cancel = None;
                match result {
                    Ok(outcome) => {
                        ui.clone_progress = 100;
                        ui.clone_status = format!(
                            "Created {} ({} clone). Source disks were left unchanged.",
                            outcome.summary.name,
                            outcome.kind.label()
                        );
                        ui.clone_error.clear();
                        ui.clone_confirmed = false;
                        ui.operation_status = ui.clone_status.clone();
                        ui.inventory_message = ui.clone_status.clone();
                        ui.select_id(outcome.summary.id.as_str().to_string());
                    }
                    Err(error) => {
                        ui.clone_progress = 0;
                        (ui.clone_status, ui.clone_error) =
                            failure_texts(&error, "The clone was not created.");
                    }
                }
            }
            if let Some(clone) = clone_weak.upgrade() {
                refresh_clone(&clone, &lock_state(&state_for_ui));
            }
            if let (Some(window), Some(preferences)) =
                (window_weak.upgrade(), preferences_weak.upgrade())
            {
                refresh_main(&window, &lock_state(&state_for_ui));
                request_inventory(
                    &window,
                    &preferences,
                    slint::Weak::default(),
                    slint::Weak::default(),
                    Arc::clone(&state_for_ui),
                    uri,
                );
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use super::moved_selection;

    #[test]
    fn arrow_keys_stay_inside_the_list() {
        assert_eq!(moved_selection(-1, 1, 0), None);
        assert_eq!(moved_selection(-1, 1, 3), Some(0));
        assert_eq!(moved_selection(-1, -1, 3), Some(2));
        assert_eq!(moved_selection(0, 1, 3), Some(1));
        assert_eq!(moved_selection(0, -1, 3), None);
        assert_eq!(moved_selection(2, 1, 3), None);
    }
}
