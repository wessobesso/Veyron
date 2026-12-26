//! The GPU window: inventory, compatibility, assignment, runtime switching, and
//! programs started on DynamicGPU's primary GPU.

use std::sync::{Arc, Mutex};

use std::time::Duration;

use slint::{ComponentHandle, ModelRc, SharedString, VecModel, Weak};
use veyron_core::gpu::device::{FunctionKind, GpuDevice, GpuInventory, GpuRole, IommuState};
use veyron_core::gpu::handoff::{HandoffReview, OpenTransfer};
use veyron_core::gpu::offload::{self, OffloadSituation};
use veyron_core::gpu::passthrough::{
    can_be_switched, check_gpu, first_blocker, overall, starts_with_transfer, AssignmentMode,
    Check, Departure, GpuChange, GpuReview, PciAssignments, Support, VmPciAssignment,
};
use veyron_core::integration::{
    DynamicGpuAvailability, DynamicGpuSelection, ObservedGpuOwner, OffloadAvailability, OffloadEnd,
    OffloadStarted, OwnershipReport, RoleGpu, TransferDirection,
};
use veyron_core::vm::{VmPowerState, VmSummary};
use veyron_core::{AppRuntime, BackendReadiness};

use crate::activity::Activity;
use crate::console_ui::{Consoles, Machine};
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
    dynamicgpu: DynamicGpuAvailability,
    /// What DynamicGPU detected and selected on this computer.
    selection: Option<DynamicGpuSelection>,
    /// What DynamicGPU says about each GPU, in the order of the inventory.
    owners: Vec<Option<OwnershipReport>>,
    /// The processes that DynamicGPU makes let go of each GPU, in the same
    /// order. `None` for a GPU that it cannot move.
    releases: Vec<Option<Vec<u32>>>,
    open: OpenTransfer,
    /// Whether DynamicGPU can start programs on its primary GPU.
    offload: OffloadAvailability,
}

impl Loaded {
    /// How this GPU, by its place in the inventory, leaves the host.
    fn departure(&self, index: usize) -> Departure<'_> {
        match self.releases.get(index) {
            Some(Some(releases)) => Departure::Switched { releases },
            _ => Departure::AtBoot,
        }
    }
}

/// What the review dialog shows. Only this can be confirmed.
enum Pending {
    Definition(GpuReview),
    Transfer(HandoffReview),
}

/// A machine that has the GPU now. The GPU returns when it stops.
#[derive(Clone, PartialEq)]
struct Watched {
    machine: veyron_core::ids::VmId,
    name: String,
    connection: String,
    /// This Veyron saw it running, so its end is really a stop.
    seen_running: bool,
}

/// The GPU came back without Veyron, for example with `dynamicgpu`.
const RETURNED: &str = "Linux already has the GPU, and no transfer is open. Nothing was moved.";
const WATCH_INTERVAL: Duration = Duration::from_secs(5);

#[derive(Default)]
struct GpuState {
    loaded: Option<Loaded>,
    /// Selected GPU and machine by identity, so a refresh keeps them.
    gpu: Option<veyron_core::ids::PciAddress>,
    machine: Option<String>,
    busy: bool,
    status: String,
    error: String,
    /// Stays visible while the window reads the new situation.
    last_failure: Option<String>,
    review: Option<Pending>,
    watched: Option<Watched>,
    watch_busy: bool,
    /// Review the start as soon as the window has read everything.
    start_when_loaded: bool,
}

/// Opens and updates the GPU window. Cheap to clone; UI thread only.
#[derive(Clone)]
pub struct GpuManagerWindow {
    main: slint::Weak<AppWindow>,
    window: Weak<GpuWindow>,
    dialog: Weak<GpuReviewWindow>,
    runtime: Arc<AppRuntime>,
    state: Arc<Mutex<GpuState>>,
    activity: Activity,
    context: Arc<dyn Fn() -> Context + Send + Sync>,
    refresh_inventory: Arc<dyn Fn() + Send + Sync>,
    consoles: Consoles,
}

/// Keeps the watch on stopped machines alive.
pub type Watch = slint::Timer;

