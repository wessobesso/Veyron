use crate::error::{Error, Result};
use crate::gpu::device::GpuRole;
use crate::ids::VmId;
use crate::vm::config::{DiskFormat, VmConfig};
use crate::vm::state::VmSummary;

/// Disk to allocate while defining a new virtual machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskCreateSpec {
    pub size_gib: u32,
    pub format: DiskFormat,
}

impl Default for DiskCreateSpec {
    fn default() -> Self {
        Self {
            size_gib: 32,
            format: DiskFormat::Qcow2,
        }
    }
}

/// Confirmed request to create storage and define an inactive virtual machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VmCreateRequest {
    pub config: VmConfig,
    pub disk: DiskCreateSpec,
    pub iso_path: Option<String>,
    /// A second drive with the VirtIO drivers for Windows.
    pub driver_iso_path: Option<String>,
    /// The user knows that Windows Setup will not find the disk by itself.
    pub accept_missing_drivers: bool,
    pub confirmed: bool,
}

impl VmCreateRequest {
    pub fn new(config: VmConfig) -> Self {
        Self {
            config,
            disk: DiskCreateSpec::default(),
            iso_path: None,
            driver_iso_path: None,
            accept_missing_drivers: false,
            confirmed: false,
        }
    }

    pub fn validate(&self) -> Result<()> {
        if !self.confirmed {
            return Err(Error::ConfirmationRequired);
        }
        self.config.validate()?;
        validate_machine_name(&self.config.name)?;
        crate::hardware::validate_firmware_choice(self.config.chipset, self.config.firmware, None)?;
        if self.config.memory.size_mib < 256 {
            return Err(Error::InvalidConfig(
                "memory must be at least 256 MiB".into(),
            ));
        }
        if self.disk.size_gib == 0 {
            return Err(Error::InvalidConfig(
                "virtual disk size must be at least 1 GiB".into(),
            ));
        }
        if !matches!(self.disk.format, DiskFormat::Qcow2 | DiskFormat::Raw) {
            return Err(Error::InvalidConfig(
                "new virtual disks must use qcow2 or raw format".into(),
            ));
        }
        if let Some(iso) = self.iso_path.as_deref() {
            validate_iso_path(iso)?;
        }
        crate::windows_media::validate(self)?;
        if self.config.gpu.role != GpuRole::Emulated && self.config.gpu.host_devices.is_empty() {
            return Err(Error::InvalidConfig(
                "GPU passthrough requires at least one host PCI address".into(),
            ));
        }
        Ok(())
    }
}

/// Outcome of a successful create operation. The VM is defined and powered off.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VmCreateOutcome {
    pub summary: VmSummary,
    pub disk_path: String,
}

pub fn validate_machine_name(name: &str) -> Result<()> {
    let name = name.trim();
    if name.is_empty() {
        return Err(Error::InvalidConfig("name must not be empty".into()));
    }
    if name.len() > 64 {
        return Err(Error::InvalidConfig(
            "name must be 64 characters or fewer".into(),
        ));
    }
    if !name
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
    {
        return Err(Error::InvalidConfig(
            "name may contain only letters, digits, '.', '-' and '_'".into(),
        ));
    }
    Ok(())
}

pub fn validate_iso_path(path: &str) -> Result<()> {
    crate::validate::validate_existing_file(path, "installation media path")
}

pub fn fresh_vm_id() -> VmId {
    VmId::new(uuid::Uuid::new_v4().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::{PciAddress, VmId};
    use crate::vm::config::VmConfig;

    fn sample() -> VmCreateRequest {
        let mut request = VmCreateRequest::new(VmConfig::new(VmId::new("pending"), "guest-1"));
        request.confirmed = true;
        request
    }

    #[test]
    fn creation_requires_confirmation() {
        let mut request = sample();
        request.confirmed = false;
        assert!(matches!(
            request.validate(),
            Err(Error::ConfirmationRequired)
        ));
    }

    #[test]
    fn valid_defaults_pass_validation() {
        sample().validate().unwrap();
    }

    #[test]
    fn invalid_name_is_rejected() {
        let mut request = sample();
        request.config.name = "bad name".into();
        assert!(matches!(request.validate(), Err(Error::InvalidConfig(_))));
    }

    #[test]
    fn passthrough_requires_pci_devices() {
        let mut request = sample();
        request.config.gpu.role = GpuRole::PermanentPassthrough;
        assert!(matches!(request.validate(), Err(Error::InvalidConfig(_))));
        request.config.gpu.host_devices = vec![PciAddress::parse("0000:02:00.0").unwrap()];
        request.config.host_pci_devices = request.config.gpu.host_devices.clone();
        request.validate().unwrap();
    }

    #[test]
    fn pci_address_parses_standard_form() {
        let address = PciAddress::parse("0000:02:00.0").unwrap();
        assert_eq!(address.to_string(), "0000:02:00.0");
    }
}
