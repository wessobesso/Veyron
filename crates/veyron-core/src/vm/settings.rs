use crate::error::{Error, Result};
use crate::guest::GuestIntegrationSettings;
use crate::hardware::{
    validate_cpu_model, validate_cpu_pinning, validate_firmware_choice, validate_input,
    validate_memory_balloon, validate_numa, validate_timer_policy, validate_tpm, validate_watchdog,
    ClockTimerSettings, CpuPin, InputSettings, NumaCell, TpmSettings, WatchdogSettings,
};
use crate::ids::VmId;
use crate::secure_boot::SecureBootKeys;
use crate::usb::{validate_usb_assignment, AssignedUsbDevice};
use crate::vm::config::{
    BootDevice, Chipset, DiskFormat, DisplayChannel, FirmwareKind, NetworkAttachment, NetworkModel,
    StorageControllerKind, UsbController,
};
use crate::vm::create::validate_machine_name;
use crate::vm::display::validate_display_settings;
use crate::vm::state::VmPowerState;

/// A setting that is visible but not editable in this phase.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnsupportedSetting {
    pub section: String,
    pub label: String,
    pub value: String,
    pub reason: String,
}

/// One reviewed difference between the loaded and edited configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsChange {
    pub section: String,
    pub label: String,
    pub before: String,
    pub after: String,
}

/// Review of pending settings changes.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SettingsReview {
    pub changes: Vec<SettingsChange>,
}

