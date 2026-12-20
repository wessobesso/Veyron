use veyron_core::guest::{
    GuestIntegrationSettings, SharedFolderAccess, SharedFolderMapping, SharedFolderTransport,
};
use veyron_core::hardware::{
    parse_cpu_pins, parse_numa_cells, ClockTimerSettings, HostHardwareCapabilities, TpmSettings,
};
use veyron_core::usb::{AssignedUsbDevice, HostUsbDevice};
use veyron_core::vm::config::{
    BootDevice, Chipset, DisplayChannel, FirmwareKind, NetworkAttachment, NetworkModel,
    StorageControllerKind, UsbController,
};
use veyron_core::vm::settings::{NetworkInterfaceSettings, VmSettings};
use veyron_core::vm::VmPowerState;

#[derive(Debug, Clone)]
pub struct SettingsDraft {
    pub original: VmSettings,
    pub name: String,
    pub description: String,
    pub vcpus: i32,
    pub sockets: i32,
    pub cores: i32,
    pub threads: i32,
    pub host_passthrough: bool,
    pub cpu_model_index: i32,
    pub cpu_pinning: String,
    pub numa_config: String,
    pub memory_mib: i32,
    pub current_memory_mib: i32,
    pub ballooning: bool,
    pub scsi_controller: bool,
    pub sata_controller: bool,
    pub chipset_index: i32,
    pub firmware_index: i32,
    pub boot1_index: i32,
    pub boot2_index: i32,
    pub display_index: i32,
    pub video_index: i32,
    pub disk_bus_index: i32,
    pub iso_path: String,
    pub audio_enabled: bool,
    pub audio_index: i32,
    pub network_attachment_index: i32,
    pub network_model_index: i32,
    pub network_source: String,
    pub network_mac: String,
    pub usb_index: i32,
    pub assigned_usb: Vec<AssignedUsbDevice>,
    pub shared_folders: Vec<SharedFolderMapping>,
    pub clipboard_enabled: bool,
    pub guest_agent_channel: bool,
    pub spice_agent_channel: bool,
    pub time_sync: bool,
    pub new_folder_path: String,
    pub new_folder_tag: String,
    pub folder_access_index: i32,
    pub folder_transport_index: i32,
    pub selected_shared_folder: i32,
    pub tpm_enabled: bool,
    pub tpm_model_index: i32,
    pub clock_index: i32,
    pub rtc_index: i32,
    pub pit_index: i32,
    pub hpet_present: bool,
    pub pointing_index: i32,
    pub serial_ports: i32,
    pub parallel_ports: i32,
    pub watchdog_index: i32,
    pub watchdog_action_index: i32,
    pub rng_enabled: bool,
    pub on_poweroff: String,
    pub on_reboot: String,
    pub on_crash: String,
    pub confirmed: bool,
    pub editable: bool,
}

