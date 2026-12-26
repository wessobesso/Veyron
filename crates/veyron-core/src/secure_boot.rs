//! Secure Boot as the user sees it.
//!
//! Three things are needed: UEFI firmware that supports it, keys in the UEFI
//! variables of the machine, and the switch in the firmware's own menu. A
//! machine definition only tells the first, so the state is never derived from
//! the definition alone.

use crate::hardware::HostHardwareCapabilities;
use crate::vm::config::{Chipset, FirmwareKind};
use crate::vm::VmSettings;

/// What the UEFI variables of a machine contain.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SecureBootKeys {
    /// Keys are stored and the switch of the firmware is on.
    Enrolled,
    /// Keys are stored, but the switch in the firmware's menu is off.
    SwitchedOff,
    /// No keys. The firmware starts everything.
    Missing,
    /// The file cannot be read, but it was created from one with keys.
    Expected,
    #[default]
    Unknown,
}

impl SecureBootKeys {
    /// Whether keys can be added. Existing keys are never replaced.
    pub fn can_be_added(self) -> bool {
        matches!(self, Self::Missing | Self::Unknown)
    }
}

/// The present state of a machine, in a few words and with an explanation.
pub fn describe(firmware: FirmwareKind, keys: SecureBootKeys) -> (&'static str, &'static str) {
    match (firmware, keys) {
        (FirmwareKind::Bios, _) => (
            "Not available",
            "Legacy BIOS has no Secure Boot. It needs UEFI.",
        ),
        (FirmwareKind::Uefi, SecureBootKeys::Enrolled | SecureBootKeys::SwitchedOff) => (
            "Off",
            "The firmware in use does not check signatures. The stored keys stay in the UEFI variables.",
        ),
        (FirmwareKind::Uefi, _) => ("Off", "The firmware in use does not check signatures."),
        (FirmwareKind::UefiSecureBoot, SecureBootKeys::Enrolled) => (
            "On",
            "The firmware supports it and keys are enrolled. Only signed systems start.",
        ),
        (FirmwareKind::UefiSecureBoot, SecureBootKeys::SwitchedOff) => (
            "Off in the firmware menu",
            "Keys are enrolled, but Secure Boot is switched off inside the machine. To switch it on, press Esc while the machine starts and open Device Manager, Secure Boot Configuration.",
        ),
        (FirmwareKind::UefiSecureBoot, SecureBootKeys::Missing) => (
            "Not active: no keys",
            "The firmware supports Secure Boot, but the UEFI variables of this machine contain no keys. Until keys are enrolled, nothing is checked and Windows reports Secure Boot as off.",
        ),
        (FirmwareKind::UefiSecureBoot, SecureBootKeys::Expected) => (
            "On, not verified",
            "The UEFI variables were created with keys, but your user cannot read the file to verify it.",
        ),
        (FirmwareKind::UefiSecureBoot, SecureBootKeys::Unknown) => (
            "Unknown",
            "The firmware supports Secure Boot, but your user cannot read the UEFI variables, so Veyron does not know whether keys are enrolled.",
        ),
    }
}

/// Why Secure Boot cannot be switched on. `None` means that it can.
///
/// Without `host` nothing is known about the installed firmware yet. The
/// backend checks it again in any case.
pub fn unavailable(
    firmware: FirmwareKind,
    chipset: Chipset,
    host: Option<&HostHardwareCapabilities>,
) -> Option<&'static str> {
    if firmware == FirmwareKind::Bios {
        Some("Secure Boot needs UEFI. Legacy BIOS does not have it.")
    } else if chipset == Chipset::I440fx {
        Some("Secure Boot needs the Q35 chipset.")
    } else if host.is_some_and(|host| !host.secure_boot_available()) {
        Some("The installed UEFI firmware does not support Secure Boot. Install the package edk2-ovmf.")
    } else {
        None
    }
}

