use veyron_core::error::{Error, Result};
use veyron_core::hardware::{
    ClockTimerSettings, CpuPin, InputSettings, NumaCell, TpmSettings, WatchdogSettings,
};
use veyron_core::ids::VmId;
use veyron_core::secure_boot::SecureBootKeys;
use veyron_core::usb::{display_usb_id, AssignedUsbDevice};
use veyron_core::vm::config::{
    BootDevice, Chipset, DisplayChannel, FirmwareKind, NetworkAttachment, NetworkModel,
    StorageControllerKind, UsbController,
};
use veyron_core::vm::settings::{
    AdvancedSettings, AudioSettings, DiskSettings, DisplaySettings, GeneralSettings,
    NetworkInterfaceSettings, NetworkSettings, StorageSettings, SystemSettings, UnsupportedSetting,
    UsbSettings, VmSettings,
};

use crate::domain_xml::{driver_drive_xml, escape, DRIVER_DRIVE};
use crate::firmware::{existing_nvram_path, FirmwareFiles};
use crate::host_fit::unescape;
use crate::storage_xml::next_target;
use crate::usb::parse_assigned_usb;
use crate::xml::ParsedDomain;
use crate::xml::{audio_enabled, sound_model};

/// Parse typed settings from inactive domain XML.
pub fn parse_settings(xml: &str, id: VmId) -> Result<VmSettings> {
    require_domain_xml(xml)?;
    let parsed = ParsedDomain::parse(xml);
    let audio_present = audio_enabled(&parsed.audio);
    let uuid = if parsed.uuid.is_empty() {
        id.as_str().to_string()
    } else {
        parsed.uuid.clone()
    };
    let vcpus = parsed.vcpus.max(1);
    let (sockets, cores, threads) = parse_topology(xml, vcpus);
    let disks = parsed
        .disks
        .iter()
        .filter(|disk| disk.device != "cdrom")
        .map(|disk| DiskSettings {
            path: disk.path.clone(),
            device: disk.device.clone(),
            bus: controller_from_bus(&disk.bus),
            format: disk.format,
            readonly: disk.readonly,
        })
        .collect::<Vec<_>>();
    let disc = |for_drivers| {
        elements(xml, "disk")
            .into_iter()
            .filter(|disk| attr_of(disk, "device").as_deref() == Some("cdrom"))
            .filter(|disk| is_driver_drive(disk) == for_drivers)
            .find_map(disc_in)
            .unwrap_or_default()
    };
    let (iso_path, driver_iso_path) = (disc(false), disc(true));

    Ok(VmSettings {
        id,
        uuid,
        general: GeneralSettings {
            name: parsed.name.clone(),
            description: parsed.description.clone(),
        },
        system: SystemSettings {
            vcpus,
            sockets,
            cores,
            threads,
            host_passthrough: xml.contains("mode='host-passthrough'")
                || xml.contains("mode=\"host-passthrough\""),
            cpu_model: parse_cpu_model(xml),
            cpu_pins: parse_cpu_pins(xml),
            numa_cells: parse_numa_cells(xml),
            memory_mib: parsed.memory_mib.max(1),
            current_memory_mib: parse_current_memory_mib(xml, parsed.memory_mib.max(1)),
            ballooning: parse_ballooning(xml),
            chipset: parsed.chipset,
            firmware: parsed.firmware,
            secure_boot_keys: SecureBootKeys::Unknown,
            enroll_secure_boot_keys: false,
            boot_order: parse_boot_order(xml),
            scsi_controller: has_controller(xml, "scsi"),
            sata_controller: has_controller(xml, "sata"),
        },
        display: parse_display_settings(xml, parsed.display, &parsed.video),
        storage: StorageSettings {
            disks,
            iso_path,
            driver_iso_path,
        },
        audio: AudioSettings {
            enabled: audio_present,
            backend: if !audio_present {
                default_audio_backend(parsed.display)
            } else {
                parsed.audio.clone()
            },
        },
        network: NetworkSettings {
            interfaces: parse_interfaces(xml),
        },
        usb: UsbSettings {
            controller: parsed.usb,
            devices: parse_assigned_usb(xml),
        },
        guest_integration: crate::guest_xml::parse_guest_integration(xml),
        advanced: AdvancedSettings {
            tpm: parse_tpm(xml),
            clock: parse_clock(xml),
            timers: parse_timers(xml),
            on_poweroff: child_text(xml, "on_poweroff").unwrap_or_else(|| "destroy".into()),
            on_reboot: child_text(xml, "on_reboot").unwrap_or_else(|| "restart".into()),
            on_crash: child_text(xml, "on_crash").unwrap_or_else(|| "destroy".into()),
            input: parse_input(xml),
            serial_ports: count_devices(xml, "serial"),
            parallel_ports: count_devices(xml, "parallel"),
            watchdog: parse_watchdog(xml),
            rng: first_element(xml, "rng").is_some(),
            guest_sleep: guest_sleep(xml),
        },
        unsupported: unsupported_settings(xml, &parsed),
    })
}

/// Apply supported settings onto the original XML without regenerating it.
pub fn apply_settings(
    original_xml: &str,
    original: &VmSettings,
    edited: &VmSettings,
    firmware: Option<&FirmwareFiles>,
    nvram_path: Option<&str>,
    session: bool,
) -> Result<String> {
    require_domain_xml(original_xml)?;
    let mut xml = original_xml.to_string();
    if original.general.name != edited.general.name {
        xml = set_child_text(&xml, "name", &edited.general.name)?;
    }
    if original.general.description != edited.general.description {
        xml = set_optional_child_text(&xml, "description", edited.general.description.trim())?;
    }
    if original.system.memory_mib != edited.system.memory_mib {
        xml = set_memory_element(&xml, "memory", u64::from(edited.system.memory_mib) * 1024)?;
    }
    if original.system.current_memory_mib != edited.system.current_memory_mib {
        if first_element(&xml, "currentMemory").is_some() {
            xml = set_memory_element(
                &xml,
                "currentMemory",
                u64::from(edited.system.current_memory_mib) * 1024,
            )?;
        }
    } else if original.system.memory_mib != edited.system.memory_mib
        && original.system.current_memory_mib == original.system.memory_mib
        && !edited.system.ballooning
        && first_element(&xml, "currentMemory").is_some()
    {
        xml = set_memory_element(
            &xml,
            "currentMemory",
            u64::from(edited.system.memory_mib) * 1024,
        )?;
    }
    if original.system.vcpus != edited.system.vcpus {
        xml = set_child_text(&xml, "vcpu", &edited.system.vcpus.to_string())?;
    }
    if cpu_changed(original, edited) {
        xml = set_cpu(&xml, original, edited)?;
    }
    if original.system.cpu_pins != edited.system.cpu_pins {
        xml = set_cpu_pins(&xml, &edited.system.cpu_pins)?;
    }
    xml = set_os(&xml, original, edited, firmware, nvram_path)?;
    if original.system.firmware != edited.system.firmware
        && matches!(edited.system.firmware, FirmwareKind::UefiSecureBoot)
    {
        xml = ensure_smm(&xml)?;
    }
    if original.advanced.on_poweroff != edited.advanced.on_poweroff {
        xml = set_child_text(&xml, "on_poweroff", &edited.advanced.on_poweroff)?;
    }
    if original.advanced.on_reboot != edited.advanced.on_reboot {
        xml = set_child_text(&xml, "on_reboot", &edited.advanced.on_reboot)?;
    }
    if original.advanced.on_crash != edited.advanced.on_crash {
        xml = set_child_text(&xml, "on_crash", &edited.advanced.on_crash)?;
    }
    if original.advanced.guest_sleep != edited.advanced.guest_sleep {
        xml = set_guest_sleep(&xml, edited.advanced.guest_sleep)?;
    }
    if original.advanced.clock != edited.advanced.clock {
        xml = set_clock(&xml, &edited.advanced.clock)?;
    }
    if original.advanced.timers != edited.advanced.timers {
        xml = set_timers(&xml, &edited.advanced.timers)?;
    }
    xml = set_devices(&xml, original, edited, session)?;
    xml = crate::guest_xml::apply_guest_integration(
        &xml,
        &original.guest_integration,
        &edited.guest_integration,
        edited.display.channel == veyron_core::vm::config::DisplayChannel::Spice,
    )?;
    preserve_unsupported(original_xml, &xml)?;
    preserve_tpm_and_nvram(original_xml, &xml, original, edited)?;
    Ok(xml)
}

/// Whether the guest can sleep (S3) or hibernate (S4). Without a word about it
/// in the definition, QEMU offers both.
pub(crate) fn guest_sleep(xml: &str) -> bool {
    let Some(pm) = first_top_level(xml, "pm") else {
        return true;
    };
    ["suspend-to-mem", "suspend-to-disk"].iter().any(|kind| {
        first_element(pm, kind)
            .and_then(|element| attr_of(element, "enabled"))
            .is_none_or(|enabled| enabled != "no")
    })
}

pub(crate) fn guest_sleep_xml(allowed: bool) -> String {
    let enabled = if allowed { "yes" } else { "no" };
    format!("<pm>\n    <suspend-to-mem enabled='{enabled}'/>\n    <suspend-to-disk enabled='{enabled}'/>\n  </pm>")
}

fn set_guest_sleep(xml: &str, allowed: bool) -> Result<String> {
    let pm = guest_sleep_xml(allowed);
    match first_top_level(xml, "pm") {
        Some(block) => Ok(xml.replacen(block, &pm, 1)),
        None => insert_before(xml, "<devices>", &format!("{pm}\n  ")),
    }
}

fn cpu_changed(original: &VmSettings, edited: &VmSettings) -> bool {
    original.system.sockets != edited.system.sockets
        || original.system.cores != edited.system.cores
        || original.system.threads != edited.system.threads
        || original.system.host_passthrough != edited.system.host_passthrough
        || original.system.cpu_model != edited.system.cpu_model
        || original.system.numa_cells != edited.system.numa_cells
}

pub fn preserve_unsupported(original: &str, updated: &str) -> Result<()> {
    if child_text(original, "uuid") != child_text(updated, "uuid") {
        return Err(preservation_error("the domain UUID changed"));
    }
    for block in elements(original, "hostdev") {
        if attr_of(block, "type").as_deref() == Some("usb") {
            continue;
        }
        if !updated.contains(block) {
            return Err(preservation_error(
                "a PCI host device assignment would be lost",
            ));
        }
    }
    if let Some(metadata) = first_element(original, "metadata") {
        let updated_metadata = first_element(updated, "metadata");
        let preserved_original = metadata_without_guest_integration(metadata);
        let preserved_updated = updated_metadata
            .map(metadata_without_guest_integration)
            .unwrap_or_default();
        if normalize_metadata(&preserved_original) != normalize_metadata(&preserved_updated) {
            return Err(preservation_error("domain metadata would be lost"));
        }
    }
    for disk in elements(original, "disk") {
        if attr_of(disk, "device").as_deref() == Some("cdrom") {
            continue;
        }
        if let Some(source) = first_element(disk, "source") {
            if !updated.contains(source) {
                return Err(preservation_error(
                    "an existing disk volume path would change",
                ));
            }
        }
    }
    Ok(())
}

fn metadata_without_guest_integration(metadata: &str) -> String {
    let Some(start) = metadata.find("<veyron:guest-integration") else {
        return metadata.to_string();
    };
    let Some(relative_end) = metadata[start..].find("</veyron:guest-integration>") else {
        return metadata.to_string();
    };
    let end = start + relative_end + "</veyron:guest-integration>".len();
    format!("{}{}", &metadata[..start], &metadata[end..])
}

fn normalize_metadata(metadata: &str) -> String {
    let mut normalized = String::with_capacity(metadata.len());
    let mut rest = metadata;
    while let Some(close) = rest.find('>') {
        normalized.push_str(&rest[..=close]);
        rest = &rest[close + 1..];
        let Some(open) = rest.find('<') else {
            normalized.push_str(rest);
            return normalized;
        };
        let between = &rest[..open];
        if !between.chars().all(char::is_whitespace) {
            normalized.push_str(between);
        }
        rest = &rest[open..];
    }
    normalized.push_str(rest);
    normalized
}