impl SettingsDraft {
    pub fn from_settings(settings: VmSettings, state: VmPowerState) -> Self {
        let video_index = match settings.display.video_adapter.as_str() {
            "vga" => 1,
            "qxl" => 2,
            "vmvga" => 3,
            _ => 0,
        };
        let disk_bus_index = settings
            .storage
            .disks
            .first()
            .map(|disk| bus_index(disk.bus))
            .unwrap_or(0);
        let interface = settings.network.interfaces.first();
        Self {
            name: settings.general.name.clone(),
            description: settings.general.description.clone(),
            vcpus: settings.system.vcpus as i32,
            sockets: i32::from(settings.system.sockets),
            cores: i32::from(settings.system.cores),
            threads: i32::from(settings.system.threads),
            host_passthrough: settings.system.host_passthrough,
            cpu_model_index: cpu_model_index(&settings.system.cpu_model),
            cpu_pinning: veyron_core::hardware::format_cpu_pins(&settings.system.cpu_pins),
            numa_config: veyron_core::hardware::format_numa_cells(&settings.system.numa_cells),
            memory_mib: settings.system.memory_mib as i32,
            current_memory_mib: settings.system.current_memory_mib as i32,
            ballooning: settings.system.ballooning,
            scsi_controller: settings.system.scsi_controller,
            sata_controller: settings.system.sata_controller,
            chipset_index: match settings.system.chipset {
                Chipset::Q35 => 0,
                Chipset::I440fx => 1,
            },
            firmware_index: match settings.system.firmware {
                FirmwareKind::Bios => 0,
                FirmwareKind::Uefi => 1,
                FirmwareKind::UefiSecureBoot => 2,
            },
            boot1_index: boot_index(settings.system.boot_order.first().copied()),
            boot2_index: boot2_index(settings.system.boot_order.get(1).copied()),
            display_index: match settings.display.channel {
                DisplayChannel::Spice => 0,
                DisplayChannel::Vnc => 1,
                DisplayChannel::None => 2,
            },
            video_index,
            disk_bus_index,
            iso_path: settings.storage.iso_path.clone(),
            audio_enabled: settings.audio.enabled,
            audio_index: if settings.audio.backend == "none" {
                1
            } else {
                0
            },
            network_attachment_index: interface
                .map(|item| attachment_index(item.attachment))
                .unwrap_or(0),
            network_model_index: interface.map(|item| model_index(item.model)).unwrap_or(0),
            network_source: interface
                .map(|item| item.source.clone())
                .unwrap_or_default(),
            network_mac: interface
                .map(|item| item.mac_address.clone())
                .unwrap_or_default(),
            usb_index: match settings.usb.controller {
                UsbController::None => 0,
                UsbController::Usb2 => 1,
                UsbController::Usb3 => 2,
            },
            assigned_usb: settings.usb.devices.clone(),
            shared_folders: settings.guest_integration.shared_folders.clone(),
            clipboard_enabled: settings.guest_integration.clipboard_enabled,
            guest_agent_channel: settings.guest_integration.guest_agent_channel,
            spice_agent_channel: settings.guest_integration.spice_agent_channel,
            time_sync: settings.guest_integration.time_sync,
            new_folder_path: String::new(),
            new_folder_tag: "share".into(),
            folder_access_index: 0,
            folder_transport_index: 0,
            selected_shared_folder: -1,
            tpm_enabled: settings.advanced.tpm.enabled,
            tpm_model_index: if settings.advanced.tpm.model == "tpm-tis" {
                1
            } else {
                0
            },
            clock_index: clock_index(&settings.advanced.clock),
            rtc_index: timer_index(&settings.advanced.timers.rtc_tickpolicy),
            pit_index: timer_index(&settings.advanced.timers.pit_tickpolicy),
            hpet_present: settings.advanced.timers.hpet_present,
            pointing_index: pointing_index(&settings.advanced.input.pointing_device),
            serial_ports: settings.advanced.serial_ports as i32,
            parallel_ports: settings.advanced.parallel_ports as i32,
            watchdog_index: watchdog_index(&settings.advanced.watchdog.model),
            watchdog_action_index: watchdog_action_index(&settings.advanced.watchdog.action),
            rng_enabled: settings.advanced.rng,
            on_poweroff: settings.advanced.on_poweroff.clone(),
            on_reboot: settings.advanced.on_reboot.clone(),
            on_crash: settings.advanced.on_crash.clone(),
            confirmed: false,
            editable: VmSettings::editable_when(state),
            original: settings,
        }
    }

