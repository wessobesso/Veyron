use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::gpu::assignment::GpuAssignment;
use crate::gpu::device::GpuRole;
use crate::ids::{PciAddress, VmId};
use crate::store::{config_dir, ensure_dir, write_atomic};
use crate::vm::config::{
    BootDevice, Chipset, CpuConfig, DiskFormat, DisplayChannel, FirmwareKind, MemoryConfig,
    NetworkAttachment, NetworkConfig, NetworkModel, StorageControllerKind, UsbController, VmConfig,
};
use crate::vm::create::{validate_machine_name, DiskCreateSpec, VmCreateRequest};
use crate::vm::settings::VmSettings;

/// Reusable virtual machine configuration stored independently of libvirt domains.
///
/// Templates never include TPM state, NVRAM contents, credentials, disk images,
/// or MAC addresses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VmTemplate {
    pub id: String,
    pub name: String,
    pub description: String,
    pub os_type: String,
    pub workload: String,
    pub firmware: String,
    pub chipset: String,
    pub sockets: u16,
    pub cores: u16,
    pub threads: u16,
    pub host_passthrough: bool,
    pub memory_mib: u32,
    pub disk_size_gib: u32,
    pub disk_format: String,
    pub disk_bus: String,
    pub network_attachment: String,
    pub network_model: String,
    pub network_source: String,
    pub usb: String,
    pub audio: bool,
    pub tpm_device: bool,
    pub display: String,
    pub gpu_mode: String,
    pub gpu_adapter: String,
    pub gpu_devices: Vec<String>,
    pub boot_order: Vec<String>,
}

/// Disk size used when the size of the source disk is unknown.
pub const DEFAULT_DISK_SIZE_GIB: u32 = 32;
/// Largest disk size a template can ask for.
pub const MAX_DISK_SIZE_GIB: u32 = 16384;

/// Round a disk capacity up to whole GiB, within the limits of a template.
pub fn disk_size_gib(capacity_bytes: u64) -> u32 {
    if capacity_bytes == 0 {
        return DEFAULT_DISK_SIZE_GIB;
    }
    capacity_bytes
        .div_ceil(1 << 30)
        .min(u64::from(MAX_DISK_SIZE_GIB)) as u32
}

impl VmTemplate {
    pub fn validate(&self) -> Result<()> {
        validate_machine_name(&self.name).map_err(|error| match error {
            Error::InvalidConfig(detail) => Error::InvalidConfig(format!("template {detail}")),
            other => other,
        })?;
        if self.sockets == 0 || self.cores == 0 || self.threads == 0 {
            return Err(Error::InvalidConfig(
                "template CPU topology must provide at least one vCPU".into(),
            ));
        }
        if self.memory_mib < 256 {
            return Err(Error::InvalidConfig(
                "template memory must be at least 256 MiB".into(),
            ));
        }
        if self.disk_size_gib == 0 {
            return Err(Error::InvalidConfig(
                "template disk size must be at least 1 GiB".into(),
            ));
        }
        if self.disk_size_gib > MAX_DISK_SIZE_GIB {
            return Err(Error::InvalidConfig(format!(
                "template disk size must be at most {MAX_DISK_SIZE_GIB} GiB"
            )));
        }
        match self.disk_format.as_str() {
            "qcow2" | "raw" => {}
            _ => {
                return Err(Error::InvalidConfig(
                    "template disks must use qcow2 or raw format".into(),
                ))
            }
        }
        firmware_from_label(&self.firmware)?;
        chipset_from_label(&self.chipset)?;
        Ok(())
    }

    pub fn vcpu_count(&self) -> u32 {
        u32::from(self.sockets) * u32::from(self.cores) * u32::from(self.threads)
    }

    pub fn disk_format(&self) -> DiskFormat {
        if self.disk_format == "raw" {
            DiskFormat::Raw
        } else {
            DiskFormat::Qcow2
        }
    }

