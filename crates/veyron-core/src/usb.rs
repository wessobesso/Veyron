use crate::error::{Error, Result};
use crate::ids::VmId;
use crate::vm::config::UsbController;
use crate::vm::state::VmPowerState;

/// A host USB device discovered without changing host USB configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostUsbDevice {
    pub name: String,
    pub vendor_id: String,
    pub product_id: String,
    pub manufacturer: String,
    pub product: String,
    pub bus: String,
    pub device: String,
    pub connected: bool,
    pub safety: UsbSafety,
}

/// A conservative classification based on USB device/interface classes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsbSafety {
    Safe,
    HostCritical,
    Unknown,
}

impl UsbSafety {
    pub fn label(self) -> &'static str {
        match self {
            Self::Safe => "safe to pass through",
            Self::HostCritical => "host critical · blocked",
            Self::Unknown => "unknown class · review required",
        }
    }
}

impl HostUsbDevice {
    pub fn identity(&self) -> UsbIdentity {
        UsbIdentity {
            vendor_id: normalize_usb_id(&self.vendor_id),
            product_id: normalize_usb_id(&self.product_id),
            bus: self.bus.trim().to_string(),
            device: self.device.trim().to_string(),
        }
    }

    pub fn label(&self) -> String {
        let product = if self.product.trim().is_empty() {
            "USB device"
        } else {
            self.product.trim()
        };
        let manufacturer = if self.manufacturer.trim().is_empty() {
            "Unknown vendor"
        } else {
            self.manufacturer.trim()
        };
        format!(
            "{manufacturer} {product} ({vid}:{pid}) bus {bus} device {device}",
            vid = display_usb_id(&self.vendor_id),
            pid = display_usb_id(&self.product_id),
            bus = empty_as_unknown(&self.bus),
            device = empty_as_unknown(&self.device),
        )
    }

    pub fn connection_label(&self) -> &'static str {
        if self.connected {
            "connected"
        } else {
            "disconnected"
        }
    }
}

/// USB vendor/product identity, optionally qualified by host bus and device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsbIdentity {
    pub vendor_id: String,
    pub product_id: String,
    pub bus: String,
    pub device: String,
}

impl UsbIdentity {
    pub fn matches(&self, other: &UsbIdentity) -> bool {
        if self.vendor_id != other.vendor_id || self.product_id != other.product_id {
            return false;
        }
        if self.bus.is_empty()
            || other.bus.is_empty()
            || self.device.is_empty()
            || other.device.is_empty()
        {
            return true;
        }
        self.bus == other.bus && self.device == other.device
    }
}

/// A USB host device assigned to a virtual machine definition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssignedUsbDevice {
    pub vendor_id: String,
    pub product_id: String,
    pub bus: String,
    pub device: String,
    pub manufacturer: String,
    pub product: String,
}

impl AssignedUsbDevice {
    pub fn from_host(device: &HostUsbDevice) -> Self {
        Self {
            vendor_id: display_usb_id(&device.vendor_id),
            product_id: display_usb_id(&device.product_id),
            bus: device.bus.trim().to_string(),
            device: device.device.trim().to_string(),
            manufacturer: device.manufacturer.clone(),
            product: device.product.clone(),
        }
    }

    pub fn identity(&self) -> UsbIdentity {
        UsbIdentity {
            vendor_id: normalize_usb_id(&self.vendor_id),
            product_id: normalize_usb_id(&self.product_id),
            bus: self.bus.trim().to_string(),
            device: self.device.trim().to_string(),
        }
    }

    pub fn label(&self) -> String {
        HostUsbDevice {
            name: String::new(),
            vendor_id: self.vendor_id.clone(),
            product_id: self.product_id.clone(),
            manufacturer: self.manufacturer.clone(),
            product: self.product.clone(),
            bus: self.bus.clone(),
            device: self.device.clone(),
            connected: true,
            safety: UsbSafety::Unknown,
        }
        .label()
    }
}

/// USB assignment already present on another virtual machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsbAssignmentOwner {
    pub vm_id: VmId,
    pub vm_name: String,
    pub device: AssignedUsbDevice,
}

pub fn normalize_usb_id(value: &str) -> String {
    let trimmed = value
        .trim()
        .trim_start_matches("0x")
        .trim_start_matches("0X");
    format!("{:0>4}", trimmed.to_ascii_lowercase())
}

pub fn display_usb_id(value: &str) -> String {
    format!("0x{}", normalize_usb_id(value))
}

pub fn validate_usb_id(value: &str, label: &str) -> Result<()> {
    let normalized = normalize_usb_id(value);
    if normalized.len() != 4 || u16::from_str_radix(&normalized, 16).is_err() {
        return Err(Error::InvalidConfig(format!(
            "{label} must be a 4-digit hexadecimal USB identifier"
        )));
    }
    Ok(())
}

pub fn validate_assigned_usb(device: &AssignedUsbDevice) -> Result<()> {
    validate_usb_id(&device.vendor_id, "USB vendor ID")?;
    validate_usb_id(&device.product_id, "USB product ID")?;
    if !device.bus.trim().is_empty() && device.bus.trim().parse::<u16>().is_err() {
        return Err(Error::InvalidConfig(
            "USB bus numbers must be decimal integers".into(),
        ));
    }
    if !device.device.trim().is_empty() && device.device.trim().parse::<u16>().is_err() {
        return Err(Error::InvalidConfig(
            "USB device numbers must be decimal integers".into(),
        ));
    }
    Ok(())
}

