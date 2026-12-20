use crate::error::{Error, Result};
use crate::ids::VmId;
use crate::vm::config::{DiskFormat, StorageControllerKind};
use crate::vm::create::validate_iso_path;
use crate::vm::state::VmPowerState;

const MAX_VOLUME_GIB: u32 = 16_384;

/// Health and activity of a libvirt storage pool.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoragePoolState {
    Inactive,
    Building,
    Running,
    Degraded,
    Inaccessible,
}

impl StoragePoolState {
    pub fn from_raw(state: u32) -> Self {
        match state {
            0 => Self::Inactive,
            1 => Self::Building,
            2 => Self::Running,
            3 => Self::Degraded,
            _ => Self::Inaccessible,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Inactive => "inactive",
            Self::Building => "building",
            Self::Running => "running",
            Self::Degraded => "degraded",
            Self::Inaccessible => "inaccessible",
        }
    }
}

/// Inventory row for a storage pool.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoragePoolSummary {
    pub name: String,
    pub uuid: String,
    pub state: StoragePoolState,
    pub active: bool,
    pub capacity_bytes: u64,
    pub allocation_bytes: u64,
    pub available_bytes: u64,
    pub volume_count: u32,
}

/// Inventory row for a storage volume.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StorageVolumeSummary {
    pub pool: String,
    pub name: String,
    pub path: String,
    pub format: DiskFormat,
    pub capacity_bytes: u64,
    pub allocation_bytes: u64,
}

/// Read-only inventory of a physical host NVMe namespace. Veyron never passes
/// these devices through; this information is shown separately from virtual
/// NVMe disks so a host drive is not mistaken for a VM storage volume.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostNvmeNamespace {
    pub device_path: String,
    pub controller: String,
    pub model: String,
    pub serial: String,
    pub capacity_bytes: u64,
    pub host_critical: bool,
    pub mounted: bool,
}

impl HostNvmeNamespace {
    pub fn safety_label(&self) -> &'static str {
        if self.host_critical {
            "host critical · never assign"
        } else if self.mounted {
            "in use by host · never assign"
        } else {
            "physical host device · passthrough unavailable"
        }
    }
}

/// Disk or optical drive attached to a virtual machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VmDiskInfo {
    pub path: String,
    pub device: String,
    pub target: String,
    pub bus: StorageControllerKind,
    pub format: DiskFormat,
    pub capacity_bytes: u64,
    pub allocation_bytes: u64,
    pub readonly: bool,
}

/// Storage attached to one virtual machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VmStorageInventory {
    pub id: VmId,
    pub disks: Vec<VmDiskInfo>,
    pub optical: Vec<VmDiskInfo>,
}

/// Request to allocate a new qcow2 or raw volume.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateVolumeRequest {
    pub pool: String,
    pub name: String,
    pub format: DiskFormat,
    pub size_gib: u32,
    pub confirmed: bool,
}

/// Request to grow an existing volume.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResizeVolumeRequest {
    pub pool: String,
    pub name: String,
    pub size_gib: u32,
}

/// Request to delete a volume after confirmation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeleteVolumeRequest {
    pub pool: String,
    pub name: String,
    pub confirmed: bool,
}

/// Request to attach a disk to a powered-off virtual machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachDiskRequest {
    pub vm_id: VmId,
    pub path: String,
    pub format: DiskFormat,
    pub bus: StorageControllerKind,
    pub create: Option<CreateVolumeRequest>,
}

/// Request to detach a disk without deleting the volume.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetachDiskRequest {
    pub vm_id: VmId,
    pub target: String,
    pub confirmed: bool,
}

/// Request to add an empty CD/DVD drive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddCdromRequest {
    pub vm_id: VmId,
    pub bus: StorageControllerKind,
}

/// Request to remove a CD/DVD drive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoveCdromRequest {
    pub vm_id: VmId,
    pub target: String,
}

/// Request to attach or replace installation media.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachIsoRequest {
    pub vm_id: VmId,
    pub target: String,
    pub iso_path: String,
}

/// Request to eject installation media while keeping the drive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetachIsoRequest {
    pub vm_id: VmId,
    pub target: String,
}