    pub fn to_settings(&self) -> Result<VmSettings, String> {
        let mut settings = self.original.clone();
        settings.general.name = self.name.trim().to_string();
        settings.general.description = self.description.trim().to_string();
        settings.system.vcpus = self.vcpus.max(1) as u32;
        settings.system.sockets = self.sockets.max(1) as u16;
        settings.system.threads = self.threads.max(1) as u16;
        let denom = u32::from(settings.system.sockets) * u32::from(settings.system.threads);
        settings.system.cores = if denom > 0 && settings.system.vcpus % denom == 0 {
            (settings.system.vcpus / denom) as u16
        } else {
            self.cores.max(1) as u16
        };
        settings.system.host_passthrough = self.host_passthrough;
        settings.system.cpu_model = if self.host_passthrough {
            "host-passthrough".into()
        } else {
            cpu_model_from_index(self.cpu_model_index, &self.original.system.cpu_model)
        };
        settings.system.cpu_pins =
            parse_cpu_pins(&self.cpu_pinning).map_err(|error| error.to_string())?;
        settings.system.numa_cells =
            parse_numa_cells(&self.numa_config).map_err(|error| error.to_string())?;
        settings.system.memory_mib = self.memory_mib.max(0) as u32;
        settings.system.ballooning = self.ballooning;
        settings.system.current_memory_mib = if self.ballooning {
            self.current_memory_mib.max(0) as u32
        } else {
            settings.system.memory_mib
        };
        settings.system.scsi_controller = self.scsi_controller;
        settings.system.sata_controller = self.sata_controller;
        settings.system.chipset = if self.chipset_index == 1 {
            Chipset::I440fx
        } else {
            Chipset::Q35
        };
        settings.system.firmware = match self.firmware_index {
            1 => FirmwareKind::Uefi,
            2 => FirmwareKind::UefiSecureBoot,
            _ => FirmwareKind::Bios,
        };
        settings.system.boot_order = boot_order_from_draft(
            self.boot1_index,
            self.boot2_index,
            &self.original.system.boot_order,
        );
        settings.display.channel = match self.display_index {
            1 => DisplayChannel::Vnc,
            2 => DisplayChannel::None,
            _ => DisplayChannel::Spice,
        };
        settings.display.video_adapter =
            video_adapter_from_index(self.video_index, &self.original.display.video_adapter);
        if let Some(disk) = settings.storage.disks.first_mut() {
            disk.bus = bus_from_index(self.disk_bus_index);
        }
        settings.storage.iso_path = self.iso_path.trim().to_string();
        settings.audio.enabled = self.audio_enabled;
        settings.audio.backend = audio_backend_from_draft(
            self.audio_enabled,
            self.audio_index,
            &self.original.audio.backend,
        );
        let interface = NetworkInterfaceSettings {
            attachment: attachment_from_index(self.network_attachment_index),
            source: self.network_source.trim().to_string(),
            model: model_from_index(self.network_model_index),
            mac_address: self.network_mac.trim().to_string(),
        };
        if settings.network.interfaces.is_empty() {
            let unchanged = interface.attachment == NetworkAttachment::Isolated
                && interface.source.is_empty()
                && interface.model == NetworkModel::Virtio
                && interface.mac_address.is_empty();
            if !unchanged {
                settings.network.interfaces.push(interface);
            }
        } else {
            settings.network.interfaces[0] = interface;
        }
        settings.usb.controller = match self.usb_index {
            0 => UsbController::None,
            1 => UsbController::Usb2,
            _ => UsbController::Usb3,
        };
        settings.usb.devices = self.assigned_usb.clone();
        settings.guest_integration = GuestIntegrationSettings {
            shared_folders: self.shared_folders.clone(),
            clipboard_enabled: self.clipboard_enabled,
            guest_agent_channel: self.guest_agent_channel,
            spice_agent_channel: self.spice_agent_channel,
            time_sync: self.time_sync,
        };
        settings.advanced.tpm = tpm_from_draft(self);
        settings.advanced.clock = clock_from_index(self.clock_index);
        settings.advanced.timers = ClockTimerSettings {
            rtc_tickpolicy: timer_from_index(self.rtc_index),
            pit_tickpolicy: timer_from_index(self.pit_index),
            hpet_present: self.hpet_present,
        };
        settings.advanced.on_poweroff = self.on_poweroff.trim().to_string();
        settings.advanced.on_reboot = self.on_reboot.trim().to_string();
        settings.advanced.on_crash = self.on_crash.trim().to_string();
        settings.advanced.input.pointing_device = pointing_from_index(
            self.pointing_index,
            &self.original.advanced.input.pointing_device,
        );
        settings.advanced.serial_ports = self.serial_ports.max(0) as u32;
        settings.advanced.parallel_ports = self.parallel_ports.max(0) as u32;
        settings.advanced.watchdog.model =
            watchdog_from_index(self.watchdog_index, &self.original.advanced.watchdog.model);
        settings.advanced.watchdog.action = watchdog_action_from_index(
            self.watchdog_action_index,
            &self.original.advanced.watchdog.action,
        );
        settings.advanced.rng = self.rng_enabled;
        Ok(settings)
    }

    pub fn attach_usb(&mut self, device: &HostUsbDevice) -> Result<(), String> {
        veyron_core::usb::require_usb_passthrough_safe(device)
            .map_err(|error| error.to_string())?;
        let assigned = AssignedUsbDevice::from_host(device);
        if self
            .assigned_usb
            .iter()
            .any(|item| item.identity().matches(&assigned.identity()))
        {
            return Err("that USB device is already assigned to this virtual machine".into());
        }
        self.assigned_usb.push(assigned);
        Ok(())
    }