pub fn bind(
    main: &AppWindow,
    window: &GpuWindow,
    dialog: &GpuReviewWindow,
    runtime: Arc<AppRuntime>,
    activity: Activity,
    context: Arc<dyn Fn() -> Context + Send + Sync>,
    refresh_inventory: Arc<dyn Fn() + Send + Sync>,
    consoles: Consoles,
) -> (GpuManagerWindow, Watch) {
    let manager = GpuManagerWindow {
        main: main.as_weak(),
        window: window.as_weak(),
        dialog: dialog.as_weak(),
        runtime,
        state: Arc::default(),
        activity,
        context,
        refresh_inventory,
        consoles,
    };
    let on = |action: fn(&GpuManagerWindow)| {
        let manager = manager.clone();
        move || action(&manager)
    };
    main.on_open_gpus(on(|manager| manager.open(None)));
    window.on_refresh_requested(on(|manager| manager.load("")));
    window.on_assign_requested(on(GpuManagerWindow::review_assignment));
    window.on_remove_requested(on(GpuManagerWindow::review_removal));
    window.on_runtime_assign_requested(on(GpuManagerWindow::review_runtime_assignment));
    window.on_runtime_start_requested(on(GpuManagerWindow::review_start));
    window.on_runtime_return_requested(on(GpuManagerWindow::review_return));
    window.on_offload_requested({
        let manager = manager.clone();
        move |command| manager.start_offload(command.to_string())
    });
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
                    let machine = loaded.machines.get(usize::try_from(index - 1).ok()?)?;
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
    manager.find_open_transfer();
    let watch = slint::Timer::default();
    watch.start(slint::TimerMode::Repeated, WATCH_INTERVAL, {
        let manager = manager.clone();
        move || manager.watch()
    });
    (manager, watch)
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

    /// Review the start of a machine that needs a transferred GPU first.
    pub fn start(&self, machine: String) {
        {
            let mut state = self.state();
            if !state.busy {
                state.start_when_loaded = true;
            }
        }
        self.open(Some(machine));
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
                let dynamicgpu = runtime.dynamic_gpu().probe();
                let selection = runtime.dynamic_gpu().selection();
                let offload = runtime.dynamic_gpu().offload();
                let owners = inventory
                    .gpus
                    .iter()
                    .map(|gpu| {
                        runtime
                            .dynamic_gpu()
                            .ownership(&gpu.passthrough_addresses())
                            .ok()
                    })
                    .collect();
                let releases = inventory
                    .gpus
                    .iter()
                    .map(|gpu| {
                        can_be_switched(&inventory, gpu, &dynamicgpu, selection.as_ref())
                            .then(|| runtime.dynamic_gpu().releases(&gpu.passthrough_addresses()))
                    })
                    .collect();
                Ok(Loaded {
                    uri,
                    inventory,
                    assignments,
                    machines,
                    dynamicgpu,
                    selection,
                    owners,
                    releases,
                    open: runtime.open_transfer(),
                    offload,
                })
            },
            move |manager, result| {
                let mut state = manager.state();
                let start = std::mem::take(&mut state.start_when_loaded) && result.is_ok();
                match result {
                    Ok(loaded) => {
                        state.error = state.last_failure.take().unwrap_or_default();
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
                drop(state);
                if start {
                    manager.review_start();
                }
            },
        );
    }

    fn review_assignment(&self) {
        self.review_assignment_as(AssignmentMode::Permanent);
    }

    fn review_runtime_assignment(&self) {
        self.review_assignment_as(AssignmentMode::Runtime);
    }

    fn review_assignment_as(&self, mode: AssignmentMode) {
        let (gpu, machine) = {
            let state = self.state();
            (state.gpu.clone(), state.machine.clone())
        };
        let (Some(gpu), Some(machine)) = (gpu, machine) else {
            return;
        };
        self.review("Checking the assignment…", move |runtime| {
            runtime
                .review_gpu_assignment(&veyron_core::ids::VmId::new(machine), &gpu, mode)
                .map(|review| Some(Pending::Definition(review)))
        });
    }

    fn review_removal(&self) {
        let Some(machine) = self.state().machine.clone() else {
            return;
        };
        self.review("Preparing the removal…", move |runtime| {
            runtime
                .review_gpu_removal(&veyron_core::ids::VmId::new(machine))
                .map(|review| Some(Pending::Definition(review)))
        });
    }

    fn review_start(&self) {
        let Some(machine) = self.state().machine.clone() else {
            return;
        };
        self.review("Checking the transfer…", move |runtime| {
            runtime.dynamic_gpu().probe();
            runtime
                .review_gpu_start(&veyron_core::ids::VmId::new(machine))
                .map(|review| Some(Pending::Transfer(review)))
        });
    }

    fn review_return(&self) {
        self.review("Checking the return…", |runtime| {
            runtime.dynamic_gpu().probe();
            // Reading the record also notices a return without Veyron.
            if runtime.open_transfer() == OpenTransfer::None {
                return Ok(None);
            }
            runtime
                .review_gpu_return()
                .map(|review| Some(Pending::Transfer(review)))
        });
    }

    /// Start one program on the selected GPU with `dynamicgpu run`.
    fn start_offload(&self, text: String) {
        let Some(gpu) = self.state().gpu.clone() else {
            return;
        };
        let home = std::env::var("HOME").ok();
        let command = match split_command(&text, home.as_deref()) {
            Ok(command) => command,
            Err(reason) => {
                {
                    let mut state = self.state();
                    state.status = "Nothing was started.".into();
                    state.error = reason;
                }
                self.refresh();
                return;
            }
        };
        let name = program_name(&command[0]);
        let operation = self
            .activity
            .begin("GPU", &format!("Starting {name} on GPU {gpu}"));
        let runtime = Arc::clone(&self.runtime);
        let ended = self.program_ended(name.clone());
        self.run(
            &format!("Starting {name} on GPU {gpu}…"),
            move || match runtime.start_offloaded(&gpu, command, ended) {
                Ok(started) => {
                    let message = started_message(&started, &gpu);
                    operation.succeed(&message);
                    Ok(message)
                }
                Err(error) => {
                    operation.record_error(&error);
                    Err(error_message(&error))
                }
            },
            |manager, result| match result {
                Ok(message) => manager.load(&message),
                Err(error) => {
                    manager.state().last_failure = Some(error);
                    manager.load("");
                }
            },
        );
    }

    /// Tell the window when a started program ends, so that the list of
    /// programs on the GPU, and what they block, is read again.
    fn program_ended(&self, name: String) -> Box<dyn FnOnce(OffloadEnd) + Send> {
        let manager = self.clone();
        Box::new(move |end| {
            let _ = slint::invoke_from_event_loop(move || {
                let message = ended_message(&name, &end);
                let visible = manager
                    .window
                    .upgrade()
                    .is_some_and(|window| window.window().is_visible());
                if visible && !manager.state().busy {
                    manager.load(&message);
                } else if visible {
                    manager.state().status = message;
                    manager.refresh();
                }
            });
        })
    }

    fn review(
        &self,
        status: &str,
        read: impl FnOnce(&AppRuntime) -> veyron_core::error::Result<Option<Pending>> + Send + 'static,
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
                Ok(None) => manager.load(RETURNED),
                Ok(Some(review)) => {
                    manager.show_review(&review);
                    let mut state = manager.state();
                    state.status = if review.allowed() {
                        "Review the change. Nothing has been changed yet.".into()
                    } else {
                        "This is not possible. Nothing was changed.".into()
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

    fn show_review(&self, pending: &Pending) {
        let Some(dialog) = self.dialog.upgrade() else {
            return;
        };
        let texts = match pending {
            Pending::Definition(review) => review_texts(review),
            Pending::Transfer(review) => transfer_texts(review),
        };
        dialog.set_heading(texts.heading.into());
        dialog.set_summary(texts.summary.into());
        dialog.set_acknowledgement(texts.acknowledgement.into());
        dialog.set_confirm_label(texts.confirm.into());
        dialog.set_acknowledged(false);
        dialog.set_allowed(pending.allowed());
        let definition = match pending {
            Pending::Definition(review) => Some(review),
            Pending::Transfer(_) => None,
        };
        let (added, removed) = definition
            .and_then(|review| review.preview.as_ref())
            .map(|preview| (tidy(&preview.added), tidy(&preview.removed)))
            .unwrap_or_default();
        dialog.set_added_lines(added.lines().count() as i32);
        dialog.set_removed_lines(removed.lines().count() as i32);
        dialog.set_added(added.into());
        dialog.set_removed(removed.into());
        dialog.set_checks(checks_model(match pending {
            Pending::Definition(review) => &review.checks,
            Pending::Transfer(review) => &review.checks,
        }));
        // Preparing the host does not help an assignment that is refused.
        let steps = definition
            .filter(|review| review.preview.is_some())
            .map(|review| review.host_steps.clone())
            .unwrap_or_default();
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
        match review.filter(|review| acknowledged && review.allowed()) {
            Some(Pending::Definition(review)) => self.save_definition(review),
            Some(Pending::Transfer(review)) => self.transfer(review),
            None => {}
        }
    }

    fn save_definition(&self, review: GpuReview) {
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

    /// Show the steps of a transfer while it runs.
    fn progress(&self) -> impl FnMut(String) + Send + 'static {
        let manager = self.clone();
        move |step| {
            let manager = manager.clone();
            let _ = slint::invoke_from_event_loop(move || {
                manager.state().status = format!("{step}…");
                manager.refresh();
            });
        }
    }

    fn transfer(&self, review: HandoffReview) {
        let to_guest = review.direction == TransferDirection::ToGuest;
        let detail = if to_guest {
            format!(
                "Transferring {} and starting {}",
                review.gpu, review.vm_name
            )
        } else {
            format!("Returning {} to the host", review.gpu)
        };
        let uri = review.connection.clone();
        let started = to_guest.then(|| Machine {
            uri: uri.clone(),
            id: review.vm_id.as_str().to_string(),
            name: review.vm_name.clone(),
        });
        self.run_transfer(&detail, uri, started, move |runtime, progress| {
            if to_guest {
                let message = runtime.start_with_gpu(&review, progress)?;
                Ok(match runtime.guest_network_warning(&review.vm_id) {
                    Some(warning) => format!("{message} {warning}"),
                    None => message,
                })
            } else {
                runtime.return_gpu(progress)
            }
        });
    }

    fn run_transfer(
        &self,
        detail: &str,
        uri: String,
        started: Option<Machine>,
        work: impl FnOnce(&AppRuntime, &mut dyn FnMut(String)) -> veyron_core::error::Result<String>
            + Send
            + 'static,
    ) {
        if self.state().busy {
            return;
        }
        let operation = self.activity.begin("GPU transfer", detail);
        let runtime = Arc::clone(&self.runtime);
        let mut progress = self.progress();
        self.run(
            &format!("{detail}…"),
            move || {
                let result = runtime
                    .connect_hypervisor(&uri)
                    .and_then(|()| work(&runtime, &mut progress));
                match &result {
                    Ok(message) => operation.succeed(message),
                    Err(error) => operation.record_error(error),
                }
                result.map_err(|error| error_message(&error))
            },
            move |manager, result| {
                manager.find_open_transfer();
                let error = match result {
                    Ok(message) => {
                        if let Some(machine) = started {
                            manager.consoles.after_start(machine);
                        }
                        manager.load(&message);
                        None
                    }
                    Err(error) => {
                        manager.load("");
                        Some(error)
                    }
                };
                manager.state().last_failure = error;
                (manager.refresh_inventory)();
            },
        );
    }

    /// Continue to watch a machine that has the GPU, also after Veyron was
    /// closed in between.
    fn find_open_transfer(&self) {
        let manager = self.clone();
        std::thread::spawn(move || {
            let open = manager.runtime.open_transfer();
            let _ = slint::invoke_from_event_loop(move || manager.follow(open));
        });
    }

    fn follow(&self, open: OpenTransfer) {
        let record = match open {
            OpenTransfer::WithGuest(record) => Some(record),
            _ => None,
        };
        let mut state = self.state();
        let known = state
            .watched
            .take()
            .filter(|watched| watched.seen_running)
            .map(|watched| watched.machine);
        state.watched = record.map(|record| {
            let machine = veyron_core::ids::VmId::new(record.vm_id);
            Watched {
                seen_running: known.as_ref() == Some(&machine),
                machine,
                name: record.vm_name,
                connection: record.connection,
            }
        });
    }

    /// Nothing is left to return for this machine.
    fn returned_elsewhere(&self, machine: &veyron_core::ids::VmId) {
        let busy = {
            let mut state = self.state();
            state.watch_busy = false;
            if state
                .watched
                .as_ref()
                .is_some_and(|watched| watched.machine == *machine)
            {
                state.watched = None;
            }
            state.busy
        };
        let visible = self
            .window
            .upgrade()
            .is_some_and(|window| window.window().is_visible());
        if visible && !busy {
            self.load(RETURNED);
        }
    }

    /// Return the GPU once after the machine stopped.
    fn watch(&self) {
        let watched = {
            let mut state = self.state();
            if state.busy || state.watch_busy {
                return;
            }
            let Some(watched) = state.watched.clone() else {
                return;
            };
            state.watch_busy = true;
            watched
        };
        let manager = self.clone();
        std::thread::spawn(move || {
            let runtime = &manager.runtime;
            // Another connection cannot answer for this machine.
            let power = (runtime.hypervisor_uri().as_ref() == Some(&watched.connection))
                .then(|| runtime.power_state(&watched.machine).ok())
                .flatten();
            // The user may have returned it in a terminal.
            let returned = power == Some(VmPowerState::ShutOff)
                && runtime.open_transfer() == OpenTransfer::None;
            let _ = slint::invoke_from_event_loop(move || {
                if returned {
                    manager.returned_elsewhere(&watched.machine);
                    return;
                }
                let stopped = {
                    let mut state = manager.state();
                    state.watch_busy = false;
                    let busy = state.busy;
                    match (&mut state.watched, power) {
                        (Some(current), Some(power)) if current.machine == watched.machine => {
                            if power != VmPowerState::ShutOff {
                                current.seen_running = true;
                                false
                            } else {
                                current.seen_running && !busy
                            }
                        }
                        _ => false,
                    }
                };
                if stopped {
                    // Only one automatic attempt. The user decides after that.
                    manager.state().watched = None;
                    manager.dismiss_review();
                    manager.run_transfer(
                        &format!("{} stopped. Returning its GPU to the host", watched.name),
                        watched.connection.clone(),
                        None,
                        |runtime, progress| {
                            runtime.dynamic_gpu().probe();
                            runtime.return_gpu(progress)
                        },
                    );
                }
            });
        });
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
        if let Some(main) = self.main.upgrade() {
            let found = self.runtime.dynamic_gpu().availability();
            main.set_dynamicgpu_status(found.label().into());
        }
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
        window.set_gpus(ModelRc::new(VecModel::from_iter(
            gpus.iter().enumerate().map(|(index, gpu)| {
                let row = gpu_row(
                    &loaded.inventory,
                    gpu,
                    &loaded.assignments,
                    loaded.departure(index),
                );
                let display = match role_line(loaded.selection.as_ref(), &gpu.pci_address) {
                    Some(role) => format!("{role} · {}", row.display),
                    None => row.display,
                };
                GpuItem {
                    title: row.title.into(),
                    address: gpu.pci_address.to_string().into(),
                    summary: row.summary.into(),
                    display: display.into(),
                    assignment: row.assignment.into(),
                    status: row.status.into(),
                }
            }),
        )));
        window.set_selected_gpu(index(selected));
        if let Some((position, gpu)) = selected.map(|index| (index, &gpus[index])) {
            let departure = loaded.departure(position);
            let checks = check_gpu(&loaded.inventory, gpu, &loaded.assignments, departure);
            window.set_gpu_checks(checks_model(&checks));
            window.set_gpu_machines(entries(machine_entries(
                gpu,
                &loaded.assignments,
                departure,
            )));
            window.set_gpu_functions(entries(function_entries(gpu)));
            window.set_gpu_details(entries(detail_entries(gpu)));
            window.set_runtime_details(entries(runtime_entries(
                &loaded.dynamicgpu,
                loaded.selection.as_ref(),
                gpu,
                selected.and_then(|index| loaded.owners[index].as_ref()),
                &loaded.open,
            )));
            let view = offload_view(
                loaded,
                gpu,
                selected.and_then(|index| loaded.owners[index].as_ref()),
            );
            window.set_offload_visible(view.visible);
            window.set_offload_enabled(view.enabled);
            window.set_offload_checks(checks_model(&view.checks));
            window.set_offload_details(entries(view.details));
            window.set_offload_hint(view.hint.into());
        } else {
            window.set_offload_visible(false);
            window.set_offload_enabled(false);
        }

        let machine = loaded
            .machines
            .iter()
            .position(|machine| Some(machine.id.as_str()) == state.machine.as_deref());
        window.set_machine_names(strings(
            // A list box cannot show that nothing is selected.
            std::iter::once("Select a virtual machine".to_string())
                .chain(loaded.machines.iter().map(|machine| {
                    format!(
                        "{} ({})",
                        machine.name,
                        crate::session::power_state_label(machine.state)
                    )
                }))
                .collect(),
        ));
        window.set_selected_machine(index(machine) + 1);
        let machine = machine.map(|index| &loaded.machines[index]);
        let assignment = machine.and_then(|machine| {
            loaded
                .assignments
                .machines
                .iter()
                .find(|item| item.vm_id == machine.id && item.connection == loaded.uri)
        });
        let offline = machine.is_some_and(|machine| machine.state == VmPowerState::ShutOff);
        let actions = runtime_actions(
            loaded,
            selected.map(|index| &gpus[index]),
            machine,
            assignment,
        );
        let removable = assignment.is_some_and(|item| item.saved_by_veyron);
        window.set_assign_enabled(machine.is_some() && selected.is_some());
        window.set_remove_enabled(offline && removable);
        window.set_runtime_visible(actions.visible);
        window.set_runtime_assign_enabled(actions.assign);
        window.set_runtime_start_enabled(actions.start);
        window.set_runtime_return_enabled(actions.give_back);
        window.set_machine_hint(
            machine_hint(
                machine,
                assignment,
                &loaded.uri,
                loaded.machines.len(),
                &loaded.dynamicgpu,
                actions,
            )
            .into(),
        );
    }
}

impl Pending {
    fn allowed(&self) -> bool {
        match self {
            Self::Definition(review) => review.preview.is_some(),
            Self::Transfer(review) => review.allowed(),
        }
    }
}

/// The parts of runtime switching that are possible now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RuntimeActions {
    visible: bool,
    assign: bool,
    start: bool,
    give_back: bool,
}

fn runtime_actions(
    loaded: &Loaded,
    gpu: Option<&GpuDevice>,
    machine: Option<&VmSummary>,
    assignment: Option<&VmPciAssignment>,
) -> RuntimeActions {
    let usable = loaded.dynamicgpu.is_usable();
    let offline = machine.is_some_and(|machine| machine.state == VmPowerState::ShutOff);
    let switching = assignment.is_some_and(|assignment| {
        starts_with_transfer(
            &loaded.inventory,
            assignment,
            &loaded.dynamicgpu,
            loaded.selection.as_ref(),
        )
    });
    let away = matches!(
        loaded.open,
        OpenTransfer::WithGuest(_) | OpenTransfer::Attention(_)
    );
    // A machine that has exactly this GPU can be adopted without a new device.
    let assignable = gpu.is_some_and(|gpu| {
        assignment.is_none_or(|assignment| {
            assignment.role != GpuRole::DynamicHandoff
                && assignment.is_exactly(gpu)
                && !assignment.devices.iter().any(|device| device.managed)
        })
    });
    RuntimeActions {
        visible: usable || switching || away,
        assign: usable && offline && assignable && !away,
        start: usable && offline && switching && !away,
        give_back: away,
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
    let runtime = is_runtime(review);
    match (&review.gpu, &review.preview) {
        (Some(gpu), Some(_)) if review.adopts() => ReviewTexts {
            heading: format!("Use GPU {gpu} of {name} for runtime switching?"),
            summary: format!(
                "{name} already has this GPU. This only changes Veyron's note in the definition of {name} on {}, not the devices. Afterwards {name} always starts with Start with GPU.",
                review.connection
            ),
            acknowledgement: format!("{name} may receive this GPU through DynamicGPU"),
            confirm: "Save Assignment".into(),
        },
        (Some(gpu), Some(_)) if runtime => ReviewTexts {
            heading: format!("Assign GPU {gpu} to {name} for runtime switching?"),
            summary: format!(
                "This saves the GPU in the definition of {name} on {}. The host keeps the GPU until you choose Start with GPU. Nothing is transferred now.",
                review.connection
            ),
            acknowledgement: format!("{name} may receive this GPU through DynamicGPU"),
            confirm: "Save Assignment".into(),
        },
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
        (Some(gpu), None) if review.is_pointless() => ReviewTexts {
            heading: format!("{name} already has GPU {gpu}"),
            summary: "There is nothing to assign. Nothing was changed.".into(),
            acknowledgement: String::new(),
            confirm: String::new(),
        },
        (Some(gpu), None) => ReviewTexts {
            heading: format!("GPU {gpu} cannot be assigned to {name}"),
            summary: "The checks marked \"Prevents this\" explain why. Nothing was changed."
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

fn is_runtime(review: &GpuReview) -> bool {
    matches!(
        review.change,
        GpuChange::Assign {
            mode: AssignmentMode::Runtime,
            ..
        }
    )
}

fn transfer_texts(review: &HandoffReview) -> ReviewTexts {
    let (gpu, name) = (&review.gpu, &review.vm_name);
    let to_guest = review.direction == TransferDirection::ToGuest;
    if !review.allowed() {
        return ReviewTexts {
            heading: if to_guest {
                format!("{name} cannot start with GPU {gpu}")
            } else {
                format!("GPU {gpu} cannot be returned now")
            },
            summary: "The checks that prevent it explain why. Nothing was changed.".into(),
            acknowledgement: String::new(),
            confirm: String::new(),
        };
    }
    if to_guest {
        ReviewTexts {
            heading: format!("Transfer GPU {gpu} and start {name}?"),
            summary: format!(
                "DynamicGPU takes the GPU from the host as root, after you authorize it. Veyron checks the result before it starts {name}. When {name} stops while Veyron is open, the GPU returns to the host, which needs your authorization again. Save your work first: a driver problem during the transfer can require a restart of the computer."
            ),
            acknowledgement: "The host may lose this GPU until it is returned".into(),
            confirm: "Transfer and Start".into(),
        }
    } else {
        ReviewTexts {
            heading: format!("Return GPU {gpu} to the host?"),
            summary:
                "DynamicGPU gives the GPU back to its host drivers as root, after you authorize it. Veyron checks the result."
                    .into(),
            acknowledgement: format!("{name} does not need this GPU any more"),
            confirm: "Return GPU".into(),
        }
    }
}

/// What is known about runtime switching, and from whom.
fn runtime_entries(
    dynamicgpu: &DynamicGpuAvailability,
    selection: Option<&DynamicGpuSelection>,
    gpu: &GpuDevice,
    owner: Option<&OwnershipReport>,
    open: &OpenTransfer,
) -> Vec<(String, String)> {
    let mut entries = vec![(
        "Available".into(),
        if dynamicgpu.is_usable() { "Yes" } else { "No" }.into(),
    )];
    entries.push(("DynamicGPU".into(), dynamicgpu.describe()));
    if let Some(selection) = selection {
        entries.extend(selection_entries(selection, gpu));
    }
    if let Some(owner) = owner {
        entries.push((
            "Owner it reports".into(),
            format!("{} ({})", owner.owner.label(), owner.detail),
        ));
    }
    entries.push((
        "Programs started on it".into(),
        if gpu.started.is_empty() {
            "None running".into()
        } else {
            format!(
                "{}. The GPU cannot move to a virtual machine until they exit.",
                offload::list(&gpu.started)
            )
        },
    ));
    entries.push((
        "Open transfer".into(),
        match open {
            // Moved in a terminal, for example.
            OpenTransfer::None
                if owner.is_some_and(|owner| owner.owner == ObservedGpuOwner::Guest) =>
            {
                "None by Veyron, which did not move this GPU. Return it with dynamicgpu switch-to-host.".into()
            }
            OpenTransfer::None => "None".into(),
            OpenTransfer::Running => "A transfer is running".into(),
            OpenTransfer::WithGuest(record) => {
                format!("GPU {} was given to {}", record.gpu, record.vm_name)
            }
            OpenTransfer::Attention(record) => format!(
                "The state of GPU {} is not verified: {}",
                record.gpu,
                if record.detail.is_empty() {
                    "the last transfer was interrupted"
                } else {
                    &record.detail
                }
            ),
            OpenTransfer::Unreadable(reason) => reason.clone(),
        },
    ));
    entries
}

/// What DynamicGPU detected, chose, and found in the way: its own words, shown
/// in Veyron's window. Its terminal interface is never used.
fn selection_entries(selection: &DynamicGpuSelection, gpu: &GpuDevice) -> Vec<(String, String)> {
    let role = |found: Option<&RoleGpu>| {
        found.map_or_else(
            || "undecided".to_string(),
            |found| {
                format!(
                    "{} at {} ({})",
                    found.name,
                    found.address,
                    found.vendor.label()
                )
            },
        )
    };
    let this = match (&selection.host, &selection.primary) {
        (_, Some(primary)) if primary.address == gpu.pci_address => "Moves to the virtual machine",
        (Some(host), _) if host.address == gpu.pci_address => "Keeps the Linux desktop",
        _ => "Not used by DynamicGPU",
    };
    let mut entries = vec![
        ("This GPU".into(), this.into()),
        ("Processor".into(), selection.cpu.label().into()),
        ("Host GPU".into(), role(selection.host.as_ref())),
        ("Primary GPU".into(), role(selection.primary.as_ref())),
        (
            "GPU roles".into(),
            if selection.roles_confirmed {
                "Confirmed".into()
            } else {
                format!("Not confirmed. {}", veyron_core::integration::ROLE_SETUP)
            },
        ),
    ];
    entries.extend(selection.implementations.iter().map(|item| {
        (
            format!("{} implementation", item.part.label()),
            item.describe(),
        )
    }));
    entries.push(("DynamicGPU status".into(), selection.status.label().into()));
    entries.extend(
        selection
            .reasons
            .iter()
            .map(|reason| ("Reason".to_string(), reason.clone())),
    );
    entries.extend(
        selection
            .changes
            .iter()
            .map(|change| ("Changed since verification".to_string(), change.clone())),
    );
    entries
}

/// What the window shows about programs on one GPU.
struct OffloadView {
    visible: bool,
    enabled: bool,
    checks: Vec<Check>,
    details: Vec<(String, String)>,
    hint: String,
}

fn offload_view(loaded: &Loaded, gpu: &GpuDevice, owner: Option<&OwnershipReport>) -> OffloadView {
    let selection = loaded.selection.as_ref();
    let is = |role: Option<&RoleGpu>| role.is_some_and(|role| role.address == gpu.pci_address);
    let host = selection.is_some_and(|selection| is(selection.host.as_ref()));
    let primary = selection.is_some_and(|selection| is(selection.primary.as_ref()));
    let shows_desktop = gpu.outputs.iter().any(|output| output.enabled);
    // The desktop's own GPU needs no help, so the section is left out there.
    let visible =
        !host && (primary || !gpu.started.is_empty() || (!gpu.integrated && !shows_desktop));
    let checks = offload::checks(&OffloadSituation {
        inventory: &loaded.inventory,
        gpu,
        available: &loaded.offload,
        selection,
        owner,
        open: &loaded.open,
    });
    let blocker = first_blocker(&checks)
        .map(|check| format!("{}: {}", check.title, check.detail.trim_end_matches('.')));
    let mut details = vec![(
        "Running here".to_string(),
        if gpu.started.is_empty() {
            "No program started on this GPU is running.".to_string()
        } else {
            format!(
                "{}. While they or anything they started run, the GPU cannot move to a virtual machine.",
                offload::list(&gpu.started)
            )
        },
    )];
    if loaded.inventory.hidden_processes > 0 {
        details.push((
            "Not visible".into(),
            format!(
                "{} processes of other users could not be read. Before a switch, DynamicGPU checks them as root.",
                loaded.inventory.hidden_processes
            ),
        ));
    }
    details.push(("Started with".into(), loaded.offload.describe()));
    let hint = match &blocker {
        None => "Starts the program as you, with dynamicgpu run. A name without a path is looked up in PATH. No shell is involved: quotes work, but variables, pipes, and redirections do not; use sh -c '…' for those.".into(),
        Some(reason) => format!("Programs cannot start on this GPU now. {reason}."),
    };
    OffloadView {
        visible,
        enabled: blocker.is_none(),
        checks,
        details,
        hint,
    }
}

/// "vkcube" for "/usr/bin/vkcube".
fn program_name(program: &str) -> String {
    program
        .rsplit('/')
        .find(|part| !part.is_empty())
        .unwrap_or(program)
        .to_string()
}

fn started_message(started: &OffloadStarted, gpu: &veyron_core::ids::PciAddress) -> String {
    let output = started
        .output
        .as_ref()
        .map(|path| format!(" Its output goes to {}.", path.display()))
        .unwrap_or_default();
    let name = &started.name;
    let pid = started.pid;
    match started.ended_early {
        Some(code) if code >= 0 => format!(
            "{name} was started on GPU {gpu} and ended right away with exit code {code}.{output}"
        ),
        Some(_) => format!(
            "{name} was started on GPU {gpu} and was ended right away by a signal.{output}"
        ),
        None if started.confirmed => format!(
            "{name} runs on GPU {gpu} (PID {pid}), started by DynamicGPU. The desktop stays on the host GPU. Until {name} and everything it started have exited, the GPU cannot move to a virtual machine.{output}"
        ),
        None => format!(
            "{name} was started with dynamicgpu run (PID {pid}), but Veyron did not see it reach GPU {gpu} yet. It keeps running; the GPUs window lists it once it does.{output}"
        ),
    }
}

fn ended_message(name: &str, end: &OffloadEnd) -> String {
    let how = match end {
        OffloadEnd::Exited(0) => format!("{name} has ended."),
        OffloadEnd::Exited(code) => format!("{name} has ended with exit code {code}."),
        OffloadEnd::Signalled(signal) => format!("{name} was ended by signal {signal}."),
        OffloadEnd::Unknown(reason) => format!("Veyron lost track of {name}: {reason}."),
    };
    format!("{how} The GPU can move again once nothing else started on it runs.")
}

/// Split a command line into the program and its arguments, as a shell
/// would for plain words and quotes, without running a shell. Variables,
/// pipes, and redirections are refused rather than passed on literally.
fn split_command(text: &str, home: Option<&str>) -> Result<Vec<String>, String> {
    const SHELL: &str = "Variables, pipes, redirections, and command lists need a shell. Start one on the GPU instead: sh -c '…'.";
    let mut words = Vec::new();
    let mut word = String::new();
    let mut in_word = false;
    let mut letters = text.chars();
    while let Some(letter) = letters.next() {
        match letter {
            ' ' | '\t' | '\n' => {
                if in_word {
                    words.push(std::mem::take(&mut word));
                    in_word = false;
                }
            }
            '\'' => {
                in_word = true;
                loop {
                    match letters.next() {
                        Some('\'') => break,
                        Some(letter) => word.push(letter),
                        None => return Err("A single quote (') is not closed.".into()),
                    }
                }
            }
            '"' => {
                in_word = true;
                loop {
                    match letters.next() {
                        Some('"') => break,
                        Some('\\') => match letters.next() {
                            Some(letter @ ('"' | '\\' | '$' | '`')) => word.push(letter),
                            Some(letter) => {
                                word.push('\\');
                                word.push(letter);
                            }
                            None => return Err("A double quote (\") is not closed.".into()),
                        },
                        Some('$' | '`') => return Err(SHELL.into()),
                        Some(letter) => word.push(letter),
                        None => return Err("A double quote (\") is not closed.".into()),
                    }
                }
            }
            '\\' => {
                in_word = true;
                match letters.next() {
                    Some(letter) => word.push(letter),
                    None => return Err("The command ends with a backslash.".into()),
                }
            }
            '|' | '&' | ';' | '<' | '>' | '$' | '`' | '(' | ')' => return Err(SHELL.into()),
            letter => {
                in_word = true;
                word.push(letter);
            }
        }
    }
    if in_word {
        words.push(word);
    }
    if words.is_empty() {
        return Err("Type the program to run, and its arguments.".into());
    }
    for word in &mut words {
        if word == "~" || word.starts_with("~/") {
            let home = home.ok_or("The home folder is not known, so ~ cannot be used.")?;
            word.replace_range(..1, home);
        }
    }
    Ok(words)
}

fn saved_message(review: &GpuReview) -> String {
    let name = &review.vm_name;
    match &review.gpu {
        Some(gpu) if review.adopts() => format!(
            "{name} is set up for runtime switching with GPU {gpu}. Its devices were not changed. The host still has the GPU, and no transfer has been tested."
        ),
        Some(gpu) if is_runtime(review) => format!(
            "GPU {gpu} is saved in the definition of {name} for runtime switching and was read back correctly. The host still has the GPU, and no transfer has been tested."
        ),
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

fn gpu_row(
    inventory: &GpuInventory,
    gpu: &GpuDevice,
    assignments: &PciAssignments,
    departure: Departure,
) -> GpuRowText {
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
        status: overall(&check_gpu(inventory, gpu, assignments, departure))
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

/// DynamicGPU's role for this GPU, in the words of the list. DynamicGPU
/// decides the roles; Veyron only shows them.
fn role_line(
    selection: Option<&DynamicGpuSelection>,
    gpu: &veyron_core::ids::PciAddress,
) -> Option<&'static str> {
    let selection = selection?;
    let is = |role: Option<&RoleGpu>| role.is_some_and(|role| role.address == *gpu);
    match (is(selection.host.as_ref()), is(selection.primary.as_ref())) {
        (true, _) if selection.roles_confirmed => Some("Stays with Linux"),
        (_, true) if selection.roles_confirmed => Some("Can move to a virtual machine"),
        (true, _) | (_, true) => Some("Role not confirmed in DynamicGPU"),
        _ => None,
    }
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

fn machine_entries(
    gpu: &GpuDevice,
    assignments: &PciAssignments,
    departure: Departure,
) -> Vec<(String, String)> {
    let mut entries: Vec<(String, String)> = assignments
        .machines
        .iter()
        .filter(|machine| machine.uses(gpu))
        .map(|machine| {
            (
                machine.vm_name.clone(),
                format!(
                    "{}: {}",
                    machine.connection,
                    assignment_state(gpu, machine, departure)
                ),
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
fn assignment_state(
    gpu: &GpuDevice,
    machine: &VmPciAssignment,
    departure: Departure,
) -> &'static str {
    let running = machine.state.is_active();
    if machine.role == GpuRole::DynamicHandoff {
        if running {
            "Runtime switching. The running machine has the GPU in its definition. Veyron does not know whether the guest can use it."
        } else {
            "Runtime switching. The machine receives the GPU with Start with GPU."
        }
    } else if !machine.devices.iter().all(|device| device.in_definition) {
        "Requested, but missing from the definition."
    } else if running {
        "In the definition of this running machine. Veyron does not know whether the guest can use it."
    } else if machine.devices.iter().any(|device| device.managed) {
        "Set up outside Veyron. The ordinary start is refused, because libvirt would take the GPU from the host. With DynamicGPU, Start with GPU transfers it first."
    } else if gpu.is_ready_for_passthrough() {
        "Saved. vfio-pci has the GPU, but passthrough is not tested."
    } else if machine.is_exactly(gpu) && matches!(departure, Departure::Switched { .. }) {
        "In the definition. The host has the GPU now, and Start with GPU moves it to the machine first."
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
    dynamicgpu: &DynamicGpuAvailability,
    actions: RuntimeActions,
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
        Some(item)
            if item.is_switchable()
                && machine.state == VmPowerState::ShutOff
                && !dynamicgpu.is_usable() =>
        {
            format!(
                "{name} starts with a GPU, which needs DynamicGPU. {}.",
                dynamicgpu.describe().trim_end_matches('.')
            )
        }
        Some(item) if item.saved_by_veyron && machine.state != VmPowerState::ShutOff => {
            format!("Power off {name} to remove its GPU.")
        }
        Some(item) if item.saved_by_veyron && item.role == GpuRole::DynamicHandoff => format!(
            "{name} uses runtime switching. Start with GPU transfers the GPU and starts it."
        ),
        Some(item) if item.saved_by_veyron && actions.start => format!(
            "{name} already has a GPU, and the host is using it. Start with GPU transfers it and starts {name}; the definition stays as it is."
        ),
        Some(item) if item.saved_by_veyron => {
            format!("{name} already has a GPU assignment, which can be removed.")
        }
        Some(_) => format!(
            "{name} has host devices that were not assigned by Veyron. Veyron does not change its definition. With DynamicGPU, Start with GPU can start it."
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
    use veyron_core::gpu::passthrough::GpuChangePreview;
    use veyron_core::ids::{PciAddress, VmId};

    #[test]
    fn each_gpu_shows_dynamicgpu_role() {
        let address = |bus| PciAddress::new(0, bus, 0, 0);
        let role = |bus| RoleGpu {
            address: address(bus),
            name: "GPU".into(),
            vendor: veyron_core::gpu::Vendor::Other,
        };
        let mut selection = DynamicGpuSelection {
            cpu: veyron_core::gpu::Vendor::Intel,
            host: Some(role(0)),
            primary: Some(role(2)),
            roles_confirmed: true,
            implementations: Vec::new(),
            status: veyron_core::integration::SelectionStatus::Verified,
            reasons: Vec::new(),
            changes: Vec::new(),
            verified_with_scripts: false,
            primary_devices: vec![address(2)],
            can_switch: false,
        };
        assert_eq!(
            role_line(Some(&selection), &address(0)),
            Some("Stays with Linux")
        );
        assert_eq!(
            role_line(Some(&selection), &address(2)),
            Some("Can move to a virtual machine")
        );
        assert_eq!(role_line(Some(&selection), &address(5)), None);
        assert_eq!(role_line(None, &address(2)), None);
        selection.roles_confirmed = false;
        assert_eq!(
            role_line(Some(&selection), &address(2)),
            Some("Role not confirmed in DynamicGPU")
        );
    }

    /// A host whose second GPU DynamicGPU can move, and one machine with it.
    fn loaded(driver: &str, usable: bool) -> Loaded {
        use veyron_core::gpu::device::{FunctionKind, IommuState, PciFunction, VfioState};
        use veyron_core::gpu::passthrough::AssignedPciDevice;
        use veyron_core::integration::{DynamicGpuInfo, TransferEngine};

        let addresses = [PciAddress::new(0, 2, 0, 0), PciAddress::new(0, 2, 0, 1)];
        let function = |address: &PciAddress, kind| PciFunction {
            address: address.clone(),
            vendor_id: 0x10de,
            device_id: 0x2d19,
            kind,
            name: "Device".into(),
            driver: Some(driver.into()),
            driver_override: None,
            available_drivers: Vec::new(),
            iommu_group: Some(12),
            reset_methods: Vec::new(),
            linked_to_gpu: false,
        };
        let gpu = GpuDevice {
            pci_address: addresses[0].clone(),
            vendor: "NVIDIA".into(),
            product: "Test".into(),
            current_driver: Some(driver.into()),
            iommu_group: Some(12),
            vendor_id: 0x10de,
            device_id: 0x2d19,
            integrated: false,
            boot_display: false,
            functions: vec![
                function(&addresses[0], FunctionKind::Display),
                function(&addresses[1], FunctionKind::Audio),
            ],
            group_neighbours: Vec::new(),
            outputs: Vec::new(),
            processes: Vec::new(),
            started: Vec::new(),
            device_nodes: Vec::new(),
            capabilities: Vec::new(),
        };
        Loaded {
            uri: "qemu:///system".into(),
            inventory: GpuInventory {
                iommu: IommuState::Active,
                iommu_groups: 20,
                vfio: VfioState::Loaded,
                gpus: vec![gpu],
                hidden_processes: 0,
                simulated: false,
            },
            assignments: PciAssignments {
                machines: vec![VmPciAssignment {
                    vm_id: VmId::new("a"),
                    vm_name: "guest".into(),
                    connection: "qemu:///system".into(),
                    state: VmPowerState::ShutOff,
                    role: GpuRole::PermanentPassthrough,
                    saved_by_veyron: true,
                    devices: addresses
                        .iter()
                        .map(|address| AssignedPciDevice {
                            address: address.clone(),
                            in_definition: true,
                            managed: false,
                        })
                        .collect(),
                }],
                unchecked: Vec::new(),
            },
            machines: vec![VmSummary {
                id: VmId::new("a"),
                name: "guest".into(),
                state: VmPowerState::ShutOff,
                reason: Default::default(),
            }],
            dynamicgpu: if usable {
                DynamicGpuAvailability::Connected(DynamicGpuInfo {
                    version: "0.1.0".into(),
                    program: "test".into(),
                    devices: addresses.to_vec(),
                    simulated: false,
                    engines: vec![TransferEngine::Program],
                })
            } else {
                DynamicGpuAvailability::Absent {
                    reason: "not installed".into(),
                }
            },
            selection: None,
            owners: vec![None],
            releases: vec![usable.then(Vec::new)],
            open: OpenTransfer::None,
            offload: OffloadAvailability::Unavailable {
                reason: String::new(),
            },
        }
    }

    fn actions(loaded: &Loaded) -> RuntimeActions {
        runtime_actions(
            loaded,
            loaded.inventory.gpus.first(),
            loaded.machines.first(),
            loaded.assignments.machines.first(),
        )
    }

    /// The buttons (assign, start, return).
    fn buttons(loaded: &Loaded) -> (bool, bool, bool) {
        let actions = actions(loaded);
        (actions.assign, actions.start, actions.give_back)
    }

    #[test]
    fn an_existing_assignment_can_start_with_its_gpu() {
        let mut state = loaded("nvidia", true);
        assert_eq!(buttons(&state), (true, true, false));
        let hint = |state: &Loaded| {
            machine_hint(
                state.machines.first(),
                state.assignments.machines.first(),
                &state.uri,
                1,
                &state.dynamicgpu,
                actions(state),
            )
        };
        assert!(hint(&state).contains("Start with GPU"));
        let row = |state: &Loaded| {
            machine_entries(
                &state.inventory.gpus[0],
                &state.assignments,
                state.departure(0),
            )
        };
        assert!(row(&state)
            .iter()
            .any(|(_, value)| value.contains("Start with GPU")));

        // Saved for runtime switching: nothing is left to assign.
        state.assignments.machines[0].role = GpuRole::DynamicHandoff;
        assert_eq!(buttons(&state), (false, true, false));

        // A running machine.
        state.machines[0].state = VmPowerState::Running;
        assert_eq!(buttons(&state), (false, false, false));

        // Without DynamicGPU, and with the GPU bound at boot.
        let absent = loaded("nvidia", false);
        assert_eq!(buttons(&absent), (false, false, false));
        assert!(!hint(&absent).contains("Start with GPU"));
        assert!(row(&absent)
            .iter()
            .any(|(_, value)| value.contains("cannot start")));
        assert!(!buttons(&loaded("vfio-pci", true)).1);

        // Managed by libvirt: not adopted. Without a GPU: assignable.
        let mut managed = loaded("nvidia", true);
        for device in &mut managed.assignments.machines[0].devices {
            device.managed = true;
        }
        assert!(!buttons(&managed).0);
        let mut empty = loaded("nvidia", true);
        empty.assignments.machines.clear();
        assert_eq!(buttons(&empty), (true, false, false));
    }

    #[test]
    fn the_gpu_can_return_only_while_it_is_away() {
        use veyron_core::gpu::journal::{TransferRecord, TransferStage};
        let mut state = loaded("vfio-pci", true);
        assert!(!buttons(&state).2);
        let record = TransferRecord {
            operation: "test".into(),
            boot: "boot".into(),
            vm_id: "a".into(),
            vm_name: "guest".into(),
            connection: "qemu:///system".into(),
            gpu: "0000:02:00.0".into(),
            functions: Vec::new(),
            stage: TransferStage::WithGuest,
            detail: String::new(),
        };
        state.open = OpenTransfer::WithGuest(record.clone());
        assert_eq!(buttons(&state), (false, false, true));
        state.open = OpenTransfer::Attention(record);
        assert_eq!(buttons(&state), (false, false, true));
    }

    fn review(steps: &[&str]) -> GpuReview {
        GpuReview {
            change: GpuChange::Assign {
                vm_id: VmId::new("a"),
                devices: Vec::new(),
                mode: AssignmentMode::Permanent,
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
    fn commands_are_split_like_a_terminal_without_a_shell() {
        let split = |text| split_command(text, Some("/home/someone"));
        assert_eq!(split("vkcube").unwrap(), ["vkcube"]);
        assert_eq!(
            split("  ./GravityMark.x64   -vk -benchmark 1 ").unwrap(),
            ["./GravityMark.x64", "-vk", "-benchmark", "1"]
        );
        assert_eq!(
            split(r#"~/FurMark/furmark --demo "furmark gl" '' a\ b "q\"uote" 'it''s'"#).unwrap(),
            [
                "/home/someone/FurMark/furmark",
                "--demo",
                "furmark gl",
                "",
                "a b",
                "q\"uote",
                "its"
            ]
        );
        assert_eq!(
            split("sh -c 'env | grep NV'").unwrap(),
            ["sh", "-c", "env | grep NV"]
        );
        for shell in [
            "vkcube | tee log",
            "a && b",
            "echo $HOME",
            "a > out",
            "a; b",
            "\"$x\"",
        ] {
            assert!(split(shell).unwrap_err().contains("sh -c"), "{shell}");
        }
        for broken in ["'open", "\"open", "end\\"] {
            assert!(split(broken).unwrap_err().contains("not closed") || broken.ends_with('\\'));
        }
        assert!(split("   ").unwrap_err().contains("Type the program"));
        assert!(split_command("~/game", None)
            .unwrap_err()
            .contains("home folder"));
    }

    #[test]
    fn program_messages_say_what_is_known() {
        let gpu = PciAddress::new(0, 2, 0, 0);
        let started = |ended_early, confirmed| OffloadStarted {
            pid: 42,
            name: "vkcube".into(),
            output: Some("/state/programs/vkcube.log".into()),
            ended_early,
            confirmed,
        };
        let running = started_message(&started(None, true), &gpu);
        assert!(running.contains("runs on GPU 0000:02:00.0 (PID 42)"));
        assert!(running.contains("cannot move to a virtual machine"));
        assert!(running.contains("/state/programs/vkcube.log"));
        let unseen = started_message(&started(None, false), &gpu);
        assert!(unseen.contains("did not see it reach"), "{unseen}");
        assert!(!unseen.contains("runs on"));
        assert!(started_message(&started(Some(3), false), &gpu).contains("exit code 3"));
        assert!(ended_message("vkcube", &OffloadEnd::Exited(0)).contains("can move again"));
        assert!(ended_message("vkcube", &OffloadEnd::Signalled(11)).contains("signal 11"));
        assert_eq!(
            program_name("/opt/GravityMark/GravityMark.x64"),
            "GravityMark.x64"
        );
    }

    #[test]
    fn proposed_xml_is_indented_by_nesting() {
        assert_eq!(
            tidy("<gpu>\n      <device>a</device>\n  </gpu>\n    <hostdev>\n      <source/>\n    </hostdev>\n"),
            "<gpu>\n  <device>a</device>\n</gpu>\n<hostdev>\n  <source/>\n</hostdev>"
        );
    }
}
