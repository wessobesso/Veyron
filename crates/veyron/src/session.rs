use veyron_core::error::Error;
use veyron_core::guest::{AgentHealth, GuestInformation};
use veyron_core::vm::state::{VmDetails, VmPowerState, VmSummary};

/// Hypervisor connection choices exposed by the desktop UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectionChoice {
    Session,
    System,
}

impl ConnectionChoice {
    pub fn from_index(index: i32) -> Self {
        if index == 1 {
            Self::System
        } else {
            Self::Session
        }
    }

    pub fn index(self) -> i32 {
        match self {
            Self::Session => 0,
            Self::System => 1,
        }
    }

    pub fn uri(self) -> &'static str {
        match self {
            Self::Session => "qemu:///session",
            Self::System => "qemu:///system",
        }
    }
}

/// Theme choices exposed by the desktop UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThemeChoice {
    System,
    Light,
    Dark,
}

impl ThemeChoice {
    pub fn from_index(index: i32) -> Self {
        match index {
            1 => Self::Light,
            2 => Self::Dark,
            _ => Self::System,
        }
    }

    pub fn index(self) -> i32 {
        match self {
            Self::System => 0,
            Self::Light => 1,
            Self::Dark => 2,
        }
    }
}

/// UI-facing machine row mapped from inventory data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MachineRow {
    pub id: String,
    pub name: String,
    pub state: VmPowerState,
    pub state_label: String,
    pub state_kind: String,
}

/// Toolbar and menu enablement for the selected virtual machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LifecycleActions {
    pub start: bool,
    pub pause: bool,
    pub resume: bool,
    pub shutdown: bool,
    pub force_stop: bool,
    pub console: bool,
}

pub fn lifecycle_actions(
    state: Option<VmPowerState>,
    hypervisor_ready: bool,
    busy: bool,
) -> LifecycleActions {
    let Some(state) = state.filter(|_| hypervisor_ready && !busy) else {
        return LifecycleActions::default();
    };
    LifecycleActions {
        start: state.allows(veyron_core::vm::LifecycleOp::Start),
        pause: state.allows(veyron_core::vm::LifecycleOp::Pause),
        resume: state.allows(veyron_core::vm::LifecycleOp::Resume),
        shutdown: state.allows(veyron_core::vm::LifecycleOp::Shutdown),
        force_stop: state.allows(veyron_core::vm::LifecycleOp::ForceStop),
        console: veyron_core::vm::ConsoleEndpoint::suitable_state(state),
    }
}

pub fn power_state_label(state: VmPowerState) -> &'static str {
    match state {
        VmPowerState::Undefined => "Undefined",
        VmPowerState::ShutOff => "Powered off",
        VmPowerState::Running => "Running",
        VmPowerState::Paused => "Paused",
        VmPowerState::Asleep => "Asleep",
        VmPowerState::Saved => "Saved",
        VmPowerState::Crashed => "Crashed",
    }
}

pub fn power_state_kind(state: VmPowerState) -> &'static str {
    match state {
        VmPowerState::Undefined => "undefined",
        VmPowerState::ShutOff => "shut-off",
        VmPowerState::Running => "running",
        VmPowerState::Paused | VmPowerState::Asleep => "paused",
        VmPowerState::Saved => "saved",
        VmPowerState::Crashed => "crashed",
    }
}

pub fn machine_row(summary: &VmSummary) -> MachineRow {
    MachineRow {
        id: summary.id.as_str().to_string(),
        name: summary.name.clone(),
        state: summary.state,
        state_label: power_state_label(summary.state).to_string(),
        state_kind: power_state_kind(summary.state).to_string(),
    }
}

/// Layout-preview rows used only when `VEYRON_UI_PREVIEW=1`.
/// These are not registered virtual machines.
pub fn preview_inventory() -> Vec<MachineRow> {
    vec![
        MachineRow {
            id: "preview-1".into(),
            name: "Preview machine A".into(),
            state: VmPowerState::ShutOff,
            state_label: "Powered off".into(),
            state_kind: "shut-off".into(),
        },
        MachineRow {
            id: "preview-2".into(),
            name: "Preview machine B".into(),
            state: VmPowerState::Running,
            state_label: "Running".into(),
            state_kind: "running".into(),
        },
    ]
}

pub fn placeholder_details() -> Vec<(String, String)> {
    vec![
        ("UUID".into(), "Preview".into()),
        ("Operating system".into(), "Not available yet".into()),
        ("Firmware".into(), "Not available yet".into()),
        ("Chipset".into(), "Not available yet".into()),
        ("Processors".into(), "Not available yet".into()),
        ("Memory".into(), "Not available yet".into()),
        ("Storage".into(), "Not available yet".into()),
        ("Network".into(), "Not available yet".into()),
        ("Display".into(), "Not available yet".into()),
        ("GPU assignment".into(), "Not available yet".into()),
        ("Audio".into(), "Not available yet".into()),
        ("USB".into(), "Not available yet".into()),
        ("TPM".into(), "Not available yet".into()),
    ]
}