pub fn validate_usb_assignment(
    controller: UsbController,
    devices: &[AssignedUsbDevice],
) -> Result<()> {
    if matches!(controller, UsbController::None) && !devices.is_empty() {
        return Err(Error::InvalidConfig(
            "USB host devices require a USB 2.0 or USB 3.0 controller".into(),
        ));
    }
    let mut seen = Vec::new();
    for device in devices {
        validate_assigned_usb(device)?;
        let identity = device.identity();
        if seen
            .iter()
            .any(|existing: &UsbIdentity| existing.matches(&identity))
        {
            return Err(Error::InvalidConfig(
                "the same USB device cannot be assigned twice to one virtual machine".into(),
            ));
        }
        seen.push(identity);
    }
    Ok(())
}

pub fn require_offline_usb(state: VmPowerState) -> Result<()> {
    if matches!(state, VmPowerState::ShutOff) {
        Ok(())
    } else {
        Err(Error::InvalidState(
            "USB device assignment can be changed only while the virtual machine is powered off"
                .into(),
        ))
    }
}

pub fn require_usb_passthrough_safe(device: &HostUsbDevice) -> Result<()> {
    if !device.connected {
        return Err(Error::InvalidState(format!(
            "USB device {} is no longer connected",
            device.label()
        )));
    }
    match device.safety {
        UsbSafety::Safe => Ok(()),
        UsbSafety::HostCritical => Err(Error::InvalidConfig(format!(
            "USB device {} is host critical and cannot be passed through",
            device.label()
        ))),
        UsbSafety::Unknown => Err(Error::InvalidConfig(format!(
            "USB device {} has an unknown device class and cannot be safely passed through",
            device.label()
        ))),
    }
}

/// Refuse a USB assignment that already belongs to another virtual machine.
///
/// Veyron never detaches a device from another guest or host application.
pub fn refuse_conflicting_usb_assignment(
    vm_id: &VmId,
    device: &AssignedUsbDevice,
    owners: &[UsbAssignmentOwner],
) -> Result<()> {
    let identity = device.identity();
    if let Some(owner) = owners.iter().find(|owner| {
        owner.vm_id.as_str() != vm_id.as_str() && owner.device.identity().matches(&identity)
    }) {
        return Err(Error::AlreadyExists(format!(
            "USB device {} is already assigned to virtual machine {}",
            device.label(),
            owner.vm_name
        )));
    }
    Ok(())
}

fn empty_as_unknown(value: &str) -> &str {
    if value.trim().is_empty() {
        "unknown"
    } else {
        value.trim()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mouse() -> AssignedUsbDevice {
        AssignedUsbDevice {
            vendor_id: "0x04d9".into(),
            product_id: "0xa2d0".into(),
            bus: "3".into(),
            device: "4".into(),
            manufacturer: "E-Signal/A-One".into(),
            product: "USB Gaming Mouse".into(),
        }
    }

    #[test]
    fn usb_ids_are_normalized_and_validated() {
        assert_eq!(normalize_usb_id("0x04D9"), "04d9");
        assert_eq!(display_usb_id("4d9"), "0x04d9");
        validate_usb_id("04d9", "vendor").unwrap();
        assert!(matches!(
            validate_usb_id("xyz", "vendor"),
            Err(Error::InvalidConfig(_))
        ));
    }

    #[test]
    fn passthrough_rejects_disconnected_critical_and_unknown_devices() {
        let host = |connected, safety| HostUsbDevice {
            name: "usb_3_4".into(),
            vendor_id: "04d9".into(),
            product_id: "a2d0".into(),
            manufacturer: "Example".into(),
            product: "Device".into(),
            bus: "3".into(),
            device: "4".into(),
            connected,
            safety,
        };
        assert!(require_usb_passthrough_safe(&host(true, UsbSafety::Safe)).is_ok());
        assert!(require_usb_passthrough_safe(&host(true, UsbSafety::HostCritical)).is_err());
        assert!(require_usb_passthrough_safe(&host(true, UsbSafety::Unknown)).is_err());
        assert!(require_usb_passthrough_safe(&host(false, UsbSafety::Safe)).is_err());
    }

    #[test]
    fn assignment_requires_a_controller_and_unique_devices() {
        let device = mouse();
        validate_usb_assignment(UsbController::Usb3, std::slice::from_ref(&device)).unwrap();
        assert!(matches!(
            validate_usb_assignment(UsbController::None, std::slice::from_ref(&device)),
            Err(Error::InvalidConfig(_))
        ));
        assert!(matches!(
            validate_usb_assignment(UsbController::Usb2, &[device.clone(), device]),
            Err(Error::InvalidConfig(_))
        ));
    }

    #[test]
    fn conflicting_assignments_are_refused_without_detaching() {
        let device = mouse();
        let owners = vec![UsbAssignmentOwner {
            vm_id: VmId::new("other"),
            vm_name: "windows".into(),
            device: device.clone(),
        }];
        let error = refuse_conflicting_usb_assignment(&VmId::new("mine"), &device, &owners)
            .expect_err("conflict");
        assert!(matches!(error, Error::AlreadyExists(_)));
        refuse_conflicting_usb_assignment(&VmId::new("other"), &device, &owners).unwrap();
    }

    #[test]
    fn usb_edits_require_a_powered_off_guest() {
        assert!(require_offline_usb(VmPowerState::ShutOff).is_ok());
        assert!(matches!(
            require_offline_usb(VmPowerState::Running),
            Err(Error::InvalidState(_))
        ));
    }
}