    pub fn to_config(&self, id: VmId, name: &str) -> Result<VmConfig> {
        self.validate()?;
        validate_machine_name(name)?;
        let mut config = VmConfig::new(id, name);
        config.description = self.description.clone();
        config.os_type = self.os_type.clone();
        config.firmware = firmware_from_label(&self.firmware)?;
        config.chipset = chipset_from_label(&self.chipset)?;
        config.cpu = CpuConfig {
            sockets: self.sockets,
            cores: self.cores,
            threads: self.threads,
            host_passthrough: self.host_passthrough,
        };
        config.memory = MemoryConfig {
            size_mib: self.memory_mib,
            ballooning: false,
        };
        config.networks = vec![NetworkConfig {
            attachment: attachment_from_label(&self.network_attachment),
            model: model_from_label(&self.network_model),
            bridge: if self.network_source.trim().is_empty() {
                None
            } else {
                Some(self.network_source.clone())
            },
            mac_address: None,
        }];
        config.usb = usb_from_label(&self.usb);
        config.audio = self.audio;
        config.tpm = self.tpm_device;
        config.display = display_from_label(&self.display);
        config.gpu = gpu_from_template(self);
        config.host_pci_devices = config.gpu.host_devices.clone();
        config.boot_order = boot_from_labels(&self.boot_order);
        config.disks = vec![crate::vm::config::DiskConfig {
            path: String::new(),
            format: self.disk_format(),
            controller: bus_from_label(&self.disk_bus),
            bootable: true,
            readonly: false,
        }];
        Ok(config)
    }

    pub fn create_request(&self, name: &str) -> Result<VmCreateRequest> {
        let config = self.to_config(crate::vm::fresh_vm_id(), name)?;
        let mut request = VmCreateRequest::new(config);
        request.disk = DiskCreateSpec {
            size_gib: self.disk_size_gib,
            format: self.disk_format(),
        };
        Ok(request)
    }
}

/// Confirmed request to delete a stored template.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeleteTemplateRequest {
    pub id: String,
    pub confirmed: bool,
}

impl DeleteTemplateRequest {
    pub fn validate(&self) -> Result<()> {
        if !self.confirmed {
            return Err(Error::TemplateDeleteConfirmationRequired);
        }
        if self.id.trim().is_empty() {
            return Err(Error::InvalidConfig("template id must not be empty".into()));
        }
        Ok(())
    }
}

pub fn templates_dir() -> Result<PathBuf> {
    Ok(config_dir()?.join("templates"))
}

pub fn list_templates() -> Result<Vec<VmTemplate>> {
    let dir = templates_dir()?;
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut templates = Vec::new();
    let entries = fs::read_dir(&dir)
        .map_err(|err| Error::InvalidConfig(format!("could not list templates: {err}")))?;
    for entry in entries {
        let entry = entry.map_err(|err| {
            Error::InvalidConfig(format!("could not read a template entry: {err}"))
        })?;
        let path = entry.path();
        if path.extension().and_then(|value| value.to_str()) != Some("json") {
            continue;
        }
        templates.push(load_template_file(&path)?);
    }
    templates.sort_by(|left, right| left.name.to_lowercase().cmp(&right.name.to_lowercase()));
    Ok(templates)
}

pub fn load_template(id: &str) -> Result<VmTemplate> {
    load_template_file(&template_path(id)?)
}

pub fn save_template(template: &VmTemplate) -> Result<()> {
    template.validate()?;
    reject_sensitive_fields(template)?;
    let path = template_path(&template.id)?;
    reject_duplicate_name(template, &path)?;
    let dir = templates_dir()?;
    ensure_dir(&dir)?;
    let json = serde_json::to_string_pretty(template)
        .map_err(|err| Error::InvalidConfig(format!("could not serialize template: {err}")))?;
    write_atomic(&path, &json)
}

/// Names are compared without case, as they are sorted and shown side by side.
///
/// Templates that already shared a name before this check can still be edited
/// as long as the name itself does not change.
fn reject_duplicate_name(template: &VmTemplate, path: &std::path::Path) -> Result<()> {
    let name = template.name.trim().to_lowercase();
    if path.is_file()
        && load_template_file(path).is_ok_and(|stored| stored.name.trim().to_lowercase() == name)
    {
        return Ok(());
    }
    let Ok(entries) = fs::read_dir(templates_dir()?) else {
        return Ok(());
    };
    let taken = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|other| other != path && other.extension().is_some_and(|ext| ext == "json"))
        // An unreadable file must not block every other template.
        .filter_map(|other| load_template_file(&other).ok())
        .find(|other| other.name.trim().to_lowercase() == name);
    match taken {
        Some(other) => Err(Error::AlreadyExists(format!(
            "a template named {} already exists; choose another name",
            other.name
        ))),
        None => Ok(()),
    }
}

