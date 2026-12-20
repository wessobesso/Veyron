//! The GPU window: inventory, compatibility, and permanent assignment.

use std::sync::{Arc, Mutex};

use slint::{ComponentHandle, ModelRc, SharedString, VecModel, Weak};
use veyron_core::gpu::device::{FunctionKind, GpuDevice, GpuInventory, GpuRole, IommuState};
use veyron_core::gpu::passthrough::{
    check_gpu, overall, Check, GpuReview, PciAssignments, Support, VmPciAssignment,
};
use veyron_core::vm::{VmPowerState, VmSummary};
use veyron_core::{AppRuntime, BackendReadiness};

use crate::activity::Activity;
use crate::session::error_message;
use crate::{AppWindow, CheckItem, DetailEntry, GpuItem, GpuReviewWindow, GpuWindow};

/// What the main window currently shows.
pub struct Context {
    pub uri: String,
    pub theme: i32,
    pub selected_machine: Option<String>,
    pub preview: bool,
}

struct Loaded {
    uri: String,
    inventory: GpuInventory,
    assignments: PciAssignments,
    machines: Vec<VmSummary>,
}

#[derive(Default)]
struct GpuState {
    loaded: Option<Loaded>,
    /// Selected GPU and machine by identity, so a refresh keeps them.
    gpu: Option<veyron_core::ids::PciAddress>,
    machine: Option<String>,
    busy: bool,
    status: String,
    error: String,
    /// The change that the review dialog shows. Only this one can be saved.
    review: Option<GpuReview>,
}

/// Opens and updates the GPU window. Cheap to clone; UI thread only.
#[derive(Clone)]
pub struct GpuManagerWindow {
    window: Weak<GpuWindow>,
    dialog: Weak<GpuReviewWindow>,
    runtime: Arc<AppRuntime>,
    state: Arc<Mutex<GpuState>>,
    activity: Activity,
    context: Arc<dyn Fn() -> Context + Send + Sync>,
    refresh_inventory: Arc<dyn Fn() + Send + Sync>,
}

pub fn bind(
    main: &AppWindow,
    window: &GpuWindow,
    dialog: &GpuReviewWindow,
    runtime: Arc<AppRuntime>,
    activity: Activity,
    context: Arc<dyn Fn() -> Context + Send + Sync>,
    refresh_inventory: Arc<dyn Fn() + Send + Sync>,
) -> GpuManagerWindow {
    let manager = GpuManagerWindow {
        window: window.as_weak(),
        dialog: dialog.as_weak(),
        runtime,
        state: Arc::default(),
        activity,
        context,
        refresh_inventory,
    };
    let on = |action: fn(&GpuManagerWindow)| {
        let manager = manager.clone();
        move || action(&manager)
    };
    main.on_open_gpus(on(|manager| manager.open(None)));
    window.on_refresh_requested(on(|manager| manager.load("")));
    window.on_assign_requested(on(GpuManagerWindow::review_assignment));
    window.on_remove_requested(on(GpuManagerWindow::review_removal));
    window.on_close_requested(on(GpuManagerWindow::close));
    window.on_gpu_selected({
        let manager = manager.clone();
        move |index| {
            {
                let mut state = manager.state();
                state.gpu = state.loaded.as_ref().and_then(|loaded| {
                    let gpu = loaded.inventory.gpus.get(usize::try_from(index).ok()?)?;
                    Some(gpu.pci_address.clone())
                });
            }
            manager.refresh();
        }
    });
    window.on_machine_selected({
        let manager = manager.clone();
        move |index| {
            {
                let mut state = manager.state();
                state.machine = state.loaded.as_ref().and_then(|loaded| {
                    let machine = loaded.machines.get(usize::try_from(index).ok()?)?;
                    Some(machine.id.as_str().to_string())
                });
            }
            manager.refresh();
        }
    });
    dialog.on_cancelled(on(GpuManagerWindow::dismiss_review));
    dialog.on_confirmed(on(GpuManagerWindow::save));
    dialog.window().on_close_requested({
        let manager = manager.clone();
        move || {
            manager.state().review = None;
            slint::CloseRequestResponse::HideWindow
        }
    });
    manager
}