impl CreateVolumeRequest {
    pub fn validate(&self) -> Result<()> {
        if !self.confirmed {
            return Err(Error::ConfirmationRequired);
        }
        validate_volume_name(&self.name)?;
        validate_volume_format(self.format)?;
        validate_size_gib(self.size_gib)?;
        Ok(())
    }
}

impl ResizeVolumeRequest {
    pub fn validate_request(&self) -> Result<()> {
        validate_volume_name(&self.name)?;
        validate_size_gib(self.size_gib)
    }

    pub fn validate(&self, current_capacity_bytes: u64) -> Result<u64> {
        self.validate_request()?;
        let requested = gib_to_bytes(self.size_gib);
        if requested <= current_capacity_bytes {
            return Err(Error::InvalidConfig(
                "a disk can be resized only above its current virtual capacity".into(),
            ));
        }
        Ok(requested)
    }
}

impl DeleteVolumeRequest {
    pub fn validate(&self) -> Result<()> {
        if !self.confirmed {
            return Err(Error::StorageDeleteConfirmationRequired);
        }
        validate_volume_name(&self.name)?;
        Ok(())
    }
}

impl AttachDiskRequest {
    pub fn validate(&self) -> Result<()> {
        if let Some(create) = &self.create {
            create.validate()?;
        } else if self.path.trim().is_empty() {
            return Err(Error::InvalidConfig(
                "attaching a disk requires an existing volume path".into(),
            ));
        }
        validate_volume_format(self.format)?;
        validate_disk_bus(self.bus)?;
        Ok(())
    }
}

impl DetachDiskRequest {
    pub fn validate(&self) -> Result<()> {
        if !self.confirmed {
            return Err(Error::ConfirmationRequired);
        }
        if self.target.trim().is_empty() {
            return Err(Error::InvalidConfig(
                "a target device is required to detach a disk".into(),
            ));
        }
        Ok(())
    }
}

impl AddCdromRequest {
    pub fn validate(&self) -> Result<()> {
        validate_optical_bus(self.bus)
    }
}

impl RemoveCdromRequest {
    pub fn validate(&self) -> Result<()> {
        if self.target.trim().is_empty() {
            return Err(Error::InvalidConfig(
                "a target device is required to remove a CD/DVD drive".into(),
            ));
        }
        Ok(())
    }
}

impl AttachIsoRequest {
    pub fn validate(&self) -> Result<()> {
        if self.target.trim().is_empty() {
            return Err(Error::InvalidConfig(
                "a target device is required to attach installation media".into(),
            ));
        }
        validate_iso_path(&self.iso_path)
    }
}

impl DetachIsoRequest {
    pub fn validate(&self) -> Result<()> {
        if self.target.trim().is_empty() {
            return Err(Error::InvalidConfig(
                "a target device is required to eject installation media".into(),
            ));
        }
        Ok(())
    }
}

pub fn require_offline_storage(state: VmPowerState) -> Result<()> {
    if matches!(state, VmPowerState::ShutOff) {
        Ok(())
    } else {
        Err(Error::InvalidState(
            "storage configuration can be changed only while the virtual machine is powered off"
                .into(),
        ))
    }
}

pub fn validate_volume_name(name: &str) -> Result<()> {
    let name = name.trim();
    if name.is_empty() {
        return Err(Error::InvalidConfig("volume name must not be empty".into()));
    }
    if name.len() > 128 {
        return Err(Error::InvalidConfig(
            "volume name must be 128 characters or fewer".into(),
        ));
    }
    if name.contains('/') || name.contains('\\') {
        return Err(Error::InvalidConfig(
            "volume name must not contain path separators".into(),
        ));
    }
    if !name
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
    {
        return Err(Error::InvalidConfig(
            "volume name may contain only letters, digits, '.', '-' and '_'".into(),
        ));
    }
    Ok(())
}

pub fn validate_volume_format(format: DiskFormat) -> Result<()> {
    if matches!(format, DiskFormat::Qcow2 | DiskFormat::Raw) {
        Ok(())
    } else {
        Err(Error::InvalidConfig(
            "new virtual disks must use qcow2 or raw format".into(),
        ))
    }
}

pub fn validate_size_gib(size_gib: u32) -> Result<()> {
    if size_gib == 0 {
        return Err(Error::InvalidConfig(
            "virtual disk size must be at least 1 GiB".into(),
        ));
    }
    if size_gib > MAX_VOLUME_GIB {
        return Err(Error::InvalidConfig(format!(
            "virtual disk size must be {MAX_VOLUME_GIB} GiB or smaller"
        )));
    }
    Ok(())
}