fn require_domain_xml(xml: &str) -> Result<()> {
    if !xml.contains("<domain") || !xml.contains("<devices") {
        return Err(Error::InvalidConfig(
            "domain XML is incomplete, so settings cannot be edited safely".into(),
        ));
    }
    Ok(())
}

fn preservation_error(reason: &str) -> Error {
    Error::InvalidConfig(format!(
        "settings cannot be saved because unsupported XML could not be preserved: {reason}"
    ))
}

fn unsupported_settings(xml: &str, parsed: &ParsedDomain) -> Vec<UnsupportedSetting> {
    let mut items = vec![
        UnsupportedSetting {
            section: "General".into(),
            label: "UUID".into(),
            value: parsed.uuid.clone(),
            reason: "identity is preserved and cannot be edited".into(),
        },
        UnsupportedSetting {
            section: "Display".into(),
            label: "GPU assignment".into(),
            value: if parsed.host_pci_devices.is_empty() {
                parsed.gpu_mode.clone()
            } else {
                parsed
                    .host_pci_devices
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(", ")
            },
            reason: "assign or remove a host GPU in the GPU window".into(),
        },
    ];
    if let Some(emulator) = child_text_in(first_element(xml, "devices").unwrap_or(""), "emulator") {
        items.push(UnsupportedSetting {
            section: "Advanced".into(),
            label: "Emulator".into(),
            value: emulator,
            reason: "the QEMU binary path is preserved".into(),
        });
    }
    for disk in &parsed.disks {
        if disk.device != "cdrom" {
            items.push(UnsupportedSetting {
                section: "Storage".into(),
                label: format!("{} volume", disk.device),
                value: format!("{} ({:?})", disk.path, disk.format),
                reason: "existing disk volumes are never overwritten or deleted".into(),
            });
        }
    }
    if let Some(path) = existing_nvram_path(xml) {
        items.push(UnsupportedSetting {
            section: "System".into(),
            label: "Firmware variables".into(),
            value: path,
            reason: "existing UEFI NVRAM is preserved and never overwritten".into(),
        });
    }
    if let Some(tpm) = parse_tpm(xml).source_path.trim().into_nonempty() {
        items.push(UnsupportedSetting {
            section: "Advanced".into(),
            label: "TPM storage".into(),
            value: tpm,
            reason: "existing TPM state is preserved and never recreated or reset".into(),
        });
    }
    if parse_tpm(xml).backend == "passthrough" {
        items.push(UnsupportedSetting {
            section: "Advanced".into(),
            label: "TPM backend".into(),
            value: "passthrough".into(),
            reason: "existing TPM passthrough stays unchanged unless the device is removed".into(),
        });
    }
    items
}

trait IntoNonempty {
    fn into_nonempty(self) -> Option<String>;
}

impl IntoNonempty for &str {
    fn into_nonempty(self) -> Option<String> {
        if self.is_empty() {
            None
        } else {
            Some(self.to_string())
        }
    }
}

fn parse_cpu_model(xml: &str) -> String {
    let Some(cpu) = first_element(xml, "cpu") else {
        return String::new();
    };
    match attr_of(cpu, "mode").as_deref() {
        Some("host-passthrough") => "host-passthrough".into(),
        Some("host-model") => "host-model".into(),
        _ => first_element(cpu, "model")
            .and_then(inner_of)
            .unwrap_or_default(),
    }
}