    pub fn detach_usb(&mut self, index: usize) -> Result<(), String> {
        if index >= self.assigned_usb.len() {
            return Err("select an assigned USB device to detach".into());
        }
        self.assigned_usb.remove(index);
        Ok(())
    }

    pub fn add_shared_folder(&mut self) -> Result<(), String> {
        let folder = SharedFolderMapping {
            id: veyron_core::guest::next_shared_folder_id(&self.shared_folders),
            host_path: self.new_folder_path.trim().to_string(),
            mount_tag: self.new_folder_tag.trim().to_string(),
            access: SharedFolderAccess::from_index(self.folder_access_index),
            transport: SharedFolderTransport::from_index(self.folder_transport_index),
            enabled: true,
        };
        let mut proposed = self.to_settings()?;
        proposed
            .guest_integration
            .shared_folders
            .push(folder.clone());
        proposed
            .guest_integration
            .validate(proposed.display.channel == DisplayChannel::Spice)
            .map_err(|error| error.to_string())?;
        self.shared_folders.push(folder);
        self.selected_shared_folder = self.shared_folders.len() as i32 - 1;
        Ok(())
    }

    pub fn remove_shared_folder(&mut self, index: usize) -> Result<(), String> {
        if index >= self.shared_folders.len() {
            return Err("select a shared folder to remove".into());
        }
        self.shared_folders.remove(index);
        self.selected_shared_folder = if self.shared_folders.is_empty() {
            -1
        } else {
            0
        };
        Ok(())
    }

    pub fn shared_folder_entries(&self) -> Vec<(String, String)> {
        self.shared_folders
            .iter()
            .map(|folder| (folder.label(), folder.transport.guest_requirement().into()))
            .collect()
    }

    pub fn assigned_usb_entries(&self) -> Vec<(String, String)> {
        self.assigned_usb
            .iter()
            .map(|device| (device.label(), "assigned".into()))
            .collect()
    }

    pub fn disk_entries(&self) -> Vec<(String, String)> {
        self.original
            .storage
            .disks
            .iter()
            .enumerate()
            .map(|(index, disk)| {
                (
                    format!("Disk {}", index + 1),
                    format!("{} ({:?}, {})", disk.path, disk.format, bus_label(disk.bus)),
                )
            })
            .collect()
    }

    pub fn unsupported_entries(&self) -> Vec<(String, String)> {
        self.original
            .unsupported
            .iter()
            .map(|item| {
                (
                    format!("{} · {}", item.section, item.label),
                    format!("{} — {}", item.value, item.reason),
                )
            })
            .collect()
    }

    pub fn tpm_status(&self) -> String {
        let tpm = &self.original.advanced.tpm;
        if !self.tpm_enabled {
            return "TPM is disabled. Existing TPM state is left untouched.".into();
        }
        format!(
            "TPM {} {} backend {}. {}",
            tpm_model_from_index(self.tpm_model_index),
            if tpm.version.trim().is_empty() {
                "2.0"
            } else {
                tpm.version.as_str()
            },
            if tpm.backend.trim().is_empty() {
                "emulator"
            } else {
                tpm.backend.as_str()
            },
            if tpm.source_path.trim().is_empty() {
                "State is created by libvirt on first use and is never reset by Veyron.".into()
            } else {
                format!("Storage {} is preserved.", tpm.source_path)
            }
        )
    }
}

pub fn host_usb_entries(devices: &[HostUsbDevice]) -> Vec<(String, String)> {
    devices
        .iter()
        .map(|device| {
            (
                device.label(),
                format!(
                    "{} · {} · {} · {}",
                    device.connection_label(),
                    device.safety.label(),
                    device.vendor_id,
                    device.product_id
                ),
            )
        })
        .collect()
}

pub fn firmware_status(
    firmware_index: i32,
    capabilities: Option<&HostHardwareCapabilities>,
) -> String {
    let firmware = match firmware_index {
        1 => FirmwareKind::Uefi,
        2 => FirmwareKind::UefiSecureBoot,
        _ => FirmwareKind::Bios,
    };
    match capabilities {
        Some(capabilities) => capabilities.firmware_status(firmware),
        None => match firmware {
            FirmwareKind::Bios => "BIOS firmware does not use OVMF variable files.".into(),
            FirmwareKind::Uefi => "UEFI firmware status is discovered from the host.".into(),
            FirmwareKind::UefiSecureBoot => {
                "Secure Boot firmware status is discovered from the host.".into()
            }
        },
    }
}