impl GpuManagerWindow {
    #[track_caller]
    fn state(&self) -> crate::state_lock::StateGuard<'_, GpuState> {
        crate::state_lock::lock(&self.state)
    }

    /// Show the window, with `machine` or the machine of the main window.
    pub fn open(&self, machine: Option<String>) {
        let context = (self.context)();
        if context.preview {
            return;
        }
        if let Some(machine) = machine.or(context.selected_machine) {
            self.state().machine = Some(machine);
        }
        self.set_theme(context.theme);
        if let Some(window) = self.window.upgrade() {
            let _ = window.show();
        }
        self.load("");
    }

    pub fn set_theme(&self, theme: i32) {
        if let Some(window) = self.window.upgrade() {
            window.set_theme_index(theme);
        }
        if let Some(dialog) = self.dialog.upgrade() {
            dialog.set_theme_index(theme);
        }
    }

    /// The main window now uses another connection.
    pub fn connection_changed(&self) {
        self.dismiss_review();
        if self
            .window
            .upgrade()
            .is_some_and(|window| window.window().is_visible())
        {
            self.load("");
        }
    }

    fn close(&self) {
        self.dismiss_review();
        if let Some(window) = self.window.upgrade() {
            let _ = window.hide();
        }
    }

    fn dismiss_review(&self) {
        self.state().review = None;
        if let Some(dialog) = self.dialog.upgrade() {
            let _ = dialog.hide();
        }
    }

    /// Read everything again. `message` stays visible as the last result.
    fn load(&self, message: &str) {
        let message = message.to_string();
        let runtime = Arc::clone(&self.runtime);
        let uri = (self.context)().uri;
        self.run(
            "Reading GPUs and virtual machines…",
            move || {
                // Without libvirt the inventory is still worth showing.
                let machines = runtime
                    .connect_hypervisor(&uri)
                    .and_then(|()| runtime.refresh_inventory());
                let (inventory, mut assignments) = runtime
                    .gpu_overview()
                    .map_err(|error| error_message(&error))?;
                let machines = machines.unwrap_or_else(|error| {
                    let reason = format!("{uri}: {error}");
                    if !assignments.unchecked.contains(&reason) {
                        assignments.unchecked.push(reason);
                    }
                    Vec::new()
                });
                Ok(Loaded {
                    uri,
                    inventory,
                    assignments,
                    machines,
                })
            },
            move |manager, result| {
                let mut state = manager.state();
                match result {
                    Ok(loaded) => {
                        state.error.clear();
                        state.status = message;
                        if !loaded
                            .inventory
                            .gpus
                            .iter()
                            .any(|gpu| Some(&gpu.pci_address) == state.gpu.as_ref())
                        {
                            state.gpu = preferred_gpu(&loaded.inventory);
                        }
                        if !loaded
                            .machines
                            .iter()
                            .any(|machine| Some(machine.id.as_str()) == state.machine.as_deref())
                        {
                            state.machine = None;
                        }
                        state.loaded = Some(loaded);
                    }
                    Err(error) => {
                        state.status = "The GPUs could not be read.".into();
                        state.error = error;
                        state.loaded = None;
                    }
                }
            },
        );
    }

    fn review_assignment(&self) {
        let (gpu, machine) = {
            let state = self.state();
            (state.gpu.clone(), state.machine.clone())
        };
        let (Some(gpu), Some(machine)) = (gpu, machine) else {
            return;
        };
        self.review("Checking the assignment…", move |runtime| {
            runtime.review_gpu_assignment(&veyron_core::ids::VmId::new(machine), &gpu)
        });
    }

    fn review_removal(&self) {
        let Some(machine) = self.state().machine.clone() else {
            return;
        };
        self.review("Preparing the removal…", move |runtime| {
            runtime.review_gpu_removal(&veyron_core::ids::VmId::new(machine))
        });
    }

    fn review(
        &self,
        status: &str,
        read: impl FnOnce(&AppRuntime) -> veyron_core::error::Result<GpuReview> + Send + 'static,
    ) {
        let shown = self.state().loaded.as_ref().map(|load| load.uri.clone());
        let uri = (self.context)().uri;
        if shown.as_deref() != Some(uri.as_str()) {
            self.load("The connection changed. Select the machine again.");
            return;
        }
        let runtime = Arc::clone(&self.runtime);
        self.run(
            status,
            move || {
                runtime
                    .connect_hypervisor(&uri)
                    .and_then(|()| read(&runtime))
                    .map_err(|error| error_message(&error))
            },
            |manager, result| match result {
                Ok(review) => {
                    manager.show_review(&review);
                    let mut state = manager.state();
                    state.status = if review.preview.is_some() {
                        "Review the change. Nothing has been saved yet.".into()
                    } else {
                        "This assignment is not possible. Nothing was changed.".into()
                    };
                    state.error.clear();
                    state.review = Some(review);
                }
                Err(error) => {
                    let mut state = manager.state();
                    state.status = "Nothing was changed.".into();
                    state.error = error;
                }
            },
        );
    }

    fn show_review(&self, review: &GpuReview) {
        let Some(dialog) = self.dialog.upgrade() else {
            return;
        };
        let texts = review_texts(review);
        dialog.set_heading(texts.heading.into());
        dialog.set_summary(texts.summary.into());
        dialog.set_acknowledgement(texts.acknowledgement.into());
        dialog.set_confirm_label(texts.confirm.into());
        dialog.set_acknowledged(false);
        dialog.set_allowed(review.preview.is_some());
        let (added, removed) = review
            .preview
            .as_ref()
            .map(|preview| (tidy(&preview.added), tidy(&preview.removed)))
            .unwrap_or_default();
        dialog.set_added_lines(added.lines().count() as i32);
        dialog.set_removed_lines(removed.lines().count() as i32);
        dialog.set_added(added.into());
        dialog.set_removed(removed.into());
        dialog.set_checks(checks_model(&review.checks));
        // Preparing the host does not help an assignment that is refused.
        let steps = match review.preview {
            Some(_) => review.host_steps.clone(),
            None => Vec::new(),
        };
        dialog.set_host_steps(strings(steps));
        dialog.set_theme_index((self.context)().theme);
        let _ = dialog.show();
    }

    fn save(&self) {
        let acknowledged = self
            .dialog
            .upgrade()
            .is_some_and(|dialog| dialog.get_acknowledged());
        let review = self.state().review.take();
        self.dismiss_review();
        let Some(review) = review.filter(|review| acknowledged && review.preview.is_some()) else {
            return;
        };
        let uri = (self.context)().uri;
        let operation = self.activity.begin(
            "GPU",
            &format!("Changing the definition of {}", review.vm_name),
        );
        let runtime = Arc::clone(&self.runtime);
        self.run(
            "Saving and reading back the definition…",
            move || {
                if review.connection != uri {
                    let message = "The connection changed since the review. Nothing was saved.";
                    operation.fail(message);
                    return Err(message.to_string());
                }
                match runtime
                    .connect_hypervisor(&uri)
                    .and_then(|()| runtime.apply_gpu_review(&review))
                {
                    Ok(()) => {
                        let message = saved_message(&review);
                        operation.succeed(&message);
                        Ok(message)
                    }
                    Err(error) => {
                        operation.record_error(&error);
                        Err(error_message(&error))
                    }
                }
            },
            |manager, result| match result {
                Ok(message) => {
                    manager.load(&message);
                    (manager.refresh_inventory)();
                }
                Err(error) => {
                    let mut state = manager.state();
                    state.status = "The GPU change was not saved.".into();
                    state.error = error;
                }
            },
        );
    }

    /// Run `work` on a thread and `done` with its result on the UI thread.
    fn run<T: Send + 'static>(
        &self,
        status: &str,
        work: impl FnOnce() -> Result<T, String> + Send + 'static,
        done: impl FnOnce(&Self, Result<T, String>) + Send + 'static,
    ) {
        {
            let mut state = self.state();
            if state.busy {
                return;
            }
            state.busy = true;
            state.error.clear();
            state.status = status.to_string();
        }
        self.refresh();
        let manager = self.clone();
        std::thread::spawn(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(work))
                .unwrap_or_else(|_| Err("The operation stopped unexpectedly.".into()));
            let _ = slint::invoke_from_event_loop(move || {
                manager.state().busy = false;
                done(&manager, result);
                manager.refresh();
            });
        });
    }

    fn refresh(&self) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        let state = self.state();
        window.set_busy(state.busy);
        window.set_status_text(state.status.as_str().into());
        window.set_error_text(state.error.as_str().into());
        let Some(loaded) = &state.loaded else {
            window.set_gpus(ModelRc::default());
            window.set_host_summary("".into());
            return;
        };
        let gpus = &loaded.inventory.gpus;
        let selected = gpus
            .iter()
            .position(|gpu| Some(&gpu.pci_address) == state.gpu.as_ref());
        window.set_connection_uri(loaded.uri.as_str().into());
        window.set_host_summary(host_summary(&loaded.inventory).into());
        window.set_gpus(ModelRc::new(VecModel::from_iter(gpus.iter().map(|gpu| {
            let row = gpu_row(&loaded.inventory, gpu, &loaded.assignments);
            GpuItem {
                title: row.title.into(),
                address: gpu.pci_address.to_string().into(),
                summary: row.summary.into(),
                display: row.display.into(),
                assignment: row.assignment.into(),
                status: row.status.into(),
            }
        }))));
        window.set_selected_gpu(index(selected));
        if let Some(gpu) = selected.map(|index| &gpus[index]) {
            let checks = check_gpu(&loaded.inventory, gpu, &loaded.assignments);
            window.set_gpu_checks(checks_model(&checks));
            window.set_gpu_machines(entries(machine_entries(gpu, &loaded.assignments)));
            window.set_gpu_functions(entries(function_entries(gpu)));
            window.set_gpu_details(entries(detail_entries(gpu)));
        }

        let machine = loaded
            .machines
            .iter()
            .position(|machine| Some(machine.id.as_str()) == state.machine.as_deref());
        window.set_machine_names(strings(
            loaded
                .machines
                .iter()
                .map(|machine| {
                    format!(
                        "{} ({})",
                        machine.name,
                        crate::session::power_state_label(machine.state)
                    )
                })
                .collect(),
        ));
        window.set_selected_machine(index(machine));
        let machine = machine.map(|index| &loaded.machines[index]);
        let assignment = machine.and_then(|machine| {
            loaded
                .assignments
                .machines
                .iter()
                .find(|item| item.vm_id == machine.id && item.connection == loaded.uri)
        });
        let offline = machine.is_some_and(|machine| machine.state == VmPowerState::ShutOff);
        let removable = assignment.is_some_and(|item| item.saved_by_veyron);
        window.set_assign_enabled(machine.is_some() && selected.is_some());
        window.set_remove_enabled(offline && removable);
        window.set_machine_hint(
            machine_hint(machine, assignment, &loaded.uri, loaded.machines.len()).into(),
        );
    }
}