pub fn details_entries(details: &VmDetails) -> Vec<(String, String)> {
    let memory = if details.memory_mib == 0 {
        "Unknown".to_string()
    } else if details.memory_mib % 1024 == 0 {
        format!(
            "{} MiB ({} GiB)",
            details.memory_mib,
            details.memory_mib / 1024
        )
    } else {
        format!("{} MiB", details.memory_mib)
    };
    let processors = if details.vcpus == 0 {
        "Unknown".to_string()
    } else {
        format!("{} vCPU", details.vcpus)
    };
    let os = if details.description.is_empty() {
        details.os_type.clone()
    } else {
        format!("{} — {}", details.os_type, details.description)
    };

    let mut entries = Vec::new();
    if !details.reason.describe().is_empty() {
        entries.push(("State".into(), details.reason.describe().into()));
    }
    let sleep = if details.guest_sleep {
        "Allowed. A guest that is left alone may go to sleep, and with a passed-through GPU it may not wake up again. Turn this off in Settings, Advanced."
    } else {
        "Off. The guest cannot suspend itself."
    };
    entries.extend([
        ("UUID".into(), details.id.as_str().to_string()),
        ("Title".into(), details.title.clone()),
        ("Operating system".into(), os),
        ("Firmware".into(), details.firmware.clone()),
        ("Chipset".into(), details.chipset.clone()),
        ("Processors".into(), processors),
        ("Memory".into(), memory),
        ("Storage".into(), details.storage.clone()),
        ("Network".into(), details.network.clone()),
        ("Display".into(), details.display.clone()),
        ("GPU assignment".into(), details.gpu_assignment.clone()),
        ("Audio".into(), details.audio.clone()),
        ("USB".into(), details.usb.clone()),
        ("TPM".into(), details.tpm.clone()),
        ("Guest sleep".into(), sleep.into()),
    ]);
    entries
}

/// Rows reported by a running guest. Values come from inside the guest, so
/// each row states which agent supplied or failed to supply them.
pub fn guest_entries(guest: &GuestInformation) -> Vec<(String, String)> {
    let mut rows = vec![("Guest agent".to_string(), guest.guest_agent.message.clone())];
    if guest.guest_agent.health == AgentHealth::Connected {
        rows.push(("Guest OS".into(), guest.os.label()));
        rows.push(("Guest hostname".into(), guest.hostname.clone()));
        let filesystems: Vec<_> = guest.filesystems.iter().map(|item| item.label()).collect();
        rows.push(("Guest filesystems".into(), filesystems.join(", ")));
    }
    let addresses: Vec<_> = guest
        .addresses
        .iter()
        .filter(|address| address.interface != "lo")
        .map(|address| address.label())
        .collect();
    rows.push(("Guest addresses".into(), addresses.join(", ")));
    rows.push(("SPICE agent".into(), guest.spice_agent.message.clone()));
    for folder in guest.integration.enabled_virtiofs() {
        rows.push((
            format!("Shared folder {}", folder.mount_tag),
            format!(
                "{} · mount in a Linux guest with: mount -t virtiofs {} /mnt/{}",
                folder.access.label(),
                folder.mount_tag,
                folder.mount_tag
            ),
        ));
    }
    rows.retain(|(_, value)| !value.is_empty());
    rows
}