impl SettingsReview {
    pub fn is_empty(&self) -> bool {
        self.changes.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GeneralSettings {
    pub name: String,
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SystemSettings {
    pub vcpus: u32,
    pub sockets: u16,
    pub cores: u16,
    pub threads: u16,
    pub host_passthrough: bool,
    pub cpu_model: String,
    pub cpu_pins: Vec<CpuPin>,
    pub numa_cells: Vec<NumaCell>,
    pub memory_mib: u32,
    pub current_memory_mib: u32,
    pub ballooning: bool,
    pub chipset: Chipset,
    pub firmware: FirmwareKind,
    /// What the UEFI variables contain at present. A fact, not a setting.
    pub secure_boot_keys: SecureBootKeys,
    /// Add Microsoft's keys to a copy of the UEFI variables when saving.
    pub enroll_secure_boot_keys: bool,
    pub boot_order: Vec<BootDevice>,
    pub scsi_controller: bool,
    pub sata_controller: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisplaySettings {
    pub channel: DisplayChannel,
    pub video_adapter: String,
    pub vram_kib: Option<u32>,
    pub ram_kib: Option<u32>,
    pub vgamem_kib: Option<u32>,
    pub heads: u32,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub accel3d: bool,
}

impl Default for DisplaySettings {
    fn default() -> Self {
        Self {
            channel: DisplayChannel::Spice,
            video_adapter: "virtio".into(),
            vram_kib: None,
            ram_kib: None,
            vgamem_kib: None,
            heads: 1,
            width: None,
            height: None,
            accel3d: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskSettings {
    pub path: String,
    pub device: String,
    pub bus: StorageControllerKind,
    pub format: DiskFormat,
    pub readonly: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StorageSettings {
    pub disks: Vec<DiskSettings>,
    pub iso_path: String,
    /// The drive with the VirtIO drivers for Windows. Empty without one.
    pub driver_iso_path: String,
}

impl StorageSettings {
    /// Files that are attached now must exist. One that was attached before
    /// and got lost must not keep other settings from being saved.
    pub fn validate_new_media(&self, edited: &Self) -> Result<()> {
        for (before, after, label) in [
            (&self.iso_path, &edited.iso_path, "installation media path"),
            (
                &self.driver_iso_path,
                &edited.driver_iso_path,
                "driver disc path",
            ),
        ] {
            if before.trim() != after.trim() && !after.trim().is_empty() {
                crate::validate::validate_existing_file(after, label)?;
            }
        }
        if !edited.iso_path.trim().is_empty()
            && edited.iso_path.trim() == edited.driver_iso_path.trim()
        {
            return Err(Error::InvalidConfig(
                "the same disc is selected as installation media and as driver disc".into(),
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioSettings {
    pub enabled: bool,
    pub backend: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetworkInterfaceSettings {
    pub attachment: NetworkAttachment,
    pub source: String,
    pub model: NetworkModel,
    pub mac_address: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetworkSettings {
    pub interfaces: Vec<NetworkInterfaceSettings>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsbSettings {
    pub controller: UsbController,
    pub devices: Vec<AssignedUsbDevice>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdvancedSettings {
    pub tpm: TpmSettings,
    pub clock: String,
    pub timers: ClockTimerSettings,
    pub on_poweroff: String,
    pub on_reboot: String,
    pub on_crash: String,
    pub input: InputSettings,
    pub serial_ports: u32,
    pub parallel_ports: u32,
    pub watchdog: WatchdogSettings,
    pub rng: bool,
    /// Whether the guest may put itself to sleep or hibernate.
    pub guest_sleep: bool,
}

/// Typed offline configuration loaded from a libvirt domain definition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VmSettings {
    pub id: VmId,
    pub uuid: String,
    pub general: GeneralSettings,
    pub system: SystemSettings,
    pub display: DisplaySettings,
    pub storage: StorageSettings,
    pub audio: AudioSettings,
    pub network: NetworkSettings,
    pub usb: UsbSettings,
    pub guest_integration: GuestIntegrationSettings,
    pub advanced: AdvancedSettings,
    pub unsupported: Vec<UnsupportedSetting>,
}

/// Confirmed request to write inactive domain settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VmSettingsUpdate {
    pub original: VmSettings,
    pub edited: VmSettings,
    pub confirmed: bool,
}

impl VmSettings {
    pub fn editable_when(state: VmPowerState) -> bool {
        matches!(state, VmPowerState::ShutOff)
    }

    pub fn require_offline(state: VmPowerState) -> Result<()> {
        if Self::editable_when(state) {
            Ok(())
        } else {
            Err(Error::InvalidState(
                "settings can be changed only while the virtual machine is powered off".into(),
            ))
        }
    }

    pub fn validate(&self) -> Result<()> {
        validate_machine_name(&self.general.name)?;
        if self.system.vcpus == 0 {
            return Err(Error::InvalidConfig("CPU count must be at least 1".into()));
        }
        if self.system.sockets == 0 || self.system.cores == 0 || self.system.threads == 0 {
            return Err(Error::InvalidConfig(
                "CPU topology values must be at least 1".into(),
            ));
        }
        let topology = u32::from(self.system.sockets)
            * u32::from(self.system.cores)
            * u32::from(self.system.threads);
        if topology != self.system.vcpus {
            return Err(Error::InvalidConfig(
                "CPU topology must match the vCPU count".into(),
            ));
        }
        validate_cpu_model(&self.system.cpu_model, self.system.host_passthrough)?;
        validate_cpu_pinning(&self.system.cpu_pins, self.system.vcpus, None)?;
        if self.system.memory_mib < 256 {
            return Err(Error::InvalidConfig(
                "memory must be at least 256 MiB".into(),
            ));
        }
        validate_memory_balloon(
            self.system.memory_mib,
            self.system.current_memory_mib,
            self.system.ballooning,
        )?;
        validate_numa(
            &self.system.numa_cells,
            self.system.vcpus,
            self.system.memory_mib,
        )?;
        validate_firmware_choice(self.system.chipset, self.system.firmware, None)?;
        if self.system.boot_order.is_empty() {
            return Err(Error::InvalidConfig(
                "boot order must include at least one device".into(),
            ));
        }
        validate_display_settings(
            &self.display.video_adapter,
            self.display.vram_kib,
            self.display.ram_kib,
            self.display.vgamem_kib,
            self.display.heads,
            self.display.width,
            self.display.height,
        )?;
        if self.storage.disks.is_empty() {
            return Err(Error::InvalidConfig(
                "the virtual machine must keep at least one disk".into(),
            ));
        }
        for disk in &self.storage.disks {
            if disk.path.trim().is_empty() {
                return Err(Error::InvalidConfig("disk paths must not be empty".into()));
            }
            if disk.bus == StorageControllerKind::Nvme && self.system.chipset != Chipset::Q35 {
                return Err(Error::InvalidConfig(
                    "virtual NVMe disks require a Q35 guest chipset".into(),
                ));
            }
        }
        if self.audio.enabled && self.audio.backend.trim().eq_ignore_ascii_case("none") {
            return Err(Error::InvalidConfig(
                "the audio backend \"none\" is silent; choose another backend or turn audio off"
                    .into(),
            ));
        }
        if self.audio.enabled && self.audio.backend.trim().is_empty() {
            return Err(Error::InvalidConfig(
                "audio backend must not be empty when audio is enabled".into(),
            ));
        }
        for interface in &self.network.interfaces {
            if matches!(
                interface.attachment,
                NetworkAttachment::Bridged | NetworkAttachment::Macvtap
            ) && interface.source.trim().is_empty()
            {
                return Err(Error::InvalidConfig(
                    "bridged and macvtap interfaces require a host source".into(),
                ));
            }
            if !interface.mac_address.trim().is_empty() {
                validate_mac(&interface.mac_address)?;
            }
        }
        validate_usb_assignment(self.usb.controller, &self.usb.devices)?;
        self.guest_integration
            .validate(self.display.channel == DisplayChannel::Spice)?;
        validate_tpm(
            self.system.chipset,
            self.system.firmware,
            &self.advanced.tpm,
        )?;
        validate_clock(&self.advanced.clock)?;
        validate_timer_policy(&self.advanced.timers.rtc_tickpolicy, "RTC")?;
        validate_timer_policy(&self.advanced.timers.pit_tickpolicy, "PIT")?;
        validate_lifecycle_action(&self.advanced.on_poweroff, "power off")?;
        validate_lifecycle_action(&self.advanced.on_reboot, "reboot")?;
        validate_lifecycle_action(&self.advanced.on_crash, "crash")?;
        validate_input(&self.advanced.input.pointing_device)?;
        if self.advanced.serial_ports > 4 || self.advanced.parallel_ports > 2 {
            return Err(Error::InvalidConfig(
                "serial ports are limited to 4 and parallel ports to 2".into(),
            ));
        }
        validate_watchdog(&self.advanced.watchdog)?;
        Ok(())
    }

    pub fn review_against(&self, edited: &VmSettings) -> SettingsReview {
        let mut changes = Vec::new();
        push_change(
            &mut changes,
            "General",
            "Name",
            &self.general.name,
            &edited.general.name,
        );
        push_change(
            &mut changes,
            "General",
            "Description",
            empty_as_none(&self.general.description),
            empty_as_none(&edited.general.description),
        );
        push_change(
            &mut changes,
            "System",
            "Processors",
            &format!("{} vCPU", self.system.vcpus),
            &format!("{} vCPU", edited.system.vcpus),
        );
        push_change(
            &mut changes,
            "System",
            "CPU topology",
            &topology_label(&self.system),
            &topology_label(&edited.system),
        );
        push_change(
            &mut changes,
            "System",
            "CPU mode",
            cpu_mode_label(&self.system),
            cpu_mode_label(&edited.system),
        );
        push_change(
            &mut changes,
            "System",
            "CPU pinning",
            &pin_label(&self.system.cpu_pins),
            &pin_label(&edited.system.cpu_pins),
        );
        push_change(
            &mut changes,
            "System",
            "NUMA",
            &numa_label(&self.system.numa_cells),
            &numa_label(&edited.system.numa_cells),
        );
        push_change(
            &mut changes,
            "System",
            "Memory",
            &format!("{} MiB", self.system.memory_mib),
            &format!("{} MiB", edited.system.memory_mib),
        );
        push_change(
            &mut changes,
            "System",
            "Current memory",
            &format!("{} MiB", self.system.current_memory_mib),
            &format!("{} MiB", edited.system.current_memory_mib),
        );
        push_change(
            &mut changes,
            "System",
            "Memory ballooning",
            enabled_label(self.system.ballooning),
            enabled_label(edited.system.ballooning),
        );
        push_change(
            &mut changes,
            "System",
            "Chipset",
            chipset_label(self.system.chipset),
            chipset_label(edited.system.chipset),
        );
        push_change(
            &mut changes,
            "System",
            "Firmware",
            firmware_label(self.system.firmware),
            firmware_label(edited.system.firmware),
        );
        if edited.system.enroll_secure_boot_keys {
            push_change(
                &mut changes,
                "System",
                "Secure Boot keys",
                match self.system.secure_boot_keys {
                    SecureBootKeys::Missing => "None",
                    _ => "Unknown",
                },
                "Microsoft's keys, in a new copy of the UEFI variables",
            );
        }
        push_change(
            &mut changes,
            "System",
            "Boot order",
            &boot_label(&self.system.boot_order),
            &boot_label(&edited.system.boot_order),
        );
        push_change(
            &mut changes,
            "System",
            "SCSI controller",
            enabled_label(self.system.scsi_controller),
            enabled_label(edited.system.scsi_controller),
        );
        push_change(
            &mut changes,
            "System",
            "SATA controller",
            enabled_label(self.system.sata_controller),
            enabled_label(edited.system.sata_controller),
        );
        push_change(
            &mut changes,
            "Display",
            "Console",
            display_label(self.display.channel),
            display_label(edited.display.channel),
        );
        push_change(
            &mut changes,
            "Display",
            "Video adapter",
            &self.display.video_adapter,
            &edited.display.video_adapter,
        );
        push_change(
            &mut changes,
            "Display",
            "Video memory",
            &optional_kib(self.display.vram_kib),
            &optional_kib(edited.display.vram_kib),
        );
        push_change(
            &mut changes,
            "Display",
            "Heads",
            &self.display.heads.to_string(),
            &edited.display.heads.to_string(),
        );
        push_change(
            &mut changes,
            "Display",
            "Resolution",
            &resolution_label(self.display.width, self.display.height),
            &resolution_label(edited.display.width, edited.display.height),
        );
        push_change(
            &mut changes,
            "Display",
            "3D acceleration",
            if self.display.accel3d {
                "Enabled"
            } else {
                "Disabled"
            },
            if edited.display.accel3d {
                "Enabled"
            } else {
                "Disabled"
            },
        );
        for (index, disk) in edited.storage.disks.iter().enumerate() {
            if let Some(original) = self.storage.disks.get(index) {
                push_change(
                    &mut changes,
                    "Storage",
                    &format!("Disk {} bus", index + 1),
                    bus_label(original.bus),
                    bus_label(disk.bus),
                );
            }
        }
        push_change(
            &mut changes,
            "Storage",
            "ISO",
            empty_as_none(&self.storage.iso_path),
            empty_as_none(&edited.storage.iso_path),
        );
        push_change(
            &mut changes,
            "Storage",
            "Windows driver disc",
            empty_as_none(&self.storage.driver_iso_path),
            empty_as_none(&edited.storage.driver_iso_path),
        );
        push_change(
            &mut changes,
            "Audio",
            "Audio",
            &audio_label(&self.audio),
            &audio_label(&edited.audio),
        );
        if self.network.interfaces.len() != edited.network.interfaces.len() {
            push_change(
                &mut changes,
                "Network",
                "Interface count",
                &self.network.interfaces.len().to_string(),
                &edited.network.interfaces.len().to_string(),
            );
        }
        for (index, interface) in edited.network.interfaces.iter().enumerate() {
            let before = self
                .network
                .interfaces
                .get(index)
                .map(interface_label)
                .unwrap_or_else(|| "None".into());
            push_change(
                &mut changes,
                "Network",
                &format!("Interface {}", index + 1),
                &before,
                &interface_label(interface),
            );
        }
        push_change(
            &mut changes,
            "USB",
            "Controller",
            usb_label(self.usb.controller),
            usb_label(edited.usb.controller),
        );
        push_change(
            &mut changes,
            "USB",
            "Assigned devices",
            &usb_devices_label(&self.usb.devices),
            &usb_devices_label(&edited.usb.devices),
        );
        push_change(
            &mut changes,
            "Guest Integration",
            "Shared folders and agent channels",
            &self.guest_integration.summary(),
            &edited.guest_integration.summary(),
        );
        push_change(
            &mut changes,
            "Advanced",
            "TPM",
            &self.advanced.tpm.label(),
            &edited.advanced.tpm.label(),
        );
        push_change(
            &mut changes,
            "Advanced",
            "Clock",
            &self.advanced.clock,
            &edited.advanced.clock,
        );
        push_change(
            &mut changes,
            "Advanced",
            "RTC timer",
            &self.advanced.timers.rtc_tickpolicy,
            &edited.advanced.timers.rtc_tickpolicy,
        );
        push_change(
            &mut changes,
            "Advanced",
            "PIT timer",
            &self.advanced.timers.pit_tickpolicy,
            &edited.advanced.timers.pit_tickpolicy,
        );
        push_change(
            &mut changes,
            "Advanced",
            "HPET",
            enabled_label(self.advanced.timers.hpet_present),
            enabled_label(edited.advanced.timers.hpet_present),
        );
        push_change(
            &mut changes,
            "Advanced",
            "On power off",
            &self.advanced.on_poweroff,
            &edited.advanced.on_poweroff,
        );
        push_change(
            &mut changes,
            "Advanced",
            "On reboot",
            &self.advanced.on_reboot,
            &edited.advanced.on_reboot,
        );
        push_change(
            &mut changes,
            "Advanced",
            "On crash",
            &self.advanced.on_crash,
            &edited.advanced.on_crash,
        );
        push_change(
            &mut changes,
            "Advanced",
            "Pointing device",
            &self.advanced.input.pointing_device,
            &edited.advanced.input.pointing_device,
        );
        push_change(
            &mut changes,
            "Advanced",
            "Serial ports",
            &self.advanced.serial_ports.to_string(),
            &edited.advanced.serial_ports.to_string(),
        );
        push_change(
            &mut changes,
            "Advanced",
            "Parallel ports",
            &self.advanced.parallel_ports.to_string(),
            &edited.advanced.parallel_ports.to_string(),
        );
        push_change(
            &mut changes,
            "Advanced",
            "Watchdog",
            &watchdog_label(&self.advanced.watchdog),
            &watchdog_label(&edited.advanced.watchdog),
        );
        push_change(
            &mut changes,
            "Advanced",
            "Guest sleep and hibernation",
            enabled_label(self.advanced.guest_sleep),
            enabled_label(edited.advanced.guest_sleep),
        );
        push_change(
            &mut changes,
            "Advanced",
            "Random number generator",
            enabled_label(self.advanced.rng),
            enabled_label(edited.advanced.rng),
        );
        SettingsReview { changes }
    }
}

impl VmSettingsUpdate {
    pub fn validate(&self) -> Result<SettingsReview> {
        if !self.confirmed {
            return Err(Error::SettingsConfirmationRequired);
        }
        if self.original.id != self.edited.id || self.original.uuid != self.edited.uuid {
            return Err(Error::InvalidConfig(
                "settings updates cannot change the virtual machine identity".into(),
            ));
        }
        self.edited.validate()?;
        self.original
            .storage
            .validate_new_media(&self.edited.storage)?;
        preserve_locked_fields(&self.original, &self.edited)?;
        let review = self.original.review_against(&self.edited);
        if review.is_empty() {
            return Err(Error::InvalidConfig(
                "there are no settings changes to save".into(),
            ));
        }
        Ok(review)
    }
}

fn preserve_locked_fields(original: &VmSettings, edited: &VmSettings) -> Result<()> {
    if original.system.secure_boot_keys != edited.system.secure_boot_keys {
        return Err(Error::InvalidConfig(
            "the state of the Secure Boot keys cannot be edited".into(),
        ));
    }
    if edited.system.enroll_secure_boot_keys {
        if edited.system.firmware != FirmwareKind::UefiSecureBoot {
            return Err(Error::InvalidConfig(
                "Secure Boot keys can only be enrolled together with Secure Boot".into(),
            ));
        }
        if !original.system.secure_boot_keys.can_be_added() {
            return Err(Error::InvalidConfig(
                "the machine already has Secure Boot keys, which are never replaced".into(),
            ));
        }
    }
    if original.storage.disks.len() != edited.storage.disks.len() {
        return Err(Error::InvalidConfig(
            "adding or removing virtual disks is reserved for a later phase".into(),
        ));
    }
    for (before, after) in original.storage.disks.iter().zip(&edited.storage.disks) {
        if before.path != after.path
            || before.format != after.format
            || before.device != after.device
        {
            return Err(Error::InvalidConfig(
                "existing disk volumes, formats, and device roles cannot be changed".into(),
            ));
        }
    }
    if original.unsupported != edited.unsupported {
        return Err(Error::InvalidConfig(
            "unsupported settings cannot be modified".into(),
        ));
    }
    if original.advanced.tpm.enabled
        && edited.advanced.tpm.enabled
        && original.advanced.tpm.backend != edited.advanced.tpm.backend
        && original.advanced.tpm.backend == "passthrough"
    {
        return Err(Error::InvalidConfig(
            "existing TPM passthrough backends cannot be converted silently".into(),
        ));
    }
    if original.advanced.tpm.enabled
        && edited.advanced.tpm.enabled
        && !original.advanced.tpm.source_path.is_empty()
        && original.advanced.tpm.source_path != edited.advanced.tpm.source_path
    {
        return Err(Error::InvalidConfig(
            "existing TPM storage paths cannot be changed".into(),
        ));
    }
    Ok(())
}

pub fn validate_mac(value: &str) -> Result<()> {
    let parts: Vec<&str> = value.trim().split(':').collect();
    if parts.len() != 6
        || parts
            .iter()
            .any(|part| part.len() != 2 || u8::from_str_radix(part, 16).is_err())
    {
        return Err(Error::InvalidConfig(
            "MAC address must use the form 52:54:00:12:34:56".into(),
        ));
    }
    Ok(())
}

fn validate_clock(value: &str) -> Result<()> {
    match value.trim() {
        "utc" | "localtime" | "timezone" | "variable" => Ok(()),
        _ => Err(Error::InvalidConfig(
            "clock offset must be utc, localtime, timezone, or variable".into(),
        )),
    }
}

fn validate_lifecycle_action(value: &str, label: &str) -> Result<()> {
    match value.trim() {
        "destroy" | "restart" | "preserve" | "rename-restart" | "coredump-destroy"
        | "coredump-restart" => Ok(()),
        _ => Err(Error::InvalidConfig(format!(
            "{label} action is not a supported libvirt value"
        ))),
    }
}

fn push_change(
    changes: &mut Vec<SettingsChange>,
    section: &str,
    label: &str,
    before: &str,
    after: &str,
) {
    if before != after {
        changes.push(SettingsChange {
            section: section.into(),
            label: label.into(),
            before: before.into(),
            after: after.into(),
        });
    }
}

fn empty_as_none(value: &str) -> &str {
    if value.trim().is_empty() {
        "None"
    } else {
        value
    }
}

fn topology_label(system: &SystemSettings) -> String {
    format!(
        "{} sockets × {} cores × {} threads",
        system.sockets, system.cores, system.threads
    )
}

fn cpu_mode_label(system: &SystemSettings) -> &str {
    if system.host_passthrough {
        "host-passthrough"
    } else if system.cpu_model.trim().is_empty() {
        "hypervisor default"
    } else {
        system.cpu_model.as_str()
    }
}

fn pin_label(pins: &[CpuPin]) -> String {
    if pins.is_empty() {
        "None".into()
    } else {
        pins.iter()
            .map(|pin| format!("{}→{}", pin.vcpu, pin.cpuset))
            .collect::<Vec<_>>()
            .join(", ")
    }
}

fn numa_label(cells: &[NumaCell]) -> String {
    if cells.is_empty() {
        "None".into()
    } else {
        cells
            .iter()
            .map(|cell| {
                format!(
                    "cell {} cpus {} {} MiB",
                    cell.id, cell.cpus, cell.memory_mib
                )
            })
            .collect::<Vec<_>>()
            .join("; ")
    }
}

fn enabled_label(value: bool) -> &'static str {
    if value {
        "Enabled"
    } else {
        "Disabled"
    }
}

fn chipset_label(chipset: Chipset) -> &'static str {
    match chipset {
        Chipset::I440fx => "i440FX",
        Chipset::Q35 => "Q35",
    }
}

fn firmware_label(firmware: FirmwareKind) -> &'static str {
    match firmware {
        FirmwareKind::Bios => "BIOS",
        FirmwareKind::Uefi => "UEFI",
        FirmwareKind::UefiSecureBoot => "UEFI with Secure Boot",
    }
}

fn boot_label(order: &[BootDevice]) -> String {
    order
        .iter()
        .map(|device| match device {
            BootDevice::Disk => "disk",
            BootDevice::Optical => "optical",
            BootDevice::Network => "network",
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn optional_kib(value: Option<u32>) -> String {
    match value {
        Some(kib) => format!("{kib} KiB"),
        None => "Default".into(),
    }
}

fn resolution_label(width: Option<u32>, height: Option<u32>) -> String {
    match (width, height) {
        (Some(width), Some(height)) => format!("{width}x{height}"),
        _ => "Guest default".into(),
    }
}

fn display_label(channel: DisplayChannel) -> &'static str {
    match channel {
        DisplayChannel::None => "None",
        DisplayChannel::Spice => "SPICE",
        DisplayChannel::Vnc => "VNC",
    }
}

fn bus_label(bus: StorageControllerKind) -> &'static str {
    match bus {
        StorageControllerKind::Ide => "ide",
        StorageControllerKind::Sata => "sata",
        StorageControllerKind::Scsi => "scsi",
        StorageControllerKind::Nvme => "NVMe (virtual)",
        StorageControllerKind::Virtio => "virtio",
    }
}

fn audio_label(audio: &AudioSettings) -> String {
    if audio.enabled {
        audio.backend.clone()
    } else {
        "None".into()
    }
}

fn interface_label(interface: &NetworkInterfaceSettings) -> String {
    let attachment = match interface.attachment {
        NetworkAttachment::Nat => "NAT",
        NetworkAttachment::Bridged => "bridged",
        NetworkAttachment::HostOnly => "host-only",
        NetworkAttachment::Isolated => "user-mode",
        NetworkAttachment::Macvtap => "macvtap",
    };
    let model = match interface.model {
        NetworkModel::Virtio => "virtio",
        NetworkModel::E1000 => "e1000",
        NetworkModel::Rtl8139 => "rtl8139",
    };
    let mac = if interface.mac_address.is_empty() {
        "auto MAC"
    } else {
        interface.mac_address.as_str()
    };
    if interface.source.is_empty() {
        format!("{attachment} {model} ({mac})")
    } else {
        format!("{attachment} {model} {} ({mac})", interface.source)
    }
}

fn usb_label(usb: UsbController) -> &'static str {
    match usb {
        UsbController::None => "None",
        UsbController::Usb2 => "USB 2",
        UsbController::Usb3 => "USB 3",
    }
}

fn usb_devices_label(devices: &[AssignedUsbDevice]) -> String {
    if devices.is_empty() {
        "None".into()
    } else {
        devices
            .iter()
            .map(AssignedUsbDevice::label)
            .collect::<Vec<_>>()
            .join("; ")
    }
}

fn watchdog_label(watchdog: &WatchdogSettings) -> String {
    if watchdog.model == "none" {
        "None".into()
    } else {
        format!("{} ({})", watchdog.model, watchdog.action)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::usb::AssignedUsbDevice;

    fn sample() -> VmSettings {
        VmSettings {
            id: VmId::new("11111111-1111-1111-1111-111111111111"),
            uuid: "11111111-1111-1111-1111-111111111111".into(),
            general: GeneralSettings {
                name: "demo".into(),
                description: String::new(),
            },
            system: SystemSettings {
                vcpus: 2,
                sockets: 1,
                cores: 2,
                threads: 1,
                host_passthrough: true,
                cpu_model: "host-passthrough".into(),
                cpu_pins: Vec::new(),
                numa_cells: Vec::new(),
                memory_mib: 1024,
                current_memory_mib: 1024,
                ballooning: true,
                chipset: Chipset::Q35,
                firmware: FirmwareKind::Bios,
                secure_boot_keys: SecureBootKeys::Unknown,
                enroll_secure_boot_keys: false,
                boot_order: vec![BootDevice::Disk, BootDevice::Optical],
                scsi_controller: false,
                sata_controller: true,
            },
            display: DisplaySettings {
                channel: DisplayChannel::Spice,
                video_adapter: "virtio".into(),
                ..DisplaySettings::default()
            },
            storage: StorageSettings {
                disks: vec![DiskSettings {
                    path: "/tmp/demo.qcow2".into(),
                    device: "disk".into(),
                    bus: StorageControllerKind::Virtio,
                    format: DiskFormat::Qcow2,
                    readonly: false,
                }],
                iso_path: String::new(),
                driver_iso_path: String::new(),
            },
            audio: AudioSettings {
                enabled: true,
                backend: "spice".into(),
            },
            network: NetworkSettings {
                interfaces: vec![NetworkInterfaceSettings {
                    attachment: NetworkAttachment::Isolated,
                    source: String::new(),
                    model: NetworkModel::Virtio,
                    mac_address: String::new(),
                }],
            },
            usb: UsbSettings {
                controller: UsbController::Usb3,
                devices: Vec::new(),
            },
            guest_integration: crate::guest::GuestIntegrationSettings::default(),
            advanced: AdvancedSettings {
                tpm: TpmSettings::default(),
                clock: "utc".into(),
                timers: ClockTimerSettings::default(),
                on_poweroff: "destroy".into(),
                on_reboot: "restart".into(),
                on_crash: "destroy".into(),
                input: InputSettings::default(),
                serial_ports: 0,
                parallel_ports: 0,
                watchdog: WatchdogSettings::default(),
                rng: false,
                guest_sleep: true,
            },
            unsupported: vec![UnsupportedSetting {
                section: "Display".into(),
                label: "GPU assignment".into(),
                value: "Emulated".into(),
                reason: "GPU assignment is reserved for a later phase".into(),
            }],
        }
    }

    #[test]
    fn validation_rejects_low_memory_and_bad_mac() {
        let mut settings = sample();
        settings.system.memory_mib = 128;
        settings.system.current_memory_mib = 128;
        assert!(matches!(settings.validate(), Err(Error::InvalidConfig(_))));
        settings = sample();
        settings.network.interfaces[0].mac_address = "not-a-mac".into();
        assert!(matches!(settings.validate(), Err(Error::InvalidConfig(_))));
    }

    #[test]
    fn review_lists_only_changed_fields() {
        let original = sample();
        let mut edited = original.clone();
        edited.system.memory_mib = 2048;
        edited.system.current_memory_mib = 2048;
        edited.general.description = "lab guest".into();
        let review = original.review_against(&edited);
        assert_eq!(review.changes.len(), 3);
        assert!(review
            .changes
            .iter()
            .any(|change| change.label == "Memory" && change.after.contains("2048")));
    }

    #[test]
    fn save_requires_confirmation_and_offline_state() {
        let original = sample();
        let mut edited = original.clone();
        edited.system.vcpus = 4;
        edited.system.cores = 4;
        let update = VmSettingsUpdate {
            original: original.clone(),
            edited,
            confirmed: false,
        };
        assert!(matches!(
            update.validate(),
            Err(Error::SettingsConfirmationRequired)
        ));
        assert!(VmSettings::require_offline(VmPowerState::Running).is_err());
        assert!(VmSettings::require_offline(VmPowerState::ShutOff).is_ok());
    }

    #[test]
    fn disk_volume_identity_cannot_change() {
        let original = sample();
        let mut edited = original.clone();
        edited.storage.disks[0].path = "/tmp/other.qcow2".into();
        let update = VmSettingsUpdate {
            original,
            edited,
            confirmed: true,
        };
        assert!(matches!(update.validate(), Err(Error::InvalidConfig(_))));
    }

    #[test]
    fn usb_and_tpm_incompatibilities_are_rejected() {
        let mut settings = sample();
        settings.usb.controller = UsbController::None;
        settings.usb.devices = vec![AssignedUsbDevice {
            vendor_id: "0x04d9".into(),
            product_id: "0xa2d0".into(),
            bus: "3".into(),
            device: "4".into(),
            manufacturer: "E-Signal".into(),
            product: "Mouse".into(),
        }];
        assert!(matches!(settings.validate(), Err(Error::InvalidConfig(_))));

        let mut settings = sample();
        settings.system.chipset = Chipset::I440fx;
        settings.system.firmware = FirmwareKind::UefiSecureBoot;
        assert!(matches!(settings.validate(), Err(Error::InvalidConfig(_))));

        let mut settings = sample();
        settings.advanced.tpm = TpmSettings::emulator_v2(Chipset::Q35);
        settings.system.firmware = FirmwareKind::Bios;
        assert!(matches!(settings.validate(), Err(Error::InvalidConfig(_))));
    }

    #[test]
    fn hardware_round_trip_fields_validate() {
        let mut settings = sample();
        settings.system.host_passthrough = false;
        settings.system.cpu_model = "host-model".into();
        settings.system.cpu_pins = vec![CpuPin {
            vcpu: 0,
            cpuset: "0-1".into(),
        }];
        settings.system.numa_cells = vec![NumaCell {
            id: 0,
            cpus: "0-1".into(),
            memory_mib: 1024,
        }];
        settings.advanced.rng = true;
        settings.advanced.serial_ports = 1;
        settings.advanced.watchdog.model = "i6300esb".into();
        settings.validate().unwrap();
    }

    #[test]
    fn tpm_storage_path_cannot_be_rewritten() {
        let mut original = sample();
        original.advanced.tpm = TpmSettings {
            enabled: true,
            version: "2.0".into(),
            model: "tpm-crb".into(),
            backend: "emulator".into(),
            source_path: "/var/lib/libvirt/swtpm/demo".into(),
        };
        original.system.firmware = FirmwareKind::Uefi;
        let mut edited = original.clone();
        edited.advanced.tpm.source_path = "/tmp/other-tpm".into();
        let update = VmSettingsUpdate {
            original,
            edited,
            confirmed: true,
        };
        assert!(matches!(update.validate(), Err(Error::InvalidConfig(_))));
    }
}