pub fn hardware_notes(capabilities: Option<&HostHardwareCapabilities>) -> String {
    match capabilities {
        Some(capabilities) => {
            let pinning = if capabilities.cpu_pinning_supported {
                "CPU pinning is available"
            } else {
                "CPU pinning is unsupported on this host"
            };
            let numa = if capabilities.numa_supported {
                "NUMA configuration is available"
            } else {
                "NUMA topology was not detected on this host"
            };
            let tpm = if capabilities.tpm_emulator_supported {
                "emulator TPM is available"
            } else {
                "swtpm was not found"
            };
            format!(
                "{pinning}. {numa}. Host CPUs: {}. {tpm}.",
                capabilities.host_cpus
            )
        }
        None => "Host hardware capabilities have not been discovered yet.".into(),
    }
}

fn tpm_from_draft(draft: &SettingsDraft) -> TpmSettings {
    if !draft.tpm_enabled {
        let mut tpm = draft.original.advanced.tpm.clone();
        tpm.enabled = false;
        return tpm;
    }
    let mut tpm = if draft.original.advanced.tpm.enabled {
        draft.original.advanced.tpm.clone()
    } else {
        TpmSettings::emulator_v2(if draft.chipset_index == 1 {
            Chipset::I440fx
        } else {
            Chipset::Q35
        })
    };
    tpm.enabled = true;
    if tpm.backend != "passthrough" {
        tpm.backend = "emulator".into();
        tpm.version = "2.0".into();
        tpm.model = tpm_model_from_index(draft.tpm_model_index).into();
    }
    tpm
}

fn cpu_model_index(model: &str) -> i32 {
    match model {
        "host-model" => 1,
        "qemu64" => 2,
        "kvm64" => 3,
        "max" => 4,
        _ => 0,
    }
}

fn cpu_model_from_index(index: i32, original: &str) -> String {
    match index {
        1 => "host-model".into(),
        2 => "qemu64".into(),
        3 => "kvm64".into(),
        4 => "max".into(),
        _ if !matches!(
            original,
            "host-passthrough" | "host-model" | "qemu64" | "kvm64" | "max" | ""
        ) =>
        {
            original.into()
        }
        _ => "host-model".into(),
    }
}

fn tpm_model_from_index(index: i32) -> &'static str {
    if index == 1 {
        "tpm-tis"
    } else {
        "tpm-crb"
    }
}

fn timer_index(value: &str) -> i32 {
    match value {
        "delay" => 1,
        "merge" => 2,
        "discard" => 3,
        _ => 0,
    }
}

fn timer_from_index(index: i32) -> String {
    match index {
        1 => "delay".into(),
        2 => "merge".into(),
        3 => "discard".into(),
        _ => "catchup".into(),
    }
}

fn pointing_index(value: &str) -> i32 {
    match value {
        "usb-tablet" => 1,
        "virtio-tablet" => 2,
        "ps2" => 3,
        _ => 0,
    }
}

fn pointing_from_index(index: i32, original: &str) -> String {
    match index {
        1 => "usb-tablet".into(),
        2 => "virtio-tablet".into(),
        3 => "ps2".into(),
        _ if !matches!(original, "none" | "usb-tablet" | "virtio-tablet" | "ps2") => {
            original.into()
        }
        _ => "none".into(),
    }
}

fn watchdog_index(value: &str) -> i32 {
    match value {
        "i6300esb" => 1,
        "ib700" => 2,
        "itco" => 3,
        _ => 0,
    }
}

fn watchdog_from_index(index: i32, original: &str) -> String {
    match index {
        1 => "i6300esb".into(),
        2 => "ib700".into(),
        3 => "itco".into(),
        _ if !matches!(original, "none" | "i6300esb" | "ib700" | "itco") => original.into(),
        _ => "none".into(),
    }
}

fn watchdog_action_index(value: &str) -> i32 {
    match value {
        "shutdown" => 1,
        "poweroff" => 2,
        "pause" => 3,
        "none" => 4,
        _ => 0,
    }
}