pub fn delete_template(request: &DeleteTemplateRequest) -> Result<()> {
    request.validate()?;
    let path = template_path(&request.id)?;
    if !path.is_file() {
        return Err(Error::NotFound(format!(
            "template {} was not found",
            request.id
        )));
    }
    fs::remove_file(&path)
        .map_err(|err| Error::InvalidConfig(format!("could not delete template: {err}")))
}

pub fn template_from_settings(
    settings: &VmSettings,
    name: &str,
    workload: &str,
    disk_size_gib: u32,
) -> Result<VmTemplate> {
    let disk = settings.storage.disks.first();
    let network = settings.network.interfaces.first();
    let template = VmTemplate {
        id: uuid::Uuid::new_v4().to_string(),
        name: name.trim().to_string(),
        description: settings.general.description.clone(),
        os_type: "other".into(),
        workload: if workload.trim().is_empty() {
            "general".into()
        } else {
            workload.trim().to_string()
        },
        firmware: firmware_label(settings.system.firmware).into(),
        chipset: chipset_label(settings.system.chipset).into(),
        sockets: settings.system.sockets.max(1),
        cores: settings.system.cores.max(1),
        threads: settings.system.threads.max(1),
        host_passthrough: settings.system.host_passthrough,
        memory_mib: settings.system.memory_mib.max(256),
        disk_size_gib,
        disk_format: disk
            .map(|item| match item.format {
                DiskFormat::Raw => "raw",
                _ => "qcow2",
            })
            .unwrap_or("qcow2")
            .into(),
        disk_bus: disk
            .map(|item| bus_label(item.bus))
            .unwrap_or("virtio")
            .into(),
        network_attachment: network
            .map(|item| attachment_label(item.attachment))
            .unwrap_or("nat")
            .into(),
        network_model: network
            .map(|item| model_label(item.model))
            .unwrap_or("virtio")
            .into(),
        network_source: network.map(|item| item.source.clone()).unwrap_or_default(),
        usb: usb_label(settings.usb.controller).into(),
        audio: settings.audio.enabled,
        tpm_device: settings.advanced.tpm.enabled,
        display: display_label(settings.display.channel).into(),
        gpu_mode: "emulated".into(),
        gpu_adapter: settings.display.video_adapter.clone(),
        gpu_devices: Vec::new(),
        boot_order: settings
            .system
            .boot_order
            .iter()
            .map(|device| boot_label(*device).to_string())
            .collect(),
    };
    template.validate()?;
    Ok(template)
}

pub fn template_from_config(
    config: &VmConfig,
    name: &str,
    workload: &str,
    disk_size_gib: u32,
) -> Result<VmTemplate> {
    validate_machine_name(name)?;
    let disk = config.disks.iter().find(|disk| !disk.readonly);
    let network = config.networks.first();
    let template = VmTemplate {
        id: uuid::Uuid::new_v4().to_string(),
        name: name.trim().to_string(),
        description: config.description.clone(),
        os_type: config.os_type.clone(),
        workload: if workload.trim().is_empty() {
            "general".into()
        } else {
            workload.trim().to_string()
        },
        firmware: firmware_label(config.firmware).into(),
        chipset: chipset_label(config.chipset).into(),
        sockets: config.cpu.sockets.max(1),
        cores: config.cpu.cores.max(1),
        threads: config.cpu.threads.max(1),
        host_passthrough: config.cpu.host_passthrough,
        memory_mib: config.memory.size_mib.max(256),
        disk_size_gib: disk_size_gib.max(1),
        disk_format: disk
            .map(|item| match item.format {
                DiskFormat::Raw => "raw",
                _ => "qcow2",
            })
            .unwrap_or("qcow2")
            .into(),
        disk_bus: disk
            .map(|item| bus_label(item.controller))
            .unwrap_or("virtio")
            .into(),
        network_attachment: network
            .map(|item| attachment_label(item.attachment))
            .unwrap_or("nat")
            .into(),
        network_model: network
            .map(|item| model_label(item.model))
            .unwrap_or("virtio")
            .into(),
        network_source: network
            .and_then(|item| item.bridge.clone())
            .unwrap_or_default(),
        usb: usb_label(config.usb).into(),
        audio: config.audio,
        tpm_device: config.tpm,
        display: display_label(config.display).into(),
        gpu_mode: gpu_mode_label(config.gpu.role).into(),
        gpu_adapter: adapter_label(config.gpu.emulated_adapter).into(),
        gpu_devices: config
            .gpu
            .host_devices
            .iter()
            .map(ToString::to_string)
            .collect(),
        boot_order: config
            .boot_order
            .iter()
            .map(|device| boot_label(*device).to_string())
            .collect(),
    };
    template.validate()?;
    Ok(template)
}