pub fn validate_disk_bus(bus: StorageControllerKind) -> Result<()> {
    match bus {
        StorageControllerKind::Virtio
        | StorageControllerKind::Sata
        | StorageControllerKind::Scsi
        | StorageControllerKind::Ide
        | StorageControllerKind::Nvme => Ok(()),
    }
}

pub fn validate_optical_bus(bus: StorageControllerKind) -> Result<()> {
    match bus {
        StorageControllerKind::Sata | StorageControllerKind::Scsi | StorageControllerKind::Ide => {
            Ok(())
        }
        StorageControllerKind::Virtio | StorageControllerKind::Nvme => Err(Error::InvalidConfig(
            "CD/DVD drives use SATA, SCSI, or IDE buses".into(),
        )),
    }
}

pub fn gib_to_bytes(size_gib: u32) -> u64 {
    u64::from(size_gib) * 1024 * 1024 * 1024
}

pub fn format_bytes(bytes: u64) -> String {
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    if bytes >= 1024 * 1024 * 1024 {
        format!("{:.1} GiB", bytes as f64 / GIB)
    } else if bytes >= 1024 * 1024 {
        format!("{:.1} MiB", bytes as f64 / MIB)
    } else {
        format!("{bytes} B")
    }
}

pub fn volume_contains_data(allocation_bytes: u64) -> bool {
    allocation_bytes > 0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn create_request() -> CreateVolumeRequest {
        CreateVolumeRequest {
            pool: "veyron".into(),
            name: "extra.qcow2".into(),
            format: DiskFormat::Qcow2,
            size_gib: 8,
            confirmed: true,
        }
    }

    #[test]
    fn create_requires_confirmation_and_valid_size() {
        let mut request = create_request();
        request.confirmed = false;
        assert!(matches!(
            request.validate(),
            Err(Error::ConfirmationRequired)
        ));
        request = create_request();
        request.size_gib = 0;
        assert!(matches!(request.validate(), Err(Error::InvalidConfig(_))));
        request = create_request();
        request.format = DiskFormat::Iso;
        assert!(matches!(request.validate(), Err(Error::InvalidConfig(_))));
        create_request().validate().unwrap();
    }

    #[test]
    fn resize_refuses_capacity_that_does_not_grow() {
        let request = ResizeVolumeRequest {
            pool: "veyron".into(),
            name: "extra.qcow2".into(),
            size_gib: 8,
        };
        assert!(matches!(
            request.validate(gib_to_bytes(8)),
            Err(Error::InvalidConfig(_))
        ));
        assert!(matches!(
            request.validate(gib_to_bytes(16)),
            Err(Error::InvalidConfig(_))
        ));
        request.validate(gib_to_bytes(4)).unwrap();
    }

    #[test]
    fn delete_requires_explicit_confirmation() {
        let request = DeleteVolumeRequest {
            pool: "veyron".into(),
            name: "extra.qcow2".into(),
            confirmed: false,
        };
        assert!(matches!(
            request.validate(),
            Err(Error::StorageDeleteConfirmationRequired)
        ));
    }

    #[test]
    fn disk_detach_requires_explicit_confirmation() {
        let request = DetachDiskRequest {
            vm_id: VmId::new("test-vm"),
            target: "vdb".into(),
            confirmed: false,
        };
        assert!(matches!(
            request.validate(),
            Err(Error::ConfirmationRequired)
        ));
    }

    #[test]
    fn attach_request_accepts_virtual_nvme_but_not_nvme_optical_media() {
        let request = AttachDiskRequest {
            vm_id: VmId::new("test-vm"),
            path: "/tmp/disk.qcow2".into(),
            format: DiskFormat::Qcow2,
            bus: StorageControllerKind::Nvme,
            create: None,
        };
        request.validate().unwrap();
        assert!(validate_optical_bus(StorageControllerKind::Nvme).is_err());
    }

    #[test]
    fn storage_changes_require_a_powered_off_guest() {
        assert!(require_offline_storage(VmPowerState::ShutOff).is_ok());
        assert!(require_offline_storage(VmPowerState::Running).is_err());
        assert!(require_offline_storage(VmPowerState::Paused).is_err());
    }
}