fn parse_cpu_pins(xml: &str) -> Vec<CpuPin> {
    first_element(xml, "cputune")
        .map(|tune| {
            elements(tune, "vcpupin")
                .into_iter()
                .filter_map(|pin| {
                    Some(CpuPin {
                        vcpu: attr_of(pin, "vcpu")?.parse().ok()?,
                        cpuset: attr_of(pin, "cpuset")?,
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

fn parse_numa_cells(xml: &str) -> Vec<NumaCell> {
    first_element(xml, "cpu")
        .and_then(|cpu| first_element(cpu, "numa"))
        .map(|numa| {
            elements(numa, "cell")
                .into_iter()
                .map(|cell| {
                    let memory = attr_of(cell, "memory")
                        .and_then(|value| value.parse::<u64>().ok())
                        .unwrap_or(0);
                    let unit = attr_of(cell, "unit").unwrap_or_else(|| "KiB".into());
                    let memory_mib = match unit.as_str() {
                        "MiB" | "M" => memory as u32,
                        _ => (memory / 1024) as u32,
                    };
                    NumaCell {
                        id: attr_of(cell, "id")
                            .and_then(|value| value.parse().ok())
                            .unwrap_or(0),
                        cpus: attr_of(cell, "cpus").unwrap_or_default(),
                        memory_mib,
                    }
                })
                .collect()
        })
        .unwrap_or_default()
}

fn parse_current_memory_mib(xml: &str, fallback: u32) -> u32 {
    parse_mib_element(xml, "currentMemory").unwrap_or(fallback)
}

fn parse_mib_element(xml: &str, tag: &str) -> Option<u32> {
    let block = first_top_level(xml, tag).or_else(|| first_element(xml, tag))?;
    let value: u64 = inner_of(block)?.parse().ok()?;
    let unit = attr_of(block, "unit").unwrap_or_else(|| "KiB".into());
    let kib = match unit.as_str() {
        "MiB" => value * 1024,
        "GiB" => value * 1024 * 1024,
        _ => value,
    };
    Some((kib / 1024) as u32)
}

fn parse_ballooning(xml: &str) -> bool {
    first_element(xml, "memballoon")
        .and_then(|block| attr_of(block, "model"))
        .map(|model| model != "none")
        .unwrap_or(false)
}

fn has_controller(xml: &str, kind: &str) -> bool {
    elements(xml, "controller")
        .into_iter()
        .any(|block| attr_of(block, "type").as_deref() == Some(kind))
}

fn parse_tpm(xml: &str) -> TpmSettings {
    let Some(tpm) = first_element(xml, "tpm") else {
        return TpmSettings::default();
    };
    let backend = first_element(tpm, "backend");
    let backend_type = backend
        .and_then(|block| attr_of(block, "type"))
        .unwrap_or_else(|| "emulator".into());
    let version = backend
        .and_then(|block| attr_of(block, "version"))
        .unwrap_or_else(|| "2.0".into());
    let source_path = backend
        .and_then(|block| {
            first_element(block, "source").and_then(|source| {
                attr_of(source, "path")
                    .or_else(|| attr_of(source, "dev"))
                    .or_else(|| inner_of(source))
            })
        })
        .or_else(|| {
            backend.and_then(|block| attr_of(block, "device").or_else(|| attr_of(block, "path")))
        })
        .unwrap_or_default();
    TpmSettings {
        enabled: true,
        version,
        model: attr_of(tpm, "model").unwrap_or_else(|| "tpm-crb".into()),
        backend: backend_type,
        source_path,
    }
}

fn parse_timers(xml: &str) -> ClockTimerSettings {
    let mut timers = ClockTimerSettings::default();
    let Some(clock) = first_element(xml, "clock") else {
        return timers;
    };
    for timer in elements(clock, "timer") {
        match attr_of(timer, "name").as_deref() {
            Some("rtc") => {
                if let Some(policy) = attr_of(timer, "tickpolicy") {
                    timers.rtc_tickpolicy = policy;
                }
            }
            Some("pit") => {
                if let Some(policy) = attr_of(timer, "tickpolicy") {
                    timers.pit_tickpolicy = policy;
                }
            }
            Some("hpet") => {
                timers.hpet_present = attr_of(timer, "present").as_deref() != Some("no");
            }
            _ => {}
        }
    }
    timers
}

fn parse_input(xml: &str) -> InputSettings {
    let devices = first_element(xml, "devices").unwrap_or(xml);
    for input in elements(devices, "input") {
        let kind = attr_of(input, "type").unwrap_or_default();
        let bus = attr_of(input, "bus").unwrap_or_default();
        if kind == "tablet" && bus == "usb" {
            return InputSettings {
                pointing_device: "usb-tablet".into(),
            };
        }
        if kind == "tablet" && bus == "virtio" {
            return InputSettings {
                pointing_device: "virtio-tablet".into(),
            };
        }
        if kind == "mouse" && (bus == "ps2" || bus.is_empty()) {
            return InputSettings {
                pointing_device: "ps2".into(),
            };
        }
    }
    InputSettings {
        pointing_device: "none".into(),
    }
}

fn parse_watchdog(xml: &str) -> WatchdogSettings {
    match first_element(xml, "watchdog") {
        Some(block) => WatchdogSettings {
            model: attr_of(block, "model").unwrap_or_else(|| "i6300esb".into()),
            action: attr_of(block, "action").unwrap_or_else(|| "reset".into()),
        },
        None => WatchdogSettings::default(),
    }
}

fn count_devices(xml: &str, tag: &str) -> u32 {
    let devices = first_element(xml, "devices").unwrap_or(xml);
    elements(devices, tag).len() as u32
}

fn parse_topology(xml: &str, vcpus: u32) -> (u16, u16, u16) {
    if let Some(cpu) = first_element(xml, "cpu") {
        if let Some(topology) = first_element(cpu, "topology") {
            let sockets = attr_of(topology, "sockets")
                .and_then(|value| value.parse().ok())
                .unwrap_or(1);
            let cores = attr_of(topology, "cores")
                .and_then(|value| value.parse().ok())
                .unwrap_or(vcpus.max(1) as u16);
            let threads = attr_of(topology, "threads")
                .and_then(|value| value.parse().ok())
                .unwrap_or(1);
            return (sockets, cores, threads);
        }
    }
    (1, vcpus.max(1) as u16, 1)
}

fn parse_boot_order(xml: &str) -> Vec<BootDevice> {
    let os = first_element(xml, "os").unwrap_or("");
    let mut order = Vec::new();
    for boot in elements(os, "boot") {
        match attr_of(boot, "dev").as_deref() {
            Some("hd") => order.push(BootDevice::Disk),
            Some("cdrom") => order.push(BootDevice::Optical),
            Some("network") => order.push(BootDevice::Network),
            _ => {}
        }
    }
    if order.is_empty() {
        order.push(BootDevice::Disk);
        order.push(BootDevice::Optical);
    }
    order
}

fn parse_clock(xml: &str) -> String {
    first_element(xml, "clock")
        .and_then(|clock| attr_of(clock, "offset"))
        .unwrap_or_else(|| "utc".into())
}

fn parse_interfaces(xml: &str) -> Vec<NetworkInterfaceSettings> {
    elements(xml, "interface")
        .into_iter()
        .map(|block| {
            let kind = attr_of(block, "type").unwrap_or_default();
            let source = first_element(block, "source")
                .and_then(|source| {
                    attr_of(source, "network")
                        .or_else(|| attr_of(source, "bridge"))
                        .or_else(|| attr_of(source, "dev"))
                })
                .unwrap_or_default();
            let attachment = match kind.as_str() {
                "bridge" => NetworkAttachment::Bridged,
                "direct" => NetworkAttachment::Macvtap,
                "user" => NetworkAttachment::Isolated,
                "network" if source == "default" || source.is_empty() => NetworkAttachment::Nat,
                "network" => NetworkAttachment::HostOnly,
                _ => NetworkAttachment::Isolated,
            };
            let model = first_element(block, "model")
                .and_then(|model| attr_of(model, "type"))
                .map(|model| match model.as_str() {
                    "e1000" | "e1000e" => NetworkModel::E1000,
                    "rtl8139" => NetworkModel::Rtl8139,
                    _ => NetworkModel::Virtio,
                })
                .unwrap_or(NetworkModel::Virtio);
            let mac_address = first_element(block, "mac")
                .and_then(|mac| attr_of(mac, "address"))
                .unwrap_or_default();
            NetworkInterfaceSettings {
                attachment,
                source,
                model,
                mac_address,
            }
        })
        .collect()
}

fn default_audio_backend(display: DisplayChannel) -> String {
    match display {
        DisplayChannel::Spice => "spice".into(),
        DisplayChannel::Vnc | DisplayChannel::None => "none".into(),
    }
}

fn controller_from_bus(bus: &str) -> StorageControllerKind {
    match bus {
        "ide" => StorageControllerKind::Ide,
        "sata" => StorageControllerKind::Sata,
        "scsi" => StorageControllerKind::Scsi,
        "nvme" => StorageControllerKind::Nvme,
        _ => StorageControllerKind::Virtio,
    }
}

fn bus_name(bus: StorageControllerKind) -> &'static str {
    match bus {
        StorageControllerKind::Ide => "ide",
        StorageControllerKind::Sata => "sata",
        StorageControllerKind::Scsi => "scsi",
        StorageControllerKind::Nvme => "nvme",
        StorageControllerKind::Virtio => "virtio",
    }
}

fn set_memory_element(xml: &str, tag: &str, kib: u64) -> Result<String> {
    let Some(block) = first_top_level(xml, tag) else {
        return Err(Error::InvalidConfig(format!(
            "domain XML is missing <{tag}>"
        )));
    };
    let replacement = format!("<{tag} unit='KiB'>{kib}</{tag}>");
    Ok(xml.replacen(block, &replacement, 1))
}

fn set_cpu(xml: &str, original: &VmSettings, edited: &VmSettings) -> Result<String> {
    let topology = format!(
        "<topology sockets='{}' cores='{}' threads='{}'/>",
        edited.system.sockets, edited.system.cores, edited.system.threads
    );
    if let Some(cpu) = first_element(xml, "cpu") {
        let mut updated = cpu.to_string();
        if original.system.host_passthrough != edited.system.host_passthrough {
            updated = if edited.system.host_passthrough {
                set_attr_on_open(&updated, "mode", "host-passthrough")
            } else {
                set_attr_on_open(&updated, "mode", "custom")
            };
        }
        if original.system.sockets != edited.system.sockets
            || original.system.cores != edited.system.cores
            || original.system.threads != edited.system.threads
        {
            if let Some(existing) = first_element(&updated, "topology") {
                updated = updated.replacen(existing, &topology, 1);
            } else if updated.trim_end().ends_with("/>") {
                updated = format!(
                    "{}>{}</cpu>",
                    updated.trim_end().trim_end_matches("/>").trim_end(),
                    topology
                );
            } else {
                updated = updated.replace("</cpu>", &format!("    {topology}\n  </cpu>"));
            }
        }
        if original.system.cpu_model != edited.system.cpu_model
            || original.system.host_passthrough != edited.system.host_passthrough
        {
            updated = set_cpu_model(&updated, edited)?;
        }
        if original.system.numa_cells != edited.system.numa_cells {
            updated = set_numa(&updated, &edited.system.numa_cells)?;
        }
        return Ok(xml.replacen(cpu, &updated, 1));
    }
    if edited.system.host_passthrough {
        let block =
            format!("  <cpu mode='host-passthrough' check='none'>\n    {topology}\n  </cpu>\n");
        return insert_before(xml, "<os>", &block)
            .or_else(|_| insert_before(xml, "<clock", &block));
    }
    if original.system.sockets != edited.system.sockets
        || original.system.cores != edited.system.cores
        || original.system.threads != edited.system.threads
        || original.system.cpu_model != edited.system.cpu_model
        || original.system.numa_cells != edited.system.numa_cells
    {
        let mut block = format!("  <cpu>\n    {topology}\n");
        if !edited.system.cpu_model.trim().is_empty()
            && edited.system.cpu_model != "host-passthrough"
        {
            if edited.system.cpu_model == "host-model" {
                block =
                    "  <cpu mode='host-model'>\n    {topology}\n".replace("{topology}", &topology);
            } else {
                block.push_str(&format!(
                    "    <model fallback='allow'>{}</model>\n",
                    escape(edited.system.cpu_model.trim())
                ));
            }
        }
        if !edited.system.numa_cells.is_empty() {
            block.push_str(&numa_xml(&edited.system.numa_cells));
        }
        block.push_str("  </cpu>\n");
        return insert_before(xml, "<os>", &block)
            .or_else(|_| insert_before(xml, "<clock", &block));
    }
    Ok(xml.to_string())
}

fn set_cpu_model(cpu: &str, edited: &VmSettings) -> Result<String> {
    let mut updated = cpu.to_string();
    if edited.system.host_passthrough {
        updated = set_attr_on_open(&updated, "mode", "host-passthrough");
        if let Some(model) = first_element(&updated, "model") {
            updated = updated.replacen(model, "", 1);
        }
        return Ok(updated);
    }
    if edited.system.cpu_model.trim() == "host-model" {
        updated = set_attr_on_open(&updated, "mode", "host-model");
        if let Some(model) = first_element(&updated, "model") {
            updated = updated.replacen(model, "", 1);
        }
        return Ok(updated);
    }
    updated = set_attr_on_open(&updated, "mode", "custom");
    let model = edited.system.cpu_model.trim();
    if model.is_empty() {
        if let Some(existing) = first_element(&updated, "model") {
            updated = updated.replacen(existing, "", 1);
        }
        return Ok(updated);
    }
    let block = format!("<model fallback='allow'>{}</model>", escape(model));
    if let Some(existing) = first_element(&updated, "model") {
        Ok(updated.replacen(existing, &block, 1))
    } else if updated.trim_end().ends_with("/>") {
        Ok(format!(
            "{}>{}</cpu>",
            updated.trim_end().trim_end_matches("/>").trim_end(),
            block
        ))
    } else {
        Ok(updated.replace("</cpu>", &format!("    {block}\n  </cpu>")))
    }
}

fn set_numa(cpu: &str, cells: &[NumaCell]) -> Result<String> {
    let mut updated = cpu.to_string();
    if let Some(existing) = first_element(&updated, "numa") {
        updated = updated.replacen(existing, "", 1);
    }
    if cells.is_empty() {
        return Ok(updated);
    }
    let block = numa_xml(cells);
    if updated.trim_end().ends_with("/>") {
        Ok(format!(
            "{}>{}</cpu>",
            updated.trim_end().trim_end_matches("/>").trim_end(),
            block
        ))
    } else {
        Ok(updated.replace("</cpu>", &format!("{block}  </cpu>")))
    }
}

fn numa_xml(cells: &[NumaCell]) -> String {
    let mut xml = String::from("    <numa>\n");
    for cell in cells {
        xml.push_str(&format!(
            "      <cell id='{}' cpus='{}' memory='{}' unit='MiB'/>\n",
            cell.id,
            escape(&cell.cpus),
            cell.memory_mib
        ));
    }
    xml.push_str("    </numa>\n");
    xml
}

fn set_cpu_pins(xml: &str, pins: &[CpuPin]) -> Result<String> {
    if let Some(tune) = first_element(xml, "cputune") {
        let mut updated = tune.to_string();
        for pin in elements(tune, "vcpupin") {
            updated = updated.replacen(pin, "", 1);
        }
        for pin in pins {
            let block = format!(
                "    <vcpupin vcpu='{}' cpuset='{}'/>\n",
                pin.vcpu,
                escape(&pin.cpuset)
            );
            updated = insert_before_close(&updated, "cputune", &block)?;
        }
        if pins.is_empty() && elements(&updated, "vcpupin").is_empty() {
            let leftover = updated
                .replace("<cputune>", "")
                .replace("</cputune>", "")
                .trim()
                .is_empty();
            if leftover {
                return Ok(xml.replacen(tune, "", 1));
            }
        }
        return Ok(xml.replacen(tune, &updated, 1));
    }
    if pins.is_empty() {
        return Ok(xml.to_string());
    }
    let mut block = String::from("  <cputune>\n");
    for pin in pins {
        block.push_str(&format!(
            "    <vcpupin vcpu='{}' cpuset='{}'/>\n",
            pin.vcpu,
            escape(&pin.cpuset)
        ));
    }
    block.push_str("  </cputune>\n");
    insert_before(xml, "<os>", &block).or_else(|_| insert_before(xml, "<clock", &block))
}

fn ensure_smm(xml: &str) -> Result<String> {
    if let Some(features) = first_element(xml, "features") {
        if let Some(smm) = first_element(features, "smm") {
            let on = features.replacen(smm, &set_attr_on_open(smm, "state", "on"), 1);
            return Ok(xml.replacen(features, &on, 1));
        }
        let updated = insert_before_close(features, "features", "    <smm state='on'/>\n")?;
        return Ok(xml.replacen(features, &updated, 1));
    }
    insert_before(
        xml,
        "<cpu",
        "  <features>\n    <acpi/>\n    <apic/>\n    <smm state='on'/>\n  </features>\n",
    )
    .or_else(|_| {
        insert_before(
            xml,
            "<clock",
            "  <features>\n    <acpi/>\n    <apic/>\n    <smm state='on'/>\n  </features>\n",
        )
    })
}

fn set_os(
    xml: &str,
    original: &VmSettings,
    edited: &VmSettings,
    firmware: Option<&FirmwareFiles>,
    nvram_path: Option<&str>,
) -> Result<String> {
    let Some(os) = first_element(xml, "os") else {
        return Err(Error::InvalidConfig("domain XML is missing <os>".into()));
    };
    let mut updated = os.to_string();
    if original.system.chipset != edited.system.chipset {
        let machine = match edited.system.chipset {
            Chipset::Q35 => "q35",
            Chipset::I440fx => "pc",
        };
        if let Some(os_type) = first_element(&updated, "type") {
            let rewritten = set_attr_on_open(os_type, "machine", machine);
            updated = updated.replacen(os_type, &rewritten, 1);
        }
    }
    if original.system.firmware != edited.system.firmware || edited.system.enroll_secure_boot_keys {
        updated = rewrite_firmware(&updated, edited.system.firmware, firmware, nvram_path)?;
    }
    if original.system.boot_order != edited.system.boot_order {
        updated = rewrite_boot(&updated, &edited.system.boot_order);
    }
    Ok(xml.replacen(os, &updated, 1))
}

fn rewrite_firmware(
    os: &str,
    firmware: FirmwareKind,
    files: Option<&FirmwareFiles>,
    nvram_path: Option<&str>,
) -> Result<String> {
    let mut updated = os.to_string();
    // libvirt adds its own description of the firmware: `firmware='efi'` and a
    // list of features. With files of another build they contradict each other.
    updated = without_attr_on_open(&updated, "firmware");
    for tag in ["loader", "nvram", "firmware"] {
        while let Some(block) = first_element(&updated, tag) {
            updated = updated.replacen(block, "", 1);
        }
    }
    match firmware {
        FirmwareKind::Bios => Ok(updated),
        FirmwareKind::Uefi | FirmwareKind::UefiSecureBoot => {
            let files = files.ok_or_else(|| {
                Error::InvalidConfig("UEFI firmware files are required for this change".into())
            })?;
            let nvram_path = nvram_path.ok_or_else(|| {
                Error::InvalidConfig("a firmware variable file path is required".into())
            })?;
            let secure = if files.secure_boot { "yes" } else { "no" };
            let block = format!(
                "    <loader readonly='yes' secure='{secure}' type='pflash'>{}</loader>\n    <nvram template='{}'>{}</nvram>\n",
                escape(&files.loader.display().to_string()),
                escape(&files.vars_template.display().to_string()),
                escape(nvram_path)
            );
            if let Some(index) = updated.find("</os>") {
                updated.insert_str(index, &block);
                Ok(updated)
            } else {
                Err(Error::InvalidConfig(
                    "domain XML has a malformed <os> block".into(),
                ))
            }
        }
    }
}

fn rewrite_boot(os: &str, order: &[BootDevice]) -> String {
    let mut updated = os.to_string();
    while let Some(block) = first_element(&updated, "boot") {
        updated = updated.replacen(block, "", 1);
    }
    let mut boots = String::new();
    for device in order {
        let dev = match device {
            BootDevice::Disk => "hd",
            BootDevice::Optical => "cdrom",
            BootDevice::Network => "network",
        };
        boots.push_str(&format!("    <boot dev='{dev}'/>\n"));
    }
    if let Some(index) = updated.find("</os>") {
        updated.insert_str(index, &boots);
    }
    updated
}

fn set_clock(xml: &str, offset: &str) -> Result<String> {
    if let Some(clock) = first_element(xml, "clock") {
        let updated = set_attr_on_open(clock, "offset", offset);
        return Ok(xml.replacen(clock, &updated, 1));
    }
    insert_before(
        xml,
        "<on_poweroff>",
        &format!("  <clock offset='{offset}'/>\n"),
    )
}

fn set_devices(
    xml: &str,
    original: &VmSettings,
    edited: &VmSettings,
    session: bool,
) -> Result<String> {
    let Some(devices) = first_element(xml, "devices") else {
        return Err(Error::InvalidConfig(
            "domain XML is missing <devices>".into(),
        ));
    };
    let mut updated = devices.to_string();
    if original.storage.disks != edited.storage.disks {
        updated = set_disk_buses(&updated, original, edited)?;
    }
    if original.storage.iso_path != edited.storage.iso_path {
        updated = set_iso(&updated, &edited.storage.iso_path)?;
    }
    if original.storage.driver_iso_path != edited.storage.driver_iso_path {
        updated = set_driver_disc(&updated, &edited.storage.driver_iso_path)?;
    }
    if original.network != edited.network {
        updated = set_networks(&updated, original, edited, session)?;
    }
    if original.usb.controller != edited.usb.controller {
        updated = set_usb(&updated, edited.usb.controller)?;
    }
    if original.usb.devices != edited.usb.devices {
        updated = set_usb_devices(&updated, &original.usb.devices, &edited.usb.devices)?;
    }
    if original.display != edited.display {
        updated = set_display(&updated, original, edited)?;
    }
    if original.audio != edited.audio {
        updated = set_audio(&updated, edited)?;
    }
    if original.system.ballooning != edited.system.ballooning {
        updated = set_balloon(&updated, edited.system.ballooning)?;
    }
    if original.system.scsi_controller != edited.system.scsi_controller {
        updated = set_controller(&updated, "scsi", edited.system.scsi_controller, original)?;
    }
    if original.system.sata_controller != edited.system.sata_controller {
        updated = set_controller(&updated, "sata", edited.system.sata_controller, original)?;
    }
    if original.advanced.tpm != edited.advanced.tpm {
        updated = set_tpm(&updated, &original.advanced.tpm, &edited.advanced.tpm)?;
    }
    if original.advanced.input != edited.advanced.input {
        updated = set_input(&updated, &edited.advanced.input)?;
    }
    if original.advanced.serial_ports != edited.advanced.serial_ports {
        updated = set_port_count(&updated, "serial", edited.advanced.serial_ports)?;
    }
    if original.advanced.parallel_ports != edited.advanced.parallel_ports {
        updated = set_port_count(&updated, "parallel", edited.advanced.parallel_ports)?;
    }
    if original.advanced.watchdog != edited.advanced.watchdog {
        updated = set_watchdog(&updated, &edited.advanced.watchdog)?;
    }
    if original.advanced.rng != edited.advanced.rng {
        updated = set_rng(&updated, edited.advanced.rng)?;
    }
    Ok(xml.replacen(devices, &updated, 1))
}

fn set_disk_buses(devices: &str, original: &VmSettings, edited: &VmSettings) -> Result<String> {
    let mut updated = devices.to_string();
    let disk_blocks: Vec<String> = elements(devices, "disk")
        .into_iter()
        .filter(|disk| attr_of(disk, "device").as_deref() != Some("cdrom"))
        .map(str::to_string)
        .collect();
    if disk_blocks.len() != original.storage.disks.len()
        || disk_blocks.len() != edited.storage.disks.len()
    {
        return Err(preservation_error(
            "the disk list could not be matched to the original definition",
        ));
    }
    for (block, (original_disk, disk)) in disk_blocks
        .iter()
        .zip(original.storage.disks.iter().zip(&edited.storage.disks))
    {
        if original_disk.bus == disk.bus {
            continue;
        }
        if let Some(target) = first_element(block, "target") {
            let others = updated.replacen(block, "", 1);
            let name = next_target(&others, disk.bus, false)?;
            let rewritten = set_attr_on_open(target, "bus", bus_name(disk.bus));
            let rewritten = set_attr_on_open(&rewritten, "dev", &name);
            let mut new_block = block.replacen(target, &rewritten, 1);
            // The place on the old controller. libvirt assigns a new one.
            let source = first_element(&new_block, "source").unwrap_or_default();
            let properties = new_block.replacen(source, "", 1);
            if let Some(address) = first_element(&properties, "address") {
                new_block = new_block.replacen(address, "", 1);
            }
            updated = updated.replacen(block, &new_block, 1);
            // Without a model, libvirt chooses one that Windows does not know.
            updated = crate::storage_xml::ensure_controller(&updated, disk.bus)?;
        }
    }
    if edited
        .storage
        .disks
        .iter()
        .any(|disk| disk.bus == StorageControllerKind::Nvme)
    {
        updated = crate::storage_xml::ensure_nvme_controller(&updated, &edited.uuid)?;
    } else {
        for controller in elements(&updated, "controller")
            .into_iter()
            .filter(|controller| attr_of(controller, "type").as_deref() == Some("nvme"))
            .map(str::to_string)
            .collect::<Vec<_>>()
        {
            updated = updated.replacen(&controller, "", 1);
        }
    }
    Ok(updated)
}

/// The drive with the drivers for Windows: the one that Veyron added, or one
/// whose file is named like the published disc.
fn is_driver_drive(disk: &str) -> bool {
    if attr_of(disk, "device").as_deref() != Some("cdrom") {
        return false;
    }
    let marked = first_element(disk, "alias").and_then(|alias| attr_of(alias, "name"));
    marked.as_deref() == Some(DRIVER_DRIVE)
        || disc_in(disk).is_some_and(|path| {
            let name = path.rsplit('/').next().unwrap_or_default();
            name.to_ascii_lowercase().contains("virtio")
        })
}

fn disc_in(disk: &str) -> Option<String> {
    first_element(disk, "source")
        .and_then(|source| attr_of(source, "file"))
        .map(|path| unescape(&path))
}

fn drive(devices: &str, for_drivers: bool) -> Option<String> {
    elements(devices, "disk")
        .into_iter()
        .filter(|disk| attr_of(disk, "device").as_deref() == Some("cdrom"))
        .find(|disk| is_driver_drive(disk) == for_drivers)
        .map(str::to_string)
}

/// Put a disc into a drive. Other properties of the drive stay.
fn insert_disc(drive: &str, path: &str) -> String {
    match first_element(drive, "source") {
        Some(source) if attr_of(source, "file").is_some() => {
            drive.replacen(source, &set_attr_on_open(source, "file", path), 1)
        }
        Some(source) => drive.replacen(source, &format!("<source file='{}'/>", escape(path)), 1),
        None => drive.replace(
            "</disk>",
            &format!("      <source file='{}'/>\n    </disk>", escape(path)),
        ),
    }
}

fn set_iso(devices: &str, path: &str) -> Result<String> {
    let path = path.trim();
    match (drive(devices, false), path.is_empty()) {
        (Some(drive), true) => Ok(devices.replacen(&drive, "", 1)),
        (Some(drive), false) => Ok(devices.replacen(&drive, &insert_disc(&drive, path), 1)),
        (None, true) => Ok(devices.to_string()),
        (None, false) => {
            // The firmware starts only from the first drive, so the drivers
            // have to move behind the installation media.
            let drivers = drive(devices, true);
            let mut updated = devices.to_string();
            if let Some(drivers) = &drivers {
                updated = updated.replacen(drivers, "", 1);
            }
            let name = next_target(&updated, StorageControllerKind::Sata, true)?;
            updated = insert_into_devices(
                &updated,
                &format!(
                    "    <disk type='file' device='cdrom'>\n      <driver name='qemu' type='raw'/>\n      <source file='{}'/>\n      <target dev='{name}' bus='sata'/>\n      <readonly/>\n    </disk>\n",
                    escape(path)
                ),
            )?;
            match drivers.as_deref().and_then(disc_in) {
                Some(disc) => set_driver_disc(&updated, &disc),
                None => Ok(updated),
            }
        }
    }
}

fn set_driver_disc(devices: &str, path: &str) -> Result<String> {
    let path = path.trim();
    match (drive(devices, true), path.is_empty()) {
        (Some(drive), true) => Ok(devices.replacen(&drive, "", 1)),
        (Some(drive), false) => {
            Ok(devices.replacen(&drive, &mark_driver_drive(&insert_disc(&drive, path)), 1))
        }
        (None, true) => Ok(devices.to_string()),
        (None, false) => {
            let name = next_target(devices, StorageControllerKind::Sata, true)?;
            insert_into_devices(devices, &driver_drive_xml(path, &name))
        }
    }
}

/// Recognize the drive again, whatever its file is called.
fn mark_driver_drive(drive: &str) -> String {
    if first_element(drive, "alias").is_some() {
        return drive.to_string();
    }
    drive.replace(
        "</disk>",
        &format!("  <alias name='{DRIVER_DRIVE}'/>\n    </disk>"),
    )
}

fn set_networks(
    devices: &str,
    original: &VmSettings,
    edited: &VmSettings,
    session: bool,
) -> Result<String> {
    if edited.network.interfaces.len() < original.network.interfaces.len() {
        return Err(Error::InvalidConfig(
            "removing network interfaces is reserved for a later phase".into(),
        ));
    }
    let mut updated = devices.to_string();
    let existing: Vec<String> = elements(devices, "interface")
        .into_iter()
        .map(str::to_string)
        .collect();
    if existing.len() != original.network.interfaces.len() {
        return Err(preservation_error(
            "the network interface list could not be matched to the original definition",
        ));
    }
    for (index, interface) in edited.network.interfaces.iter().enumerate() {
        if let Some(block) = existing.get(index) {
            let original_interface = original.network.interfaces.get(index);
            let patched = patch_interface(block, original_interface, interface, session)?;
            updated = updated.replacen(block, &patched, 1);
        } else {
            updated = insert_into_devices(&updated, &render_interface(interface, session))?;
        }
    }
    Ok(updated)
}

fn patch_interface(
    block: &str,
    original: Option<&NetworkInterfaceSettings>,
    edited: &NetworkInterfaceSettings,
    session: bool,
) -> Result<String> {
    let mut updated = block.to_string();
    let attachment_changed = original
        .map(|item| item.attachment != edited.attachment || item.source != edited.source)
        .unwrap_or(true);
    if attachment_changed {
        let kind = interface_type(edited, session);
        updated = set_attr_on_open(&updated, "type", kind);
        updated = set_interface_source(&updated, edited, session)?;
    }
    if original
        .map(|item| item.model != edited.model)
        .unwrap_or(true)
    {
        let model = match edited.model {
            NetworkModel::Virtio => "virtio",
            NetworkModel::E1000 => "e1000",
            NetworkModel::Rtl8139 => "rtl8139",
        };
        if let Some(existing) = first_element(&updated, "model") {
            let rewritten = set_attr_on_open(existing, "type", model);
            updated = updated.replacen(existing, &rewritten, 1);
        } else {
            updated = insert_before_close(
                &updated,
                "interface",
                &format!("      <model type='{model}'/>\n"),
            )?;
        }
    }
    if original
        .map(|item| item.mac_address != edited.mac_address)
        .unwrap_or(true)
    {
        updated = set_interface_mac(&updated, edited.mac_address.trim())?;
    }
    Ok(updated)
}

fn interface_type(interface: &NetworkInterfaceSettings, session: bool) -> &'static str {
    match interface.attachment {
        NetworkAttachment::Isolated => "user",
        NetworkAttachment::Bridged | NetworkAttachment::Macvtap => "bridge",
        NetworkAttachment::HostOnly => "network",
        NetworkAttachment::Nat if session => "user",
        NetworkAttachment::Nat => "network",
    }
}

fn set_interface_source(
    block: &str,
    interface: &NetworkInterfaceSettings,
    session: bool,
) -> Result<String> {
    let source = match interface.attachment {
        NetworkAttachment::Isolated => None,
        NetworkAttachment::Nat if session => None,
        NetworkAttachment::Bridged | NetworkAttachment::Macvtap => Some(format!(
            "<source bridge='{}'/>",
            escape(interface.source.trim())
        )),
        NetworkAttachment::HostOnly => Some(format!(
            "<source network='{}'/>",
            escape(if interface.source.trim().is_empty() {
                "default"
            } else {
                interface.source.trim()
            })
        )),
        NetworkAttachment::Nat => Some("<source network='default'/>".into()),
    };
    let mut updated = block.to_string();
    match (first_element(block, "source").map(str::to_string), source) {
        (Some(existing), Some(replacement)) => {
            updated = updated.replacen(&existing, &replacement, 1);
        }
        (Some(existing), None) => {
            updated = updated.replacen(&existing, "", 1);
        }
        (None, Some(replacement)) => {
            updated =
                insert_before_close(&updated, "interface", &format!("      {replacement}\n"))?;
        }
        (None, None) => {}
    }
    Ok(updated)
}

fn set_interface_mac(block: &str, mac: &str) -> Result<String> {
    let mut updated = block.to_string();
    match (
        first_element(block, "mac").map(str::to_string),
        mac.is_empty(),
    ) {
        (Some(existing), true) => {
            updated = updated.replacen(&existing, "", 1);
        }
        (Some(existing), false) => {
            let rewritten = set_attr_on_open(&existing, "address", mac);
            updated = updated.replacen(&existing, &rewritten, 1);
        }
        (None, false) => {
            updated = insert_before_close(
                &updated,
                "interface",
                &format!("      <mac address='{}'/>\n", escape(mac)),
            )?;
        }
        (None, true) => {}
    }
    Ok(updated)
}

fn render_interface(interface: &NetworkInterfaceSettings, session: bool) -> String {
    let model = match interface.model {
        NetworkModel::Virtio => "virtio",
        NetworkModel::E1000 => "e1000",
        NetworkModel::Rtl8139 => "rtl8139",
    };
    let mac = if interface.mac_address.trim().is_empty() {
        String::new()
    } else {
        format!(
            "      <mac address='{}'/>\n",
            escape(interface.mac_address.trim())
        )
    };
    match interface.attachment {
        NetworkAttachment::Isolated => format!(
            "    <interface type='user'>\n{mac}      <model type='{model}'/>\n    </interface>\n"
        ),
        NetworkAttachment::Bridged | NetworkAttachment::Macvtap => format!(
            "    <interface type='bridge'>\n{mac}      <source bridge='{}'/>\n      <model type='{model}'/>\n    </interface>\n",
            escape(interface.source.trim())
        ),
        NetworkAttachment::HostOnly => format!(
            "    <interface type='network'>\n{mac}      <source network='{}'/>\n      <model type='{model}'/>\n    </interface>\n",
            escape(if interface.source.trim().is_empty() {
                "default"
            } else {
                interface.source.trim()
            })
        ),
        NetworkAttachment::Nat if session => format!(
            "    <interface type='user'>\n{mac}      <model type='{model}'/>\n    </interface>\n"
        ),
        NetworkAttachment::Nat => format!(
            "    <interface type='network'>\n{mac}      <source network='default'/>\n      <model type='{model}'/>\n    </interface>\n"
        ),
    }
}

fn set_usb(devices: &str, controller: UsbController) -> Result<String> {
    let existing = elements(devices, "controller")
        .into_iter()
        .find(|block| attr_of(block, "type").as_deref() == Some("usb"))
        .map(str::to_string);
    match (existing, controller) {
        (Some(block), UsbController::None) => Ok(devices.replacen(&block, "", 1)),
        (Some(block), UsbController::Usb2) => {
            Ok(devices.replacen(&block, &set_attr_on_open(&block, "model", "ehci"), 1))
        }
        (Some(block), UsbController::Usb3) => {
            Ok(devices.replacen(&block, &set_attr_on_open(&block, "model", "qemu-xhci"), 1))
        }
        (None, UsbController::None) => Ok(devices.to_string()),
        (None, UsbController::Usb2) => insert_into_devices(
            devices,
            "    <controller type='usb' index='0' model='ehci'/>\n",
        ),
        (None, UsbController::Usb3) => insert_into_devices(
            devices,
            "    <controller type='usb' index='0' model='qemu-xhci'/>\n",
        ),
    }
}

fn parse_display_settings(
    xml: &str,
    channel: DisplayChannel,
    video_adapter: &str,
) -> DisplaySettings {
    let video = first_element(xml, "video");
    let model = video.and_then(|video| first_element(video, "model"));
    let resolution = video.and_then(|video| first_element(video, "resolution"));
    DisplaySettings {
        channel,
        video_adapter: if video_adapter.trim().is_empty() {
            "virtio".into()
        } else {
            video_adapter.to_string()
        },
        vram_kib: model.and_then(|model| parse_u32_attr(model, "vram")),
        ram_kib: model.and_then(|model| parse_u32_attr(model, "ram")),
        vgamem_kib: model.and_then(|model| parse_u32_attr(model, "vgamem")),
        heads: model
            .and_then(|model| parse_u32_attr(model, "heads"))
            .unwrap_or(1)
            .max(1),
        width: resolution.and_then(|resolution| parse_u32_attr(resolution, "x")),
        height: resolution.and_then(|resolution| parse_u32_attr(resolution, "y")),
        accel3d: model
            .and_then(|model| attr_of(model, "accel3d"))
            .is_some_and(|value| value == "yes" || value == "on" || value == "true"),
    }
}

fn parse_u32_attr(block: &str, attr: &str) -> Option<u32> {
    attr_of(block, attr)?.parse().ok()
}

fn set_display(devices: &str, original: &VmSettings, edited: &VmSettings) -> Result<String> {
    let mut updated = devices.to_string();
    if original.display.channel != edited.display.channel {
        updated = set_display_channel(&updated, edited.display.channel)?;
    }
    if video_fields_changed(&original.display, &edited.display) {
        updated = set_video_model(&updated, original, edited)?;
    }
    Ok(updated)
}

fn video_fields_changed(original: &DisplaySettings, edited: &DisplaySettings) -> bool {
    original.video_adapter != edited.video_adapter
        || original.vram_kib != edited.vram_kib
        || original.ram_kib != edited.ram_kib
        || original.vgamem_kib != edited.vgamem_kib
        || original.heads != edited.heads
        || original.width != edited.width
        || original.height != edited.height
        || original.accel3d != edited.accel3d
}

fn set_video_model(devices: &str, original: &VmSettings, edited: &VmSettings) -> Result<String> {
    if let Some(video) = first_element(devices, "video") {
        let Some(model) = first_element(video, "model") else {
            return Err(preservation_error(
                "the video adapter could not be updated without replacing unknown video XML",
            ));
        };
        let mut rewritten = model.to_string();
        if original.display.video_adapter != edited.display.video_adapter {
            rewritten = set_attr_on_open(&rewritten, "type", edited.display.video_adapter.trim());
        }
        if original.display.heads != edited.display.heads {
            rewritten = set_or_insert_attr(&rewritten, "heads", &edited.display.heads.to_string());
        }
        rewritten = set_optional_attr(
            &rewritten,
            "vram",
            original.display.vram_kib,
            edited.display.vram_kib,
        );
        rewritten = set_optional_attr(
            &rewritten,
            "ram",
            original.display.ram_kib,
            edited.display.ram_kib,
        );
        rewritten = set_optional_attr(
            &rewritten,
            "vgamem",
            original.display.vgamem_kib,
            edited.display.vgamem_kib,
        );
        if original.display.accel3d != edited.display.accel3d {
            rewritten = set_or_insert_attr(
                &rewritten,
                "accel3d",
                if edited.display.accel3d { "yes" } else { "no" },
            );
        }
        let mut new_video = video.replacen(model, &rewritten, 1);
        new_video = set_video_resolution(
            &new_video,
            original.display.width,
            original.display.height,
            edited.display.width,
            edited.display.height,
        );
        Ok(devices.replacen(video, &new_video, 1))
    } else {
        let mut attrs = format!(
            "type='{}' heads='{}' primary='yes'",
            escape(edited.display.video_adapter.trim()),
            edited.display.heads.max(1)
        );
        if let Some(vram) = edited.display.vram_kib {
            attrs.push_str(&format!(" vram='{vram}'"));
        }
        if let Some(ram) = edited.display.ram_kib {
            attrs.push_str(&format!(" ram='{ram}'"));
        }
        if let Some(vgamem) = edited.display.vgamem_kib {
            attrs.push_str(&format!(" vgamem='{vgamem}'"));
        }
        if edited.display.accel3d {
            attrs.push_str(" accel3d='yes'");
        }
        let resolution = match (edited.display.width, edited.display.height) {
            (Some(width), Some(height)) => {
                format!("\n      <resolution x='{width}' y='{height}'/>")
            }
            _ => String::new(),
        };
        insert_into_devices(
            devices,
            &format!("    <video>\n      <model {attrs}/>{resolution}\n    </video>\n"),
        )
    }
}

fn set_optional_attr(
    model: &str,
    attr: &str,
    original: Option<u32>,
    edited: Option<u32>,
) -> String {
    if original == edited {
        return model.to_string();
    }
    match edited {
        Some(value) => set_or_insert_attr(model, attr, &value.to_string()),
        None => model.to_string(),
    }
}

fn set_or_insert_attr(block: &str, attr: &str, value: &str) -> String {
    if attr_of(block, attr).is_some() {
        set_attr_on_open(block, attr, value)
    } else if let Some(end) = block.find("/>") {
        format!("{} {attr}='{}'/>", &block[..end].trim_end(), escape(value))
    } else if let Some(end) = block.find('>') {
        format!(
            "{} {attr}='{}'>{}",
            &block[..end],
            escape(value),
            &block[end + 1..]
        )
    } else {
        block.to_string()
    }
}

fn set_video_resolution(
    video: &str,
    original_width: Option<u32>,
    original_height: Option<u32>,
    width: Option<u32>,
    height: Option<u32>,
) -> String {
    if original_width == width && original_height == height {
        return video.to_string();
    }
    let (Some(width), Some(height)) = (width, height) else {
        return video.to_string();
    };
    if let Some(resolution) = first_element(video, "resolution") {
        let rewritten = set_or_insert_attr(
            &set_or_insert_attr(resolution, "x", &width.to_string()),
            "y",
            &height.to_string(),
        );
        video.replacen(resolution, &rewritten, 1)
    } else if let Some(end) = video.rfind("</video>") {
        format!(
            "{}      <resolution x='{width}' y='{height}'/>\n    {}",
            &video[..end],
            &video[end..]
        )
    } else {
        video.to_string()
    }
}

fn set_display_channel(devices: &str, channel: DisplayChannel) -> Result<String> {
    let graphics: Vec<String> = elements(devices, "graphics")
        .into_iter()
        .map(str::to_string)
        .collect();
    match channel {
        DisplayChannel::None => {
            let mut updated = devices.to_string();
            for block in &graphics {
                updated = updated.replacen(block, "", 1);
            }
            Ok(updated)
        }
        DisplayChannel::Spice | DisplayChannel::Vnc => {
            let kind = if channel == DisplayChannel::Spice {
                "spice"
            } else {
                "vnc"
            };
            if let Some(first) = graphics.first() {
                let rewritten = set_attr_on_open(first, "type", kind);
                Ok(devices.replacen(first, &rewritten, 1))
            } else if channel == DisplayChannel::Spice {
                insert_into_devices(
                    devices,
                    "    <graphics type='spice' autoport='yes' listen='127.0.0.1'>\n      <listen type='address' address='127.0.0.1'/>\n    </graphics>\n",
                )
            } else {
                insert_into_devices(
                    devices,
                    "    <graphics type='vnc' port='-1' autoport='yes' listen='127.0.0.1'>\n      <listen type='address' address='127.0.0.1'/>\n    </graphics>\n",
                )
            }
        }
    }
}

/// Switch sound on or off. The backend only connects the guest to the host;
/// without a sound card the guest has no audio device at all.
fn set_audio(devices: &str, edited: &VmSettings) -> Result<String> {
    let mut updated = devices.to_string();
    if !edited.audio.enabled {
        for tag in ["sound", "audio"] {
            while let Some(block) = first_element(&updated, tag).map(str::to_string) {
                updated = updated.replacen(&block, "", 1);
            }
        }
        return Ok(updated);
    }
    let backend = edited.audio.backend.trim();
    updated = match first_element(&updated, "audio").map(str::to_string) {
        Some(block) => updated.replacen(&block, &set_attr_on_open(&block, "type", backend), 1),
        None => insert_into_devices(
            &updated,
            &format!("    <audio id='1' type='{}'/>\n", escape(backend)),
        )?,
    };
    if first_element(&updated, "sound").is_none() {
        updated = insert_into_devices(
            &updated,
            &format!(
                "    <sound model='{}'/>\n",
                sound_model(edited.system.chipset)
            ),
        )?;
    }
    Ok(updated)
}

fn set_usb_devices(
    devices: &str,
    original: &[AssignedUsbDevice],
    edited: &[AssignedUsbDevice],
) -> Result<String> {
    let mut updated = devices.to_string();
    let existing: Vec<String> = elements(devices, "hostdev")
        .into_iter()
        .filter(|block| attr_of(block, "type").as_deref() == Some("usb"))
        .map(str::to_string)
        .collect();
    for block in &existing {
        let parsed = parse_assigned_usb(block);
        let keep = parsed.iter().any(|device| {
            edited
                .iter()
                .any(|edited_device| edited_device.identity().matches(&device.identity()))
        });
        if !keep {
            updated = updated.replacen(block, "", 1);
        }
    }
    for device in edited {
        let already = original
            .iter()
            .any(|item| item.identity().matches(&device.identity()))
            || parse_assigned_usb(&updated)
                .iter()
                .any(|item| item.identity().matches(&device.identity()));
        if !already {
            updated = insert_into_devices(&updated, &usb_hostdev_xml(device))?;
        }
    }
    Ok(updated)
}

fn usb_hostdev_xml(device: &AssignedUsbDevice) -> String {
    let address = if !device.bus.trim().is_empty() && !device.device.trim().is_empty() {
        format!(
            "\n        <address bus='{}' device='{}'/>",
            escape(device.bus.trim()),
            escape(device.device.trim())
        )
    } else {
        String::new()
    };
    format!(
        "    <hostdev mode='subsystem' type='usb' managed='yes'>\n      <source>\n        <vendor id='{}'/>\n        <product id='{}'/>{address}\n      </source>\n    </hostdev>\n",
        escape(&display_usb_id(&device.vendor_id)),
        escape(&display_usb_id(&device.product_id)),
    )
}

fn set_tpm(devices: &str, original: &TpmSettings, edited: &TpmSettings) -> Result<String> {
    let existing = first_element(devices, "tpm").map(str::to_string);
    match (existing, edited.enabled) {
        (Some(block), false) => Ok(devices.replacen(&block, "", 1)),
        (Some(block), true) => {
            if original.backend == "passthrough" {
                return Ok(devices.to_string());
            }
            let mut updated = set_attr_on_open(&block, "model", edited.model.trim());
            if let Some(backend) = first_element(&updated, "backend") {
                let rewritten = set_attr_on_open(backend, "version", edited.version.trim());
                updated = updated.replacen(backend, &rewritten, 1);
            }
            Ok(devices.replacen(&block, &updated, 1))
        }
        (None, false) => Ok(devices.to_string()),
        (None, true) => insert_into_devices(
            devices,
            &format!(
                "    <tpm model='{}'>\n      <backend type='emulator' version='{}'/>\n    </tpm>\n",
                escape(edited.model.trim()),
                escape(edited.version.trim())
            ),
        ),
    }
}

fn set_balloon(devices: &str, enabled: bool) -> Result<String> {
    let existing = first_element(devices, "memballoon").map(str::to_string);
    let model = if enabled { "virtio" } else { "none" };
    match existing {
        Some(block) => Ok(devices.replacen(&block, &set_attr_on_open(&block, "model", model), 1)),
        None if enabled => insert_into_devices(devices, "    <memballoon model='virtio'/>\n"),
        None => Ok(devices.to_string()),
    }
}

fn set_controller(
    devices: &str,
    kind: &str,
    enabled: bool,
    original: &VmSettings,
) -> Result<String> {
    if !enabled {
        let bus_in_use = original.storage.disks.iter().any(|disk| match kind {
            "scsi" => disk.bus == StorageControllerKind::Scsi,
            "sata" => disk.bus == StorageControllerKind::Sata,
            _ => false,
        }) || (kind == "sata"
            && !(original.storage.iso_path.trim().is_empty()
                && original.storage.driver_iso_path.trim().is_empty()));
        if bus_in_use {
            return Err(Error::InvalidConfig(format!(
                "the {kind} controller is still used by a disk or optical drive"
            )));
        }
    }
    let existing = elements(devices, "controller")
        .into_iter()
        .find(|block| attr_of(block, "type").as_deref() == Some(kind))
        .map(str::to_string);
    match (existing, enabled) {
        (Some(block), false) => Ok(devices.replacen(&block, "", 1)),
        (Some(_), true) | (None, false) => Ok(devices.to_string()),
        (None, true) if kind == "scsi" => insert_into_devices(
            devices,
            "    <controller type='scsi' index='0' model='virtio-scsi'/>\n",
        ),
        (None, true) => insert_into_devices(devices, "    <controller type='sata' index='0'/>\n"),
    }
}

fn set_input(devices: &str, input: &InputSettings) -> Result<String> {
    let mut updated = devices.to_string();
    for block in elements(devices, "input") {
        let kind = attr_of(block, "type").unwrap_or_default();
        if kind == "tablet" || kind == "mouse" {
            updated = updated.replacen(block, "", 1);
        }
    }
    match input.pointing_device.trim() {
        "none" => Ok(updated),
        "usb-tablet" => insert_into_devices(&updated, "    <input type='tablet' bus='usb'/>\n"),
        "virtio-tablet" => {
            insert_into_devices(&updated, "    <input type='tablet' bus='virtio'/>\n")
        }
        "ps2" => insert_into_devices(&updated, "    <input type='mouse' bus='ps2'/>\n"),
        other => Err(Error::InvalidConfig(format!(
            "pointing device {other} is not supported"
        ))),
    }
}

fn set_port_count(devices: &str, tag: &str, count: u32) -> Result<String> {
    let existing: Vec<String> = elements(devices, tag)
        .into_iter()
        .map(str::to_string)
        .collect();
    let mut updated = devices.to_string();
    if existing.len() as u32 > count {
        for block in existing.iter().skip(count as usize) {
            updated = updated.replacen(block, "", 1);
        }
    }
    for index in existing.len() as u32..count {
        updated = insert_into_devices(
            &updated,
            &format!("    <{tag} type='pty'>\n      <target port='{index}'/>\n    </{tag}>\n"),
        )?;
    }
    Ok(updated)
}

fn set_watchdog(devices: &str, watchdog: &WatchdogSettings) -> Result<String> {
    let existing = first_element(devices, "watchdog").map(str::to_string);
    if watchdog.model.trim() == "none" {
        return match existing {
            Some(block) => Ok(devices.replacen(&block, "", 1)),
            None => Ok(devices.to_string()),
        };
    }
    let block = format!(
        "<watchdog model='{}' action='{}'/>",
        escape(watchdog.model.trim()),
        escape(watchdog.action.trim())
    );
    match existing {
        Some(current) => Ok(devices.replacen(&current, &block, 1)),
        None => insert_into_devices(devices, &format!("    {block}\n")),
    }
}

fn set_rng(devices: &str, enabled: bool) -> Result<String> {
    let existing = first_element(devices, "rng").map(str::to_string);
    match (existing, enabled) {
        (Some(block), false) => Ok(devices.replacen(&block, "", 1)),
        (Some(_), true) | (None, false) => Ok(devices.to_string()),
        (None, true) => insert_into_devices(
            devices,
            "    <rng model='virtio'>\n      <backend model='random'>/dev/urandom</backend>\n    </rng>\n",
        ),
    }
}

fn set_timers(xml: &str, timers: &ClockTimerSettings) -> Result<String> {
    let Some(clock) = first_element(xml, "clock") else {
        return insert_before(
            xml,
            "<on_poweroff>",
            &format!(
                "  <clock offset='utc'>\n    <timer name='rtc' tickpolicy='{}'/>\n    <timer name='pit' tickpolicy='{}'/>\n    <timer name='hpet' present='{}'/>\n  </clock>\n",
                escape(&timers.rtc_tickpolicy),
                escape(&timers.pit_tickpolicy),
                if timers.hpet_present { "yes" } else { "no" }
            ),
        );
    };
    let mut updated = clock.to_string();
    for timer in elements(clock, "timer") {
        if matches!(
            attr_of(timer, "name").as_deref(),
            Some("rtc" | "pit" | "hpet")
        ) {
            updated = updated.replacen(timer, "", 1);
        }
    }
    let insertion = format!(
        "    <timer name='rtc' tickpolicy='{}'/>\n    <timer name='pit' tickpolicy='{}'/>\n    <timer name='hpet' present='{}'/>\n",
        escape(&timers.rtc_tickpolicy),
        escape(&timers.pit_tickpolicy),
        if timers.hpet_present { "yes" } else { "no" }
    );
    if updated.trim_end().ends_with("/>") {
        let offset = attr_of(&updated, "offset").unwrap_or_else(|| "utc".into());
        updated = format!("<clock offset='{offset}'>\n{insertion}  </clock>");
    } else {
        updated = insert_before_close(&updated, "clock", &insertion)?;
    }
    Ok(xml.replacen(clock, &updated, 1))
}

fn preserve_tpm_and_nvram(
    original_xml: &str,
    updated_xml: &str,
    original: &VmSettings,
    edited: &VmSettings,
) -> Result<()> {
    if original.advanced.tpm.enabled && edited.advanced.tpm.enabled {
        if let Some(original_tpm) = first_element(original_xml, "tpm") {
            let Some(updated_tpm) = first_element(updated_xml, "tpm") else {
                return Err(preservation_error("the existing TPM device would be lost"));
            };
            if let Some(backend) = first_element(original_tpm, "backend") {
                if original.advanced.tpm.backend == "passthrough" && !updated_tpm.contains(backend)
                {
                    return Err(preservation_error(
                        "the existing TPM passthrough backend would change",
                    ));
                }
                if let Some(source) = first_element(backend, "source") {
                    if !updated_tpm.contains(source)
                        && !original.advanced.tpm.source_path.is_empty()
                        && !updated_xml.contains(&original.advanced.tpm.source_path)
                    {
                        return Err(preservation_error("existing TPM storage would change"));
                    }
                }
            }
        }
    }
    if let (Some(before), Some(after)) = (
        existing_nvram_path(original_xml),
        existing_nvram_path(updated_xml),
    ) {
        // Enrolled keys go into a new file. The old one is not touched.
        if before != after && !edited.system.enroll_secure_boot_keys {
            return Err(preservation_error(
                "the existing firmware variable file path would change",
            ));
        }
    }
    Ok(())
}

fn set_optional_child_text(xml: &str, tag: &str, value: &str) -> Result<String> {
    if value.is_empty() {
        if let Some(block) = first_top_level(xml, tag) {
            return Ok(xml.replacen(block, "", 1));
        }
        return Ok(xml.to_string());
    }
    set_child_text(xml, tag, value)
}

fn set_child_text(xml: &str, tag: &str, value: &str) -> Result<String> {
    if let Some(block) = first_top_level(xml, tag).or_else(|| first_element(xml, tag)) {
        let replacement = set_inner_text(block, value)?;
        return Ok(xml.replacen(block, &replacement, 1));
    }
    insert_before(
        xml,
        "<uuid>",
        &format!("  <{tag}>{}</{tag}>\n", escape(value)),
    )
    .or_else(|_| {
        insert_before(
            xml,
            "<memory",
            &format!("  <{tag}>{}</{tag}>\n", escape(value)),
        )
    })
}

fn set_inner_text(block: &str, value: &str) -> Result<String> {
    if block.trim_end().ends_with("/>") {
        let tag = block
            .trim_start()
            .trim_start_matches('<')
            .split(|ch: char| ch.is_ascii_whitespace() || ch == '/' || ch == '>')
            .next()
            .unwrap_or("value");
        let open = block.trim_end().trim_end_matches("/>").trim_end();
        return Ok(format!("{open}>{}</{tag}>", escape(value)));
    }
    let Some(start) = block.find('>') else {
        return Err(Error::InvalidConfig(
            "domain XML has a malformed element".into(),
        ));
    };
    let Some(end) = block.rfind("</") else {
        return Err(Error::InvalidConfig(
            "domain XML has a malformed element".into(),
        ));
    };
    if end < start {
        return Err(Error::InvalidConfig(
            "domain XML has a malformed element".into(),
        ));
    }
    Ok(format!(
        "{}{}{}",
        &block[..=start],
        escape(value),
        &block[end..]
    ))
}

pub(crate) fn insert_before_close(block: &str, tag: &str, insertion: &str) -> Result<String> {
    let close = format!("</{tag}>");
    if let Some(index) = block.rfind(&close) {
        let mut updated = block.to_string();
        updated.insert_str(index, insertion);
        Ok(updated)
    } else if block.trim_end().ends_with("/>") {
        let open = block.trim_end().trim_end_matches("/>").trim_end();
        Ok(format!("{open}>\n{insertion}    </{tag}>"))
    } else {
        Err(Error::InvalidConfig(format!(
            "domain XML has a malformed <{tag}> block"
        )))
    }
}

fn insert_before(xml: &str, marker: &str, insertion: &str) -> Result<String> {
    let Some(index) = xml.find(marker) else {
        return Err(Error::InvalidConfig(format!(
            "domain XML is missing {marker}"
        )));
    };
    let mut updated = xml.to_string();
    updated.insert_str(index, insertion);
    Ok(updated)
}

pub(crate) fn insert_into_devices(devices: &str, insertion: &str) -> Result<String> {
    if insertion.is_empty() {
        return Ok(devices.to_string());
    }
    if let Some(index) = devices.rfind("</devices>") {
        let mut updated = devices.to_string();
        updated.insert_str(index, insertion);
        Ok(updated)
    } else {
        Err(Error::InvalidConfig(
            "domain XML has a malformed <devices> block".into(),
        ))
    }
}

fn without_attr_on_open(block: &str, attr: &str) -> String {
    let open_end = block.find('>').unwrap_or(block.len());
    let (open, rest) = block.split_at(open_end);
    format!("{}{rest}", crate::portability::strip_attr(open, attr))
}

fn set_attr_on_open(block: &str, attr: &str, value: &str) -> String {
    let Some(open_end) = block.find('>') else {
        return block.to_string();
    };
    let open = &block[..open_end];
    let rest = &block[open_end..];
    for quote in ['\'', '"'] {
        let key = format!("{attr}={quote}");
        if let Some(start) = find_attr(open, &key) {
            let value_start = start + key.len();
            if let Some(end) = open[value_start..].find(quote) {
                let mut updated = String::new();
                updated.push_str(&open[..value_start]);
                updated.push_str(&escape(value));
                updated.push_str(&open[value_start + end..]);
                updated.push_str(rest);
                return updated;
            }
        }
    }
    let insert_at = if open.ends_with('/') {
        open.len() - 1
    } else {
        open.len()
    };
    format!(
        "{} {attr}='{}'{}{}",
        &open[..insert_at],
        escape(value),
        &open[insert_at..],
        rest
    )
}

fn first_top_level<'a>(xml: &'a str, tag: &str) -> Option<&'a str> {
    let domain_start = xml.find("<domain")?;
    let devices = xml.find("<devices").unwrap_or(xml.len());
    let region = &xml[domain_start..devices];
    let found = first_element(region, tag)?;
    let offset = region.find(found)?;
    Some(&xml[domain_start + offset..domain_start + offset + found.len()])
}

pub(crate) fn child_text(xml: &str, tag: &str) -> Option<String> {
    first_top_level(xml, tag)
        .or_else(|| first_element(xml, tag))
        .and_then(inner_of)
}

fn child_text_in(xml: &str, tag: &str) -> Option<String> {
    first_element(xml, tag).and_then(inner_of)
}

fn inner_of(block: &str) -> Option<String> {
    let start = block.find('>')? + 1;
    let end = block.rfind("</")?;
    if end < start {
        return Some(String::new());
    }
    Some(block[start..end].trim().to_string())
}

pub(crate) fn attr_of(block: &str, attr: &str) -> Option<String> {
    let open_end = block.find('>')?;
    let open = &block[..open_end];
    for quote in ['"', '\''] {
        let key = format!("{attr}={quote}");
        if let Some(start) = find_attr(open, &key) {
            let rest = &open[start + key.len()..];
            if let Some(end) = rest.find(quote) {
                return Some(rest[..end].to_string());
            }
        }
    }
    None
}

fn find_attr(open: &str, key: &str) -> Option<usize> {
    let mut search = open;
    let mut offset = 0;
    while let Some(index) = search.find(key) {
        let absolute = offset + index;
        let boundary = absolute == 0
            || open.as_bytes()[absolute - 1].is_ascii_whitespace()
            || open.as_bytes()[absolute - 1] == b'<';
        if boundary {
            return Some(absolute);
        }
        offset = absolute + 1;
        search = &open[offset..];
    }
    None
}

pub(crate) fn first_element<'a>(xml: &'a str, tag: &str) -> Option<&'a str> {
    elements(xml, tag).into_iter().next()
}

pub(crate) fn elements<'a>(xml: &'a str, tag: &str) -> Vec<&'a str> {
    let mut found = Vec::new();
    let open = format!("<{tag}");
    let close = format!("</{tag}>");
    let mut rest = xml;
    while let Some(start) = rest.find(&open) {
        let after = &rest[start + open.len()..];
        let next = after.chars().next().unwrap_or('\0');
        if !(next == '>' || next == '/' || next.is_ascii_whitespace()) {
            rest = &rest[start + 1..];
            continue;
        }
        let from_tag = &rest[start..];
        if let Some(self_end) = from_tag.find("/>") {
            if from_tag.find('>').is_some_and(|gt| self_end < gt) {
                found.push(&from_tag[..=self_end + 1]);
                rest = &from_tag[self_end + 2..];
                continue;
            }
        }
        if let Some(end) = from_tag.find(&close) {
            found.push(&from_tag[..end + close.len()]);
            rest = &from_tag[end + close.len()..];
        } else {
            break;
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use veyron_core::ids::VmId;

    const GUEST: &str = r#"
<domain type='kvm'>
  <name>demo</name>
  <uuid>11111111-1111-1111-1111-111111111111</uuid>
  <description>original</description>
  <metadata>
    <veyron:assignment xmlns:veyron='https://veyron.local/ns/assignment/1.0'>
      <gpu mode='emulated' adapter='virtio' binding='deferred'>
      </gpu>
    </veyron:assignment>
  </metadata>
  <memory unit='KiB'>1048576</memory>
  <currentMemory unit='KiB'>1048576</currentMemory>
  <vcpu placement='static'>2</vcpu>
  <os>
    <type arch='x86_64' machine='q35'>hvm</type>
    <boot dev='hd'/>
  </os>
  <cpu mode='host-passthrough' check='none'/>
  <clock offset='utc'/>
  <on_poweroff>destroy</on_poweroff>
  <on_reboot>restart</on_reboot>
  <on_crash>destroy</on_crash>
  <devices>
    <emulator>/usr/bin/qemu-system-x86_64</emulator>
    <disk type='file' device='disk'>
      <driver name='qemu' type='qcow2'/>
      <source file='/tmp/demo.qcow2'/>
      <target dev='vda' bus='virtio'/>
    </disk>
    <controller type='usb' index='0' model='qemu-xhci'/>
    <interface type='user'>
      <model type='virtio'/>
    </interface>
    <graphics type='spice' autoport='yes'/>
    <audio id='1' type='spice'/>
    <video><model type='virtio' heads='1'/></video>
    <hostdev mode='subsystem' type='pci' managed='yes'>
      <source>
        <address domain='0x0000' bus='0x02' slot='0x00' function='0x0'/>
      </source>
    </hostdev>
    <watchdog model='itco' action='reset'/>
  </devices>
</domain>
"#;

    #[test]
    fn a_disk_moves_to_another_bus_without_its_old_place() {
        let guest = GUEST.replace(
            "<target dev='vda' bus='virtio'/>\n    </disk>",
            "<target dev='vda' bus='virtio'/>\n      <address type='pci' domain='0x0000' bus='0x03' slot='0x00' function='0x0'/>\n    </disk>\n    <disk type='file' device='cdrom'>\n      <source file='/isos/windows.iso'/>\n      <target dev='sda' bus='sata'/>\n    </disk>",
        );
        let original = parse_settings(&guest, VmId::new("x")).unwrap();
        assert_eq!(original.storage.iso_path, "/isos/windows.iso");
        assert_eq!(original.storage.driver_iso_path, "");
        let mut edited = original.clone();
        edited.storage.disks[0].bus = StorageControllerKind::Sata;
        let xml = apply_settings(&guest, &original, &edited, None, None, true).unwrap();
        assert!(xml.contains("<target dev='sdb' bus='sata'/>"), "{xml}");
        assert!(xml.contains("<target dev='sda' bus='sata'/>"));
        assert!(!xml.contains("bus='0x03'"));
        assert!(xml.contains("bus='0x02'"), "the GPU keeps its address");
    }

    #[test]
    fn discs_with_drivers_are_recognized() {
        let drive = |path: &str, name: &str, more: &str| {
            format!("    <disk type='file' device='cdrom'>\n      <source file='{path}'/>\n      <target dev='{name}' bus='sata'/>{more}\n    </disk>\n")
        };
        let with =
            |drives: &str| GUEST.replace("    <controller", &format!("{drives}    <controller"));
        let read = |drives: &str| {
            let storage = parse_settings(&with(drives), VmId::new("x"))
                .unwrap()
                .storage;
            (storage.iso_path, storage.driver_iso_path)
        };
        let pair = |iso: &str, drivers: &str| (iso.to_string(), drivers.to_string());
        let windows = drive("/a/virtio-win/w.iso", "sda", "");
        let named = drive("/a/VirtIO-win-0.1.302.iso", "sdb", "");
        assert_eq!(
            read(&format!("{windows}{named}")),
            pair("/a/virtio-win/w.iso", "/a/VirtIO-win-0.1.302.iso")
        );
        let marked = drive("/a/d.iso", "sdb", "<alias name='ua-veyron-drivers'/>");
        assert_eq!(
            read(&format!("{windows}{marked}")),
            pair("/a/virtio-win/w.iso", "/a/d.iso")
        );
        assert_eq!(read(&marked), pair("", "/a/d.iso"));
        assert_eq!(read(""), pair("", ""));
    }

    #[test]
    fn parse_reads_supported_and_unsupported_settings() {
        let settings =
            parse_settings(GUEST, VmId::new("11111111-1111-1111-1111-111111111111")).unwrap();
        assert_eq!(settings.general.name, "demo");
        assert_eq!(settings.system.memory_mib, 1024);
        assert_eq!(settings.system.vcpus, 2);
        assert_eq!(settings.display.channel, DisplayChannel::Spice);
        assert_eq!(settings.display.video_adapter, "virtio");
        assert_eq!(settings.display.heads, 1);
        assert!(settings
            .unsupported
            .iter()
            .any(|item| item.label == "GPU assignment"));
        assert!(settings
            .unsupported
            .iter()
            .any(|item| item.value.contains("/tmp/demo.qcow2")));
    }

    #[test]
    fn enabling_audio_gives_the_guest_a_sound_card() {
        let id = VmId::new("11111111-1111-1111-1111-111111111111");
        // libvirt adds an audio backend even to guests without a sound card.
        let silent = GUEST;
        let original = parse_settings(silent, id.clone()).unwrap();
        assert!(!original.audio.enabled);
        let mut edited = original.clone();
        edited.audio.enabled = true;
        let loud = apply_settings(silent, &original, &edited, None, None, true).unwrap();
        assert!(loud.contains("<sound model='ich9'/>"), "{loud}");
        assert!(loud.contains("<audio id='1' type='spice'/>"), "{loud}");

        let original = parse_settings(&loud, id).unwrap();
        let mut edited = original.clone();
        edited.audio.enabled = false;
        let muted = apply_settings(&loud, &original, &edited, None, None, true).unwrap();
        assert!(!muted.contains("<sound") && !muted.contains("<audio"));
    }

    #[test]
    fn edit_preserves_unknown_xml_and_hostdev() {
        let id = VmId::new("11111111-1111-1111-1111-111111111111");
        let original = parse_settings(GUEST, id).unwrap();
        let mut edited = original.clone();
        edited.system.memory_mib = 2048;
        edited.general.description = "updated".into();
        edited.display.channel = DisplayChannel::Vnc;
        let xml = apply_settings(GUEST, &original, &edited, None, None, true).unwrap();
        assert!(xml.contains("<memory unit='KiB'>2097152</memory>"));
        assert!(xml.contains("<description>updated</description>"));
        assert!(xml.contains("graphics type='vnc'"));
        assert!(xml.contains("<watchdog model='itco' action='reset'/>"));
        assert!(xml.contains("bus='0x02' slot='0x00'"));
        assert!(xml.contains("veyron:assignment"));
        assert!(xml.contains("/tmp/demo.qcow2"));
        assert!(xml.contains("<vcpu placement='static'>2</vcpu>"));
        assert!(xml.contains("<cpu mode='host-passthrough' check='none'/>"));
        assert!(xml.contains("graphics type='vnc'"));
        assert!(xml.contains("autoport='yes'"));
        preserve_unsupported(GUEST, &xml).unwrap();
    }

    #[test]
    fn offline_virtual_nvme_bus_edit_preserves_disk_paths_and_adds_controller() {
        let id = VmId::new("11111111-1111-1111-1111-111111111111");
        let original = parse_settings(GUEST, id.clone()).unwrap();
        let mut edited = original.clone();
        edited.storage.disks[0].bus = StorageControllerKind::Nvme;
        let nvme = apply_settings(GUEST, &original, &edited, None, None, true).unwrap();
        assert!(nvme.contains("source file='/tmp/demo.qcow2'"));
        assert!(nvme.contains("target dev='nvme0n1' bus='nvme'"));
        assert!(nvme.contains("<controller type='nvme' index='0'>"));
        assert!(nvme.contains("<serial>VY111111111111111111</serial>"));
        assert!(nvme.contains("<hostdev"));
        assert_eq!(
            parse_settings(&nvme, id.clone()).unwrap().storage.disks[0].bus,
            StorageControllerKind::Nvme
        );

        edited.storage.disks[0].bus = StorageControllerKind::Virtio;
        let restored = apply_settings(
            &nvme,
            &parse_settings(&nvme, id.clone()).unwrap(),
            &edited,
            None,
            None,
            true,
        )
        .unwrap();
        assert!(restored.contains("source file='/tmp/demo.qcow2'"));
        assert!(restored.contains("target dev='vda' bus='virtio'"));
        assert!(!restored.contains("<controller type='nvme'"));
        assert!(restored.contains("<hostdev"));
    }

    #[test]
    fn network_mac_edit_preserves_unknown_interface_xml() {
        let xml = GUEST.replace(
            "<interface type='user'>\n      <model type='virtio'/>\n    </interface>",
            "<interface type='user'>\n      <mac address='52:54:00:12:34:56'/>\n      <model type='virtio'/>\n      <alias name='net0'/>\n    </interface>",
        );
        let id = VmId::new("11111111-1111-1111-1111-111111111111");
        let original = parse_settings(&xml, id).unwrap();
        let mut edited = original.clone();
        edited.network.interfaces[0].mac_address = "52:54:00:65:43:21".into();
        let updated = apply_settings(&xml, &original, &edited, None, None, true).unwrap();
        assert!(updated.contains("52:54:00:65:43:21"));
        assert!(updated.contains("<alias name='net0'/>"));
        assert!(updated.contains("<watchdog model='itco' action='reset'/>"));
    }

    #[test]
    fn vcpu_edit_keeps_placement_attribute() {
        let id = VmId::new("11111111-1111-1111-1111-111111111111");
        let original = parse_settings(GUEST, id).unwrap();
        let mut edited = original.clone();
        edited.system.vcpus = 4;
        edited.system.cores = 4;
        let xml = apply_settings(GUEST, &original, &edited, None, None, true).unwrap();
        assert!(xml.contains("<vcpu placement='static'>4</vcpu>"));
        assert!(xml.contains("topology sockets='1' cores='4' threads='1'"));
    }

    #[test]
    fn display_video_memory_heads_and_resolution_round_trip() {
        let xml = GUEST.replace(
            "<video><model type='virtio' heads='1'/></video>",
            "<video><model type='virtio' heads='1' vram='16384'/><resolution x='1280' y='800'/></video>",
        );
        let id = VmId::new("11111111-1111-1111-1111-111111111111");
        let original = parse_settings(&xml, id).unwrap();
        assert_eq!(original.display.vram_kib, Some(16384));
        assert_eq!(original.display.width, Some(1280));
        let mut edited = original.clone();
        edited.display.video_adapter = "qxl".into();
        edited.display.heads = 2;
        edited.display.vram_kib = Some(32768);
        edited.display.width = Some(1920);
        edited.display.height = Some(1080);
        let updated = apply_settings(&xml, &original, &edited, None, None, true).unwrap();
        assert!(updated.contains("type='qxl'"));
        assert!(updated.contains("heads='2'"));
        assert!(updated.contains("vram='32768'"));
        assert!(updated.contains("x='1920'"));
        assert!(updated.contains("<watchdog model='itco' action='reset'/>"));
        let cirrus = GUEST.replace("type='virtio'", "type='cirrus'");
        let parsed =
            parse_settings(&cirrus, VmId::new("11111111-1111-1111-1111-111111111111")).unwrap();
        assert_eq!(parsed.display.video_adapter, "cirrus");
        let unchanged = apply_settings(&cirrus, &parsed, &parsed, None, None, true).unwrap();
        assert!(unchanged.contains("type='cirrus'"));
    }

    #[test]
    fn usb_tpm_and_hardware_round_trip_preserve_unknown_xml() {
        let xml = GUEST
            .replace(
                "<clock offset='utc'/>",
                "<clock offset='utc'><timer name='rtc' tickpolicy='catchup'/></clock>",
            )
            .replace(
                "<watchdog model='itco' action='reset'/>",
                "<watchdog model='itco' action='reset'/>\n    <memballoon model='virtio'/>\n    <tpm model='tpm-crb'>\n      <backend type='emulator' version='2.0'>\n        <source path='/var/lib/libvirt/swtpm/demo'/>\n      </backend>\n    </tpm>",
            );
        let id = VmId::new("11111111-1111-1111-1111-111111111111");
        let original = parse_settings(&xml, id).unwrap();
        assert_eq!(original.advanced.watchdog.model, "itco");
        assert!(original.system.ballooning);
        assert_eq!(
            original.advanced.tpm.source_path,
            "/var/lib/libvirt/swtpm/demo"
        );
        let mut edited = original.clone();
        edited.usb.devices.push(AssignedUsbDevice {
            vendor_id: "0x04d9".into(),
            product_id: "0xa2d0".into(),
            bus: "3".into(),
            device: "4".into(),
            manufacturer: "E-Signal".into(),
            product: "Mouse".into(),
        });
        edited.advanced.rng = true;
        edited.advanced.serial_ports = 1;
        edited.advanced.input.pointing_device = "usb-tablet".into();
        edited.system.cpu_pins = vec![CpuPin {
            vcpu: 0,
            cpuset: "0".into(),
        }];
        edited.advanced.tpm.model = "tpm-tis".into();
        let updated = apply_settings(&xml, &original, &edited, None, None, true).unwrap();
        assert!(updated.contains("vendor id='0x04d9'"));
        assert!(updated.contains("product id='0xa2d0'"));
        assert!(updated.contains("/var/lib/libvirt/swtpm/demo"));
        assert!(updated.contains("model='tpm-tis'"));
        assert!(updated.contains("<rng model='virtio'>"));
        assert!(updated.contains("<serial type='pty'>"));
        assert!(updated.contains("vcpupin vcpu='0' cpuset='0'"));
        assert!(updated.contains("bus='0x02' slot='0x00'"));
        assert!(updated.contains("veyron:assignment"));
        assert!(updated.contains("/tmp/demo.qcow2"));
        preserve_unsupported(&xml, &updated).unwrap();
        let reloaded =
            parse_settings(&updated, VmId::new("11111111-1111-1111-1111-111111111111")).unwrap();
        assert_eq!(reloaded.usb.devices.len(), 1);
        assert_eq!(reloaded.advanced.serial_ports, 1);
        assert!(reloaded.advanced.rng);
        assert_eq!(
            reloaded.advanced.tpm.source_path,
            "/var/lib/libvirt/swtpm/demo"
        );
    }

    #[test]
    fn disabling_tpm_removes_the_device_without_rewriting_storage_path() {
        let xml = GUEST.replace(
            "<watchdog model='itco' action='reset'/>",
            "<tpm model='tpm-crb'>\n      <backend type='emulator' version='2.0'>\n        <source path='/var/lib/libvirt/swtpm/demo'/>\n      </backend>\n    </tpm>\n    <watchdog model='itco' action='reset'/>",
        );
        let id = VmId::new("11111111-1111-1111-1111-111111111111");
        let original = parse_settings(&xml, id).unwrap();
        let mut edited = original.clone();
        edited.advanced.tpm.enabled = false;
        let updated = apply_settings(&xml, &original, &edited, None, None, true).unwrap();
        assert!(!updated.contains("<tpm"));
        assert!(updated.contains("<watchdog model='itco' action='reset'/>"));
        assert!(updated.contains("bus='0x02' slot='0x00'"));
    }

    #[test]
    fn firmware_change_keeps_existing_nvram_path() {
        let xml = GUEST.replace(
            "<os>\n    <type arch='x86_64' machine='q35'>hvm</type>\n    <boot dev='hd'/>\n  </os>",
            "<os>\n    <type arch='x86_64' machine='q35'>hvm</type>\n    <loader readonly='yes' secure='no' type='pflash'>/usr/share/edk2/x64/OVMF_CODE.4m.fd</loader>\n    <nvram template='/usr/share/edk2/x64/OVMF_VARS.4m.fd'>/tmp/demo_VARS.fd</nvram>\n    <boot dev='hd'/>\n  </os>",
        );
        let id = VmId::new("11111111-1111-1111-1111-111111111111");
        let original = parse_settings(&xml, id).unwrap();
        assert_eq!(original.system.firmware, FirmwareKind::Uefi);
        let mut edited = original.clone();
        edited.general.description = "nvram stays".into();
        let updated = apply_settings(&xml, &original, &edited, None, None, true).unwrap();
        assert!(updated.contains("/tmp/demo_VARS.fd"));
        let files = FirmwareFiles {
            loader: "/usr/share/edk2/x64/OVMF_CODE.secboot.4m.fd".into(),
            vars_template: "/usr/share/edk2/x64/OVMF_VARS.4m.fd".into(),
            secure_boot: true,
        };
        edited.system.firmware = FirmwareKind::UefiSecureBoot;
        let switched = apply_settings(
            &xml,
            &original,
            &edited,
            Some(&files),
            Some("/tmp/demo_VARS.fd"),
            true,
        )
        .unwrap();
        assert!(switched.contains("secure='yes'"));
        assert!(switched.contains("/tmp/demo_VARS.fd"));
        assert!(switched.contains("<smm state='on'/>"));
        preserve_tpm_and_nvram(&xml, &switched, &original, &edited).unwrap();
    }

    #[test]
    fn incomplete_xml_is_refused() {
        let error = parse_settings("<name>demo</name>", VmId::new("x")).unwrap_err();
        assert!(matches!(error, Error::InvalidConfig(_)));
    }

    #[test]
    fn guest_sleep_is_read_changed_and_otherwise_left_alone() {
        assert!(guest_sleep(GUEST));
        let original = parse_settings(GUEST, VmId::new("a")).unwrap();
        let mut edited = original.clone();
        let save = |xml: &str, original: &VmSettings, edited: &VmSettings| {
            apply_settings(xml, original, edited, None, None, false).unwrap()
        };
        assert!(!save(GUEST, &original, &edited).contains("<pm>"));
        edited.advanced.guest_sleep = false;
        let off = save(GUEST, &original, &edited);
        assert!(!guest_sleep(&off));
        assert!(off.contains("<suspend-to-mem enabled='no'/>"));
        assert_eq!(
            off.replace(&format!("{}\n  ", guest_sleep_xml(false)), ""),
            GUEST
        );
        let on = save(&off, &edited, &original);
        assert!(guest_sleep(&on));
        assert_eq!(on.matches("<pm>").count(), 1);
        assert!(guest_sleep(&off.replacen("'no'", "'yes'", 1)));
    }
}