struct ReviewTexts {
    heading: String,
    summary: String,
    acknowledgement: String,
    confirm: String,
}

fn review_texts(review: &GpuReview) -> ReviewTexts {
    let name = &review.vm_name;
    match (&review.gpu, &review.preview) {
        (Some(gpu), Some(_)) => ReviewTexts {
            heading: format!("Assign GPU {gpu} to {name}?"),
            summary: format!(
                "This saves the GPU in the definition of {name} on {}. It does not change the host and does not prove that the GPU works in a guest.",
                review.connection
            ),
            acknowledgement: if review.host_steps.is_empty() {
                format!("{name} may use this GPU whenever it runs")
            } else {
                format!("I understand that {name} cannot start until the host is prepared")
            },
            confirm: "Save Assignment".into(),
        },
        (Some(gpu), None) => ReviewTexts {
            heading: format!("GPU {gpu} cannot be assigned to {name}"),
            summary: "The checks marked \"Prevents assignment\" explain why. Nothing was changed."
                .into(),
            acknowledgement: String::new(),
            confirm: String::new(),
        },
        (None, _) => ReviewTexts {
            heading: format!("Remove the GPU from {name}?"),
            summary: format!(
                "This removes the GPU from the definition of {name} on {}. The host and its drivers stay as they are.",
                review.connection
            ),
            acknowledgement: format!("Remove the GPU from {name}"),
            confirm: "Remove GPU".into(),
        },
    }
}