/// What the user has to know before these firmware settings are saved.
pub fn consequences(original: &VmSettings, edited: &VmSettings) -> Vec<String> {
    let (before, after) = (original.system.firmware, edited.system.firmware);
    let keys = original.system.secure_boot_keys;
    let enroll = edited.system.enroll_secure_boot_keys;
    let mut notes: Vec<String> = Vec::new();
    if (before == FirmwareKind::Bios) != (after == FirmwareKind::Bios) {
        notes.push(
            "An installed system usually does not start after a change between legacy BIOS and UEFI. The disks stay unchanged, so changing it back undoes this."
                .into(),
        );
    }
    if before != after && before != FirmwareKind::Bios {
        notes.push(if after == FirmwareKind::Bios {
            "The file with the UEFI variables stays on the disk, but legacy BIOS does not use it."
                .into()
        } else {
            "The UEFI variables stay: boot entries and enrolled keys are kept.".to_string()
        });
    }
    if after == FirmwareKind::UefiSecureBoot {
        if enroll {
            notes.push(
                "Microsoft's keys go into a new copy of the UEFI variables, which the machine uses from its next start. The present file is kept unchanged as a way back."
                    .into(),
            );
        } else if before != after && keys == SecureBootKeys::Missing {
            notes.push(
                "Without keys Secure Boot stays inactive. Enroll keys here, or your own in the firmware menu of the machine."
                    .into(),
            );
        }
        if enroll || before != after {
            notes.push(
                "Systems without a signature that these keys accept do not start any more, for example the installation media of Arch Linux. Drivers without a signature may stop working."
                    .into(),
            );
        }
    }
    if before != after || enroll {
        notes.push(
            "If the guest uses BitLocker, have its recovery key ready: Windows can ask for it after this change."
                .into(),
        );
    }
    notes
}

/// What Windows 11 Setup requires, and whether the machine provides it.
pub fn windows_11_requirements(
    firmware: FirmwareKind,
    tpm: bool,
    vcpus: u32,
    memory_mib: u32,
    disk_gib: u32,
) -> Vec<(&'static str, bool)> {
    vec![
        ("UEFI", firmware != FirmwareKind::Bios),
        ("Secure Boot", firmware == FirmwareKind::UefiSecureBoot),
        ("TPM 2.0", tpm),
        ("2 processors", vcpus >= 2),
        ("4 GiB of memory", memory_mib >= 4096),
        ("64 GiB disk", disk_gib >= 64),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn firmware_without_keys_is_not_reported_as_on() {
        for (keys, expected) in [
            (SecureBootKeys::Enrolled, "On"),
            (SecureBootKeys::SwitchedOff, "Off in the firmware menu"),
            (SecureBootKeys::Missing, "Not active: no keys"),
            (SecureBootKeys::Expected, "On, not verified"),
            (SecureBootKeys::Unknown, "Unknown"),
        ] {
            assert_eq!(describe(FirmwareKind::UefiSecureBoot, keys).0, expected);
            assert_eq!(describe(FirmwareKind::Uefi, keys).0, "Off");
            assert_eq!(describe(FirmwareKind::Bios, keys).0, "Not available");
        }
        assert!(SecureBootKeys::Missing.can_be_added());
        assert!(!SecureBootKeys::Enrolled.can_be_added());
        assert!(!SecureBootKeys::SwitchedOff.can_be_added());
    }

    #[test]
    fn unsupported_combinations_say_why() {
        let (uefi, q35) = (FirmwareKind::Uefi, Chipset::Q35);
        assert!(unavailable(uefi, q35, None).is_none());
        assert!(unavailable(FirmwareKind::Bios, q35, None)
            .unwrap()
            .contains("UEFI"));
        assert!(unavailable(uefi, Chipset::I440fx, None)
            .unwrap()
            .contains("Q35"));
        let host = HostHardwareCapabilities {
            host_cpus: 4,
            cpu_pinning_supported: true,
            numa_supported: false,
            tpm_emulator_supported: true,
            firmware: Vec::new(),
        };
        assert!(unavailable(uefi, q35, Some(&host))
            .unwrap()
            .contains("edk2-ovmf"));
    }

    #[test]
    fn windows_11_needs_all_of_it() {
        let met = |firmware, tpm| {
            windows_11_requirements(firmware, tpm, 2, 4096, 64)
                .iter()
                .all(|(_, met)| *met)
        };
        assert!(met(FirmwareKind::UefiSecureBoot, true));
        assert!(!met(FirmwareKind::UefiSecureBoot, false));
        assert!(!met(FirmwareKind::Uefi, true));
        assert!(!met(FirmwareKind::Bios, true));
    }
}