pub fn error_message(error: &Error) -> String {
    let (message, hint) = veyron_core::ops::explain_error(error);
    if hint.is_empty() {
        message
    } else {
        let message = message.trim_end();
        let stop = if message.ends_with(['.', '!', '?', ':']) {
            ""
        } else {
            "."
        };
        format!("{message}{stop} {hint}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use veyron_core::ids::VmId;

    #[test]
    fn session_is_the_default_connection() {
        assert_eq!(ConnectionChoice::from_index(0).uri(), "qemu:///session");
        assert_eq!(ConnectionChoice::from_index(1).uri(), "qemu:///system");
        assert_eq!(ConnectionChoice::from_index(99), ConnectionChoice::Session);
    }

    #[test]
    fn machine_rows_preserve_name_and_state() {
        let summary = VmSummary {
            id: VmId::new("vm-1"),
            name: "Example".into(),
            state: VmPowerState::Paused,
            reason: Default::default(),
        };
        let row = machine_row(&summary);
        assert_eq!(row.name, "Example");
        assert_eq!(row.state, VmPowerState::Paused);
        assert_eq!(row.state_label, "Paused");
        assert_eq!(row.state_kind, "paused");
    }

    #[test]
    fn lifecycle_actions_follow_power_state() {
        let off = lifecycle_actions(Some(VmPowerState::ShutOff), true, false);
        assert!(off.start);
        assert!(!off.pause);
        assert!(!off.shutdown);
        assert!(!off.force_stop);
        assert!(!off.console);

        let running = lifecycle_actions(Some(VmPowerState::Running), true, false);
        assert!(!running.start);
        assert!(running.pause);
        assert!(running.shutdown);
        assert!(running.force_stop);
        assert!(!running.resume);
        assert!(running.console);

        let paused = lifecycle_actions(Some(VmPowerState::Paused), true, false);
        assert!(paused.resume);
        assert!(paused.force_stop);
        assert!(!paused.shutdown);
        assert!(paused.console);

        let busy = lifecycle_actions(Some(VmPowerState::Running), true, true);
        assert_eq!(busy, LifecycleActions::default());
    }

    #[test]
    fn placeholder_details_cover_core_categories() {
        let details = placeholder_details();
        assert!(details.iter().any(|(label, _)| label == "Storage"));
        assert!(details.iter().any(|(label, _)| label == "GPU assignment"));
    }

    #[test]
    fn preview_inventory_is_labeled_as_preview() {
        let rows = preview_inventory();
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|row| row.name.starts_with("Preview ")));
    }

    #[test]
    fn details_entries_include_uuid_and_power_related_fields() {
        let details = VmDetails {
            id: VmId::new("11111111-2222-4333-8444-555555555555"),
            name: "example-windows".into(),
            title: "Windows 11".into(),
            description: String::new(),
            state: VmPowerState::ShutOff,
            reason: veyron_core::vm::StateReason::Unexplained,
            memory_mib: 8192,
            vcpus: 8,
            os_type: "hvm".into(),
            firmware: "UEFI with Secure Boot".into(),
            chipset: "Q35".into(),
            storage: "disk.qcow2".into(),
            network: "NAT virtio (default)".into(),
            display: "SPICE · vga".into(),
            gpu_assignment: "Host PCI passthrough: 0000:01:00.0".into(),
            audio: "spice".into(),
            usb: "USB 3".into(),
            tpm: "Present".into(),
            guest_sleep: true,
        };
        let entries = details_entries(&details);
        assert!(entries
            .iter()
            .any(|(label, value)| label == "UUID" && value.contains("11111111-2222")));
        assert!(entries
            .iter()
            .any(|(label, value)| label == "Memory" && value.contains("8192")));
        assert!(entries.iter().any(|(label, _)| label == "TPM"));
        assert_eq!(entries[0].0, "State");
        assert!(entries[0].1.contains("QEMU log"));
        assert!(entries
            .iter()
            .any(|(label, value)| label == "Guest sleep" && value.contains("Settings")));
    }

    #[test]
    fn guest_rows_separate_agent_status_from_guest_data() {
        use veyron_core::guest::{GuestAgentStatus, GuestIntegrationSettings, GuestIpAddress};

        let mut guest =
            GuestInformation::powered_off(VmId::new("vm-1"), GuestIntegrationSettings::default());
        guest.guest_agent = GuestAgentStatus::unavailable(true, "not responding");
        guest.hostname = "stale".into();
        let rows = guest_entries(&guest);
        assert!(rows
            .iter()
            .any(|(label, value)| label == "Guest agent" && value == "not responding"));
        assert!(rows.iter().all(|(label, _)| label != "Guest hostname"));

        guest.guest_agent.health = AgentHealth::Connected;
        for (interface, address) in [("lo", "127.0.0.1"), ("eth0", "10.0.2.15")] {
            guest.addresses.push(GuestIpAddress {
                interface: interface.into(),
                mac_address: String::new(),
                address: address.into(),
                prefix: 24,
                family: "ipv4".into(),
            });
        }
        let rows = guest_entries(&guest);
        let addresses = rows
            .iter()
            .find(|(label, _)| label == "Guest addresses")
            .unwrap();
        assert!(addresses.1.contains("10.0.2.15") && !addresses.1.contains("127.0.0.1"));
        assert!(rows.iter().any(|(label, _)| label == "Guest hostname"));
    }

    #[test]
    fn permission_errors_keep_their_wording() {
        let message = error_message(&Error::PermissionDenied(
            "connect qemu:///system: access denied".into(),
        ));
        assert!(message.contains("permission denied"));
        assert!(message.contains("qemu:///system"));
    }
}