fn saved_message(review: &GpuReview) -> String {
    let name = &review.vm_name;
    match &review.gpu {
        Some(gpu) if review.host_steps.is_empty() => format!(
            "GPU {gpu} is saved in the definition of {name} and was read back correctly. Passthrough itself has not been tested."
        ),
        Some(gpu) => format!(
            "GPU {gpu} is saved in the definition of {name} and was read back correctly. {name} cannot start until the host is prepared, and passthrough has not been tested."
        ),
        None => format!("The GPU was removed from the definition of {name}. The host was not changed."),
    }
}

struct GpuRowText {
    title: String,
    summary: String,
    display: String,
    assignment: String,
    status: String,
}

fn gpu_row(inventory: &GpuInventory, gpu: &GpuDevice, assignments: &PciAssignments) -> GpuRowText {
    let users: Vec<&str> = assignments
        .machines
        .iter()
        .filter(|machine| machine.uses(gpu))
        .map(|machine| machine.vm_name.as_str())
        .collect();
    let active: Vec<&str> = gpu
        .outputs
        .iter()
        .filter(|output| output.enabled)
        .map(|output| output.name.as_str())
        .collect();
    GpuRowText {
        title: gpu.title(),
        summary: format!(
            "{} · {} · {}",
            gpu.pci_address,
            gpu.current_driver.as_deref().unwrap_or("no driver"),
            gpu.iommu_group.map_or_else(
                || "no IOMMU group".into(),
                |group| format!("IOMMU group {group}")
            )
        ),
        display: if active.is_empty() {
            "Shows no host display".into()
        } else {
            format!("Shows the host display ({})", active.join(", "))
        },
        assignment: if users.is_empty() {
            "Not assigned".into()
        } else {
            format!("Assigned to {}", users.join(", "))
        },
        status: overall(&check_gpu(inventory, gpu, assignments))
            .label()
            .into(),
    }
}