fn watchdog_action_from_index(index: i32, original: &str) -> String {
    match index {
        1 => "shutdown".into(),
        2 => "poweroff".into(),
        3 => "pause".into(),
        4 => "none".into(),
        _ if !matches!(
            original,
            "reset" | "shutdown" | "poweroff" | "pause" | "none"
        ) =>
        {
            original.into()
        }
        _ => "reset".into(),
    }
}

fn boot_index(device: Option<BootDevice>) -> i32 {
    match device {
        Some(BootDevice::Optical) => 1,
        Some(BootDevice::Network) => 2,
        _ => 0,
    }
}

fn boot2_index(device: Option<BootDevice>) -> i32 {
    match device {
        Some(BootDevice::Disk) => 1,
        Some(BootDevice::Optical) => 2,
        Some(BootDevice::Network) => 3,
        None => 0,
    }
}

fn boot_device(index: i32) -> BootDevice {
    match index {
        1 => BootDevice::Optical,
        2 => BootDevice::Network,
        _ => BootDevice::Disk,
    }
}

fn boot2_device(index: i32) -> Option<BootDevice> {
    match index {
        1 => Some(BootDevice::Disk),
        2 => Some(BootDevice::Optical),
        3 => Some(BootDevice::Network),
        _ => None,
    }
}

fn boot_order_from_draft(boot1: i32, boot2: i32, original: &[BootDevice]) -> Vec<BootDevice> {
    let mut order = vec![boot_device(boot1)];
    if let Some(device) = boot2_device(boot2) {
        order.push(device);
    }
    if original.len() > 2
        && original.first().copied() == Some(boot_device(boot1))
        && original.get(1).copied() == boot2_device(boot2)
    {
        order.extend(original.iter().skip(2).copied());
    }
    order
}

fn video_adapter_from_index(index: i32, original: &str) -> String {
    match index {
        1 => "vga".into(),
        2 => "qxl".into(),
        3 => "vmvga".into(),
        _ if !matches!(original, "virtio" | "vga" | "qxl" | "vmvga") => original.into(),
        _ => "virtio".into(),
    }
}

fn audio_backend_from_draft(enabled: bool, index: i32, original: &str) -> String {
    if !enabled || index == 1 {
        "none".into()
    } else if original != "spice" && original != "none" && index == 0 {
        original.into()
    } else {
        "spice".into()
    }
}

fn clock_index(value: &str) -> i32 {
    match value {
        "localtime" => 1,
        "timezone" => 2,
        "variable" => 3,
        _ => 0,
    }
}

fn clock_from_index(index: i32) -> String {
    match index {
        1 => "localtime".into(),
        2 => "timezone".into(),
        3 => "variable".into(),
        _ => "utc".into(),
    }
}

fn bus_index(bus: StorageControllerKind) -> i32 {
    match bus {
        StorageControllerKind::Virtio => 0,
        StorageControllerKind::Sata => 1,
        StorageControllerKind::Scsi => 2,
        StorageControllerKind::Ide => 3,
        StorageControllerKind::Nvme => 4,
    }
}