fn load_template_file(path: &std::path::Path) -> Result<VmTemplate> {
    let text = crate::store::read_to_string(path)?;
    let template: VmTemplate = serde_json::from_str(&text).map_err(|err| {
        Error::InvalidConfig(format!("template {} is not valid: {err}", path.display()))
    })?;
    reject_sensitive_fields(&template)?;
    Ok(template)
}

fn template_path(id: &str) -> Result<PathBuf> {
    let id = id.trim();
    if id.is_empty() || !id.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '-') {
        return Err(Error::InvalidConfig("template id is not valid".into()));
    }
    Ok(templates_dir()?.join(format!("{id}.json")))
}

fn reject_sensitive_fields(template: &VmTemplate) -> Result<()> {
    let blob = serde_json::to_string(template)
        .unwrap_or_default()
        .to_ascii_lowercase();
    for needle in ["nvram", "tpmstate", "password", "secret", "credential"] {
        if blob.contains(needle) {
            return Err(Error::InvalidConfig(
                "templates must not contain TPM state, NVRAM contents, or credentials".into(),
            ));
        }
    }
    Ok(())
}

fn firmware_from_label(value: &str) -> Result<FirmwareKind> {
    match value.trim().to_ascii_lowercase().as_str() {
        "bios" => Ok(FirmwareKind::Bios),
        "uefi" => Ok(FirmwareKind::Uefi),
        "uefi-secure-boot" | "uefi with secure boot" => Ok(FirmwareKind::UefiSecureBoot),
        other => Err(Error::InvalidConfig(format!(
            "unsupported template firmware: {other}"
        ))),
    }
}

fn firmware_label(kind: FirmwareKind) -> &'static str {
    match kind {
        FirmwareKind::Bios => "bios",
        FirmwareKind::Uefi => "uefi",
        FirmwareKind::UefiSecureBoot => "uefi-secure-boot",
    }
}

fn chipset_from_label(value: &str) -> Result<Chipset> {
    match value.trim().to_ascii_lowercase().as_str() {
        "q35" => Ok(Chipset::Q35),
        "i440fx" | "pc" => Ok(Chipset::I440fx),
        other => Err(Error::InvalidConfig(format!(
            "unsupported template chipset: {other}"
        ))),
    }
}

fn chipset_label(chipset: Chipset) -> &'static str {
    match chipset {
        Chipset::Q35 => "q35",
        Chipset::I440fx => "i440fx",
    }
}

fn attachment_from_label(value: &str) -> NetworkAttachment {
    match value.trim().to_ascii_lowercase().as_str() {
        "bridged" => NetworkAttachment::Bridged,
        "host-only" | "hostonly" => NetworkAttachment::HostOnly,
        "isolated" => NetworkAttachment::Isolated,
        "macvtap" => NetworkAttachment::Macvtap,
        _ => NetworkAttachment::Nat,
    }
}

fn attachment_label(value: NetworkAttachment) -> &'static str {
    match value {
        NetworkAttachment::Nat => "nat",
        NetworkAttachment::Bridged => "bridged",
        NetworkAttachment::HostOnly => "host-only",
        NetworkAttachment::Isolated => "isolated",
        NetworkAttachment::Macvtap => "macvtap",
    }
}

fn model_from_label(value: &str) -> NetworkModel {
    match value.trim().to_ascii_lowercase().as_str() {
        "e1000" => NetworkModel::E1000,
        "rtl8139" => NetworkModel::Rtl8139,
        _ => NetworkModel::Virtio,
    }
}

fn model_label(value: NetworkModel) -> &'static str {
    match value {
        NetworkModel::Virtio => "virtio",
        NetworkModel::E1000 => "e1000",
        NetworkModel::Rtl8139 => "rtl8139",
    }
}