/// The GPU to show first: one that does not run the host's display.
fn preferred_gpu(inventory: &GpuInventory) -> Option<veyron_core::ids::PciAddress> {
    inventory
        .gpus
        .iter()
        .find(|gpu| !gpu.outputs.iter().any(|output| output.enabled))
        .or(inventory.gpus.first())
        .map(|gpu| gpu.pci_address.clone())
}

fn host_summary(inventory: &GpuInventory) -> String {
    let mut text = match inventory.iommu {
        IommuState::Active => format!(
            "{} GPU(s) found. The IOMMU is active with {} groups.",
            inventory.gpus.len(),
            inventory.iommu_groups
        ),
        IommuState::Inactive => format!(
            "{} GPU(s) found. The IOMMU is not active, so no GPU can be assigned.",
            inventory.gpus.len()
        ),
    };
    if inventory.simulated {
        text.insert_str(0, "SIMULATED HARDWARE from a test folder. ");
    }
    text
}

fn machine_entries(gpu: &GpuDevice, assignments: &PciAssignments) -> Vec<(String, String)> {
    let mut entries: Vec<(String, String)> = assignments
        .machines
        .iter()
        .filter(|machine| machine.uses(gpu))
        .map(|machine| {
            (
                machine.vm_name.clone(),
                format!("{}: {}", machine.connection, assignment_state(gpu, machine)),
            )
        })
        .collect();
    if entries.is_empty() {
        entries.push((
            "Assigned to".into(),
            "No virtual machine that Veyron can see".into(),
        ));
    }
    entries
}