fn bus_from_index(index: i32) -> StorageControllerKind {
    match index {
        1 => StorageControllerKind::Sata,
        2 => StorageControllerKind::Scsi,
        3 => StorageControllerKind::Ide,
        4 => StorageControllerKind::Nvme,
        _ => StorageControllerKind::Virtio,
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

fn attachment_index(attachment: NetworkAttachment) -> i32 {
    match attachment {
        NetworkAttachment::Isolated => 0,
        NetworkAttachment::Nat => 1,
        NetworkAttachment::Bridged | NetworkAttachment::Macvtap => 2,
        NetworkAttachment::HostOnly => 3,
    }
}

fn attachment_from_index(index: i32) -> NetworkAttachment {
    match index {
        1 => NetworkAttachment::Nat,
        2 => NetworkAttachment::Bridged,
        3 => NetworkAttachment::HostOnly,
        _ => NetworkAttachment::Isolated,
    }
}

fn model_index(model: NetworkModel) -> i32 {
    match model {
        NetworkModel::Virtio => 0,
        NetworkModel::E1000 => 1,
        NetworkModel::Rtl8139 => 2,
    }
}

fn model_from_index(index: i32) -> NetworkModel {
    match index {
        1 => NetworkModel::E1000,
        2 => NetworkModel::Rtl8139,
        _ => NetworkModel::Virtio,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use veyron_core::hardware::{InputSettings, TpmSettings, WatchdogSettings};
    use veyron_core::ids::VmId;
    use veyron_core::vm::settings::{
        AdvancedSettings, AudioSettings, DiskSettings, DisplaySettings, GeneralSettings,
        NetworkSettings, StorageSettings, SystemSettings, UsbSettings,
    };
    use veyron_core::vm::DiskFormat;

    fn sample() -> VmSettings {
        VmSettings {
            id: VmId::new("vm-1"),
            uuid: "vm-1".into(),
            general: GeneralSettings {
                name: "demo".into(),
                description: "lab".into(),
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
            guest_integration: veyron_core::guest::GuestIntegrationSettings::default(),
            advanced: AdvancedSettings {
                tpm: TpmSettings::default(),
                clock: "utc".into(),
                timers: ClockTimerSettings::default(),
                on_poweroff: "destroy".into(),
                on_reboot: "restart".into(),
                on_crash: "destroy".into(),
                input: InputSettings {
                    pointing_device: "none".into(),
                },
                serial_ports: 0,
                parallel_ports: 0,
                watchdog: WatchdogSettings::default(),
                rng: false,
            },
            unsupported: Vec::new(),
        }
    }

    #[test]
    fn draft_round_trip_preserves_identity_and_disk_path() {
        let draft = SettingsDraft::from_settings(sample(), VmPowerState::ShutOff);
        let edited = draft.to_settings().unwrap();
        assert_eq!(edited.general.name, "demo");
        assert_eq!(edited.storage.disks[0].path, "/tmp/demo.qcow2");
        assert_eq!(edited.system.boot_order, sample().system.boot_order);
        assert_eq!(edited.display.video_adapter, "virtio");
        assert!(draft.editable);
        let running = SettingsDraft::from_settings(sample(), VmPowerState::Running);
        assert!(!running.editable);
    }

    #[test]
    fn draft_preserves_single_boot_device_and_unknown_video() {
        let mut settings = sample();
        settings.system.boot_order = vec![BootDevice::Disk];
        settings.display.video_adapter = "cirrus".into();
        settings.advanced.clock = "timezone".into();
        let draft = SettingsDraft::from_settings(settings.clone(), VmPowerState::ShutOff);
        let edited = draft.to_settings().unwrap();
        assert_eq!(edited.system.boot_order, vec![BootDevice::Disk]);
        assert_eq!(edited.display.video_adapter, "cirrus");
        assert_eq!(edited.advanced.clock, "timezone");
        assert_eq!(draft.original.review_against(&edited).changes.len(), 0);
    }

    #[test]
    fn usb_attach_and_detach_stay_on_the_draft() {
        let mut draft = SettingsDraft::from_settings(sample(), VmPowerState::ShutOff);
        let device = HostUsbDevice {
            name: "usb_3_4".into(),
            vendor_id: "0x04d9".into(),
            product_id: "0xa2d0".into(),
            manufacturer: "E-Signal/A-One".into(),
            product: "USB Gaming Mouse".into(),
            bus: "3".into(),
            device: "4".into(),
            connected: true,
            safety: veyron_core::usb::UsbSafety::Safe,
        };
        draft.attach_usb(&device).unwrap();
        assert_eq!(draft.assigned_usb.len(), 1);
        assert!(draft.attach_usb(&device).is_err());
        draft.detach_usb(0).unwrap();
        assert!(draft.assigned_usb.is_empty());
    }

    #[test]
    fn shared_folder_is_validated_and_shown_in_review() {
        let path = std::env::temp_dir().join(format!(
            "veyron-settings-share-{}-{}",
            std::process::id(),
            std::thread::current().name().unwrap_or("test")
        ));
        std::fs::create_dir_all(&path).unwrap();
        let mut draft = SettingsDraft::from_settings(sample(), VmPowerState::ShutOff);
        draft.new_folder_path = path.display().to_string();
        draft.new_folder_tag = "docs".into();
        draft.add_shared_folder().unwrap();

        let edited = draft.to_settings().unwrap();
        let review = draft.original.review_against(&edited);
        assert!(review.changes.iter().any(|change| {
            change.after.contains(&path.display().to_string())
                && change.after.contains("docs")
                && change.after.contains("read-only")
        }));

        draft.new_folder_tag = "../invalid".into();
        assert!(draft.add_shared_folder().is_err());
        std::fs::remove_dir_all(path).unwrap();
    }
}