fn usb_from_label(value: &str) -> UsbController {
    match value.trim().to_ascii_lowercase().as_str() {
        "none" => UsbController::None,
        "usb2" | "usb 2" => UsbController::Usb2,
        _ => UsbController::Usb3,
    }
}

fn usb_label(value: UsbController) -> &'static str {
    match value {
        UsbController::None => "none",
        UsbController::Usb2 => "usb2",
        UsbController::Usb3 => "usb3",
    }
}

fn display_from_label(value: &str) -> DisplayChannel {
    match value.trim().to_ascii_lowercase().as_str() {
        "vnc" => DisplayChannel::Vnc,
        "none" => DisplayChannel::None,
        _ => DisplayChannel::Spice,
    }
}

fn display_label(value: DisplayChannel) -> &'static str {
    match value {
        DisplayChannel::Spice => "spice",
        DisplayChannel::Vnc => "vnc",
        DisplayChannel::None => "none",
    }
}

fn bus_from_label(value: &str) -> StorageControllerKind {
    match value.trim().to_ascii_lowercase().as_str() {
        "ide" => StorageControllerKind::Ide,
        "sata" => StorageControllerKind::Sata,
        "scsi" => StorageControllerKind::Scsi,
        "nvme" => StorageControllerKind::Nvme,
        _ => StorageControllerKind::Virtio,
    }
}

fn bus_label(bus: StorageControllerKind) -> &'static str {
    match bus {
        StorageControllerKind::Ide => "ide",
        StorageControllerKind::Sata => "sata",
        StorageControllerKind::Scsi => "scsi",
        StorageControllerKind::Nvme => "nvme",
        StorageControllerKind::Virtio => "virtio",
    }
}

fn boot_label(device: BootDevice) -> &'static str {
    match device {
        BootDevice::Disk => "disk",
        BootDevice::Optical => "optical",
        BootDevice::Network => "network",
    }
}

fn boot_from_labels(values: &[String]) -> Vec<BootDevice> {
    let mut order = Vec::new();
    for value in values {
        order.push(match value.trim().to_ascii_lowercase().as_str() {
            "optical" | "cdrom" => BootDevice::Optical,
            "network" => BootDevice::Network,
            _ => BootDevice::Disk,
        });
    }
    if order.is_empty() {
        vec![BootDevice::Disk, BootDevice::Optical]
    } else {
        order
    }
}

fn gpu_mode_label(role: GpuRole) -> &'static str {
    match role {
        GpuRole::Emulated => "emulated",
        GpuRole::PermanentPassthrough => "permanent-passthrough",
        GpuRole::DynamicHandoff => "dynamic-handoff",
    }
}

fn adapter_label(adapter: crate::gpu::assignment::EmulatedVideoAdapter) -> &'static str {
    match adapter {
        crate::gpu::assignment::EmulatedVideoAdapter::None => "none",
        crate::gpu::assignment::EmulatedVideoAdapter::Vga => "vga",
        crate::gpu::assignment::EmulatedVideoAdapter::Virtio => "virtio",
        crate::gpu::assignment::EmulatedVideoAdapter::Qxl => "qxl",
        crate::gpu::assignment::EmulatedVideoAdapter::Ramfb => "ramfb",
    }
}