/// Say what is known. Veyron never sees whether the guest can use the GPU.
fn assignment_state(gpu: &GpuDevice, machine: &VmPciAssignment) -> &'static str {
    let running = matches!(machine.state, VmPowerState::Running | VmPowerState::Paused);
    if machine.role == GpuRole::DynamicHandoff {
        "Marked for dynamic handoff. Veyron cannot start it."
    } else if !machine.devices.iter().all(|device| device.in_definition) {
        "Requested, but missing from the definition."
    } else if running {
        "In the definition of this running machine. Veyron does not know whether the guest can use it."
    } else if machine.devices.iter().any(|device| device.managed) {
        "Set up outside Veyron. libvirt would take the GPU from the host at start, so Veyron does not start this machine."
    } else if gpu.is_ready_for_passthrough() {
        "Saved. vfio-pci has the GPU, but passthrough is not tested."
    } else {
        "Saved. The host still owns the GPU, so the machine cannot start."
    }
}

fn function_entries(gpu: &GpuDevice) -> Vec<(String, String)> {
    let together = gpu.passthrough_addresses();
    let describe = |function: &veyron_core::gpu::device::PciFunction, note: &str| {
        let mut parts = vec![
            format!("{} ({})", function.name, function.kind.label()),
            format!("IDs {}", function.ids()),
            function
                .iommu_group
                .map_or_else(|| "no IOMMU group".into(), |group| format!("group {group}")),
            format!("driver {}", function.driver.as_deref().unwrap_or("none")),
        ];
        if !function.available_drivers.is_empty() {
            parts.push(format!(
                "installed drivers: {}",
                function.available_drivers.join(", ")
            ));
        }
        if let Some(pinned) = &function.driver_override {
            parts.push(format!("pinned to {pinned}"));
        }
        parts.push(note.into());
        (function.address.to_string(), parts.join(" · "))
    };
    gpu.functions
        .iter()
        .map(|function| {
            describe(
                function,
                if together.contains(&function.address) {
                    "assigned with the GPU"
                } else {
                    "stays with the host"
                },
            )
        })
        .chain(gpu.group_neighbours.iter().map(|function| {
            describe(
                function,
                if function.kind == FunctionKind::Bridge {
                    "same IOMMU group, stays with the host"
                } else {
                    "same IOMMU group, not part of the GPU"
                },
            )
        }))
        .collect()
}

fn detail_entries(gpu: &GpuDevice) -> Vec<(String, String)> {
    let outputs = gpu
        .outputs
        .iter()
        .map(|output| {
            let state = match (output.enabled, output.connected) {
                (true, _) => "in use by the host",
                (false, true) => "monitor connected, not in use",
                (false, false) => "not connected",
            };
            format!("{}: {state}", output.name)
        })
        .collect::<Vec<_>>()
        .join(", ");
    let mut entries = vec![
        ("Vendor".to_string(), gpu.vendor.clone()),
        ("Model".into(), gpu.product.clone()),
        (
            "Vendor and device ID".into(),
            format!("{:04x}:{:04x}", gpu.vendor_id, gpu.device_id),
        ),
        (
            "Type".into(),
            if gpu.integrated {
                "Integrated in the processor".into()
            } else {
                "Separate GPU".into()
            },
        ),
        (
            "Started the computer".into(),
            if gpu.boot_display { "Yes" } else { "No" }.into(),
        ),
        (
            "Display outputs".into(),
            if outputs.is_empty() {
                "None reported".into()
            } else {
                outputs
            },
        ),
    ];
    entries.extend(gpu.capabilities.iter().cloned());
    entries
}

fn machine_hint(
    machine: Option<&VmSummary>,
    assignment: Option<&VmPciAssignment>,
    uri: &str,
    count: usize,
) -> String {
    let Some(machine) = machine else {
        return if count == 0 {
            format!("There are no virtual machines on {uri}.")
        } else {
            format!("Select one of the {count} virtual machines on {uri}.")
        };
    };
    let name = &machine.name;
    match assignment {
        Some(item) if item.saved_by_veyron && machine.state != VmPowerState::ShutOff => {
            format!("Power off {name} to remove its GPU.")
        }
        Some(item) if item.saved_by_veyron => {
            format!("{name} already has a GPU assignment, which can be removed.")
        }
        Some(_) => format!(
            "{name} has host devices that were not assigned by Veyron. Veyron does not change them."
        ),
        None => {
            format!("The review shows every check and the exact change before {name} is changed.")
        }
    }
}