fn gpu_from_template(template: &VmTemplate) -> GpuAssignment {
    let mut gpu = GpuAssignment::default();
    // A physical GPU belongs to one machine, so a template cannot hand it to
    // every machine made from it. Assign it in the GPU window instead.
    gpu.role = match template.gpu_mode.as_str() {
        "dynamic-handoff" => GpuRole::DynamicHandoff,
        _ => GpuRole::Emulated,
    };
    gpu.host_devices = template
        .gpu_devices
        .iter()
        .filter_map(|value| PciAddress::parse(value).ok())
        .collect();
    gpu.emulated_adapter = match template.gpu_adapter.trim().to_ascii_lowercase().as_str() {
        "none" => crate::gpu::assignment::EmulatedVideoAdapter::None,
        "vga" => crate::gpu::assignment::EmulatedVideoAdapter::Vga,
        "qxl" => crate::gpu::assignment::EmulatedVideoAdapter::Qxl,
        "ramfb" => crate::gpu::assignment::EmulatedVideoAdapter::Ramfb,
        _ => crate::gpu::assignment::EmulatedVideoAdapter::Virtio,
    };
    if !gpu.uses_host_pci_devices() {
        gpu.host_devices.clear();
        gpu.role = GpuRole::Emulated;
    }
    gpu
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prefs::tests::with_temp_config;
    use crate::vm::config::VmConfig;

    #[test]
    fn templates_round_trip_without_secrets() {
        with_temp_config(|| {
            let config = VmConfig::new(VmId::new("src"), "source-guest");
            let template = template_from_config(&config, "linux-desktop", "desktop", 20).unwrap();
            assert!(!template.tpm_device);
            save_template(&template).unwrap();
            let loaded = load_template(&template.id).unwrap();
            assert_eq!(loaded.name, "linux-desktop");
            assert_eq!(loaded.disk_size_gib, 20);
            let listed = list_templates().unwrap();
            assert_eq!(listed.len(), 1);
            let request = loaded.create_request("from-template").unwrap();
            assert_eq!(request.config.name, "from-template");
            assert!(request.config.networks[0].mac_address.is_none());
            delete_template(&DeleteTemplateRequest {
                id: template.id,
                confirmed: true,
            })
            .unwrap();
            assert!(list_templates().unwrap().is_empty());
        });
    }

    #[test]
    fn template_delete_requires_confirmation() {
        let request = DeleteTemplateRequest {
            id: "abc".into(),
            confirmed: false,
        };
        assert!(matches!(
            request.validate(),
            Err(Error::TemplateDeleteConfirmationRequired)
        ));
    }

    #[test]
    fn template_rejects_credential_fields() {
        let mut template = template_from_config(
            &VmConfig::new(VmId::new("src"), "source-guest"),
            "secret-guest",
            "server",
            8,
        )
        .unwrap();
        template.description = "password=hidden".into();
        assert!(reject_sensitive_fields(&template).is_err());
    }

    fn named(name: &str) -> VmTemplate {
        template_from_config(&VmConfig::new(VmId::new("src"), "guest"), name, "", 20).unwrap()
    }

    #[test]
    fn template_names_must_be_unique() {
        with_temp_config(|| {
            let first = named("Desktop");
            save_template(&first).unwrap();
            let error = save_template(&named("desktop")).unwrap_err();
            assert!(matches!(error, Error::AlreadyExists(_)));
            assert!(error.to_string().contains("Desktop"), "{error}");

            let mut second = named("server");
            save_template(&second).unwrap();
            second.name = "Desktop".into();
            assert!(save_template(&second).is_err());
            assert_eq!(load_template(&second.id).unwrap().name, "server");

            // Editing without renaming, or changing only the case, is fine.
            let mut first = first;
            first.disk_size_gib = 100;
            save_template(&first).unwrap();
            first.name = "DESKTOP".into();
            save_template(&first).unwrap();
            assert_eq!(load_template(&first.id).unwrap().disk_size_gib, 100);
        });
    }

    #[test]
    fn templates_that_already_share_a_name_stay_editable() {
        with_temp_config(|| {
            let first = named("old");
            save_template(&first).unwrap();
            let mut second = named("other");
            second.name = "old".into();
            let json = serde_json::to_string(&second).unwrap();
            fs::write(template_path(&second.id).unwrap(), json).unwrap();
            second.memory_mib = 4096;
            save_template(&second).unwrap();
            assert_eq!(list_templates().unwrap().len(), 2);
        });
    }

    #[test]
    fn template_disk_sizes_are_checked_and_rounded_up() {
        assert_eq!(disk_size_gib(0), DEFAULT_DISK_SIZE_GIB);
        assert_eq!(disk_size_gib(1), 1);
        assert_eq!(disk_size_gib(20 << 30), 20);
        assert_eq!(disk_size_gib((20 << 30) + 1), 21);
        assert_eq!(disk_size_gib(u64::MAX), MAX_DISK_SIZE_GIB);
        let mut template = named("disk");
        for size in [0, MAX_DISK_SIZE_GIB + 1] {
            template.disk_size_gib = size;
            let error = template.validate().unwrap_err().to_string();
            assert!(error.contains("disk size"), "{error}");
        }
        template.disk_size_gib = MAX_DISK_SIZE_GIB;
        template.validate().unwrap();
        template.name = String::new();
        let error = template.validate().unwrap_err().to_string();
        assert!(error.contains("template name"), "{error}");
    }
}