/// The inventory works. This says nothing about a particular GPU.
pub fn inventory_status(readiness: &BackendReadiness) -> &'static str {
    match readiness {
        BackendReadiness::Ready => "available",
        _ => "not available",
    }
}

/// Indent by nesting. The parts come from different depths of the definition.
fn tidy(xml: &str) -> String {
    let mut depth = 0_usize;
    let mut lines = Vec::new();
    for line in xml.lines().map(str::trim).filter(|line| !line.is_empty()) {
        if line.starts_with("</") {
            depth = depth.saturating_sub(1);
        }
        lines.push(format!("{}{line}", "  ".repeat(depth)));
        if line.starts_with('<') && !line.ends_with("/>") && !line.contains("</") {
            depth += 1;
        }
    }
    lines.join("\n")
}

fn kind(support: Support) -> &'static str {
    match support {
        Support::Supported => "supported",
        Support::Unverified => "unverified",
        Support::NeedsConfiguration => "configuration",
        Support::Unsupported => "unsupported",
    }
}

/// Reasons against an assignment come first.
fn checks_model(checks: &[Check]) -> ModelRc<CheckItem> {
    let mut sorted: Vec<&Check> = checks.iter().collect();
    sorted.sort_by_key(|check| std::cmp::Reverse((check.blocks, check.support)));
    ModelRc::new(VecModel::from_iter(sorted.into_iter().map(|check| {
        CheckItem {
            title: check.title.as_str().into(),
            status: check.support.label().into(),
            kind: kind(check.support).into(),
            detail: check.detail.as_str().into(),
            blocks: check.blocks,
        }
    })))
}

fn entries(items: Vec<(String, String)>) -> ModelRc<DetailEntry> {
    ModelRc::new(VecModel::from_iter(items.into_iter().map(
        |(label, value)| DetailEntry {
            label: label.into(),
            value: value.into(),
        },
    )))
}

fn strings(items: Vec<String>) -> ModelRc<SharedString> {
    ModelRc::new(VecModel::from_iter(
        items.into_iter().map(SharedString::from),
    ))
}

fn index(position: Option<usize>) -> i32 {
    position.map_or(-1, |position| position as i32)
}

#[cfg(test)]
mod tests {
    use super::*;
    use veyron_core::gpu::passthrough::{GpuChange, GpuChangePreview};
    use veyron_core::ids::{PciAddress, VmId};

    fn review(steps: &[&str]) -> GpuReview {
        GpuReview {
            change: GpuChange::Remove {
                vm_id: VmId::new("a"),
            },
            vm_name: "guest".into(),
            connection: "qemu:///system".into(),
            gpu: Some(PciAddress::new(0, 2, 0, 0)),
            checks: Vec::new(),
            preview: Some(GpuChangePreview {
                added: String::new(),
                removed: String::new(),
                fingerprint: 0,
            }),
            host_steps: steps.iter().map(ToString::to_string).collect(),
        }
    }

    #[test]
    fn a_saved_assignment_is_never_called_working() {
        for steps in [&[][..], &["bind it"][..]] {
            let message = saved_message(&review(steps));
            assert!(message.contains("saved in the definition"));
            assert!(message.contains("not been tested"));
        }
        assert!(saved_message(&review(&["bind it"])).contains("cannot start"));
    }

    #[test]
    fn a_refused_review_offers_nothing_to_confirm() {
        let mut refused = review(&[]);
        refused.preview = None;
        let texts = review_texts(&refused);
        assert!(texts.heading.contains("cannot be assigned"));
        assert!(texts.confirm.is_empty());
    }

    #[test]
    fn proposed_xml_is_indented_by_nesting() {
        assert_eq!(
            tidy("<gpu>\n      <device>a</device>\n  </gpu>\n    <hostdev>\n      <source/>\n    </hostdev>\n"),
            "<gpu>\n  <device>a</device>\n</gpu>\n<hostdev>\n  <source/>\n</hostdev>"
        );
    }
}
