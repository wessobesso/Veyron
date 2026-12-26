use crate::error::{Error, Result};
use crate::vm::config::{Chipset, FirmwareKind};

/// One discovered OVMF firmware image set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FirmwareConfig {
    pub name: String,
    pub loader: String,
    pub vars_template: String,
    pub secure_boot: bool,
    pub available: bool,
}

/// Host capabilities used to identify unsupported hardware configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostHardwareCapabilities {
    pub host_cpus: u32,
    pub cpu_pinning_supported: bool,
    pub numa_supported: bool,
    pub tpm_emulator_supported: bool,
    pub firmware: Vec<FirmwareConfig>,
}

impl HostHardwareCapabilities {
    pub fn secure_boot_available(&self) -> bool {
        self.firmware
            .iter()
            .any(|item| item.secure_boot && item.available)
    }

    pub fn uefi_available(&self) -> bool {
        self.firmware
            .iter()
            .any(|item| !item.secure_boot && item.available)
    }

    pub fn firmware_status(&self, firmware: FirmwareKind) -> String {
        match firmware {
            FirmwareKind::Bios => "Legacy BIOS. The machine has no UEFI variables.".into(),
            FirmwareKind::Uefi => {
                if self.uefi_available() {
                    format_firmware(self.firmware.iter().find(|item| !item.secure_boot))
                } else {
                    "UEFI firmware was not found. Install the package edk2-ovmf.".into()
                }
            }
            FirmwareKind::UefiSecureBoot => {
                if self.secure_boot_available() {
                    format_firmware(self.firmware.iter().find(|item| item.secure_boot))
                } else {
                    "UEFI firmware with Secure Boot was not found. Install the package edk2-ovmf."
                        .into()
                }
            }
        }
    }
}

fn format_firmware(config: Option<&FirmwareConfig>) -> String {
    match config {
        Some(item) if item.available => {
            format!("Firmware for a new or changed machine: {}", item.loader)
        }
        _ => "Firmware files were not found.".into(),
    }
}

/// Virtual TPM configuration stored on a guest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TpmSettings {
    pub enabled: bool,
    pub version: String,
    pub model: String,
    pub backend: String,
    pub source_path: String,
}

impl Default for TpmSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            version: "2.0".into(),
            model: "tpm-crb".into(),
            backend: "emulator".into(),
            source_path: String::new(),
        }
    }
}

impl TpmSettings {
    pub fn emulator_v2(chipset: Chipset) -> Self {
        Self {
            enabled: true,
            version: "2.0".into(),
            model: default_tpm_model(chipset).into(),
            backend: "emulator".into(),
            source_path: String::new(),
        }
    }

    pub fn label(&self) -> String {
        if !self.enabled {
            return "None".into();
        }
        if self.source_path.trim().is_empty() {
            format!("{} {} ({})", self.model, self.version, self.backend)
        } else {
            format!(
                "{} {} ({}, {})",
                self.model, self.version, self.backend, self.source_path
            )
        }
    }
}

/// CPU pinning entry for one virtual CPU.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CpuPin {
    pub vcpu: u32,
    pub cpuset: String,
}

/// NUMA cell assigned to a guest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NumaCell {
    pub id: u32,
    pub cpus: String,
    pub memory_mib: u32,
}

/// Virtual pointing device selection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputSettings {
    pub pointing_device: String,
}

impl Default for InputSettings {
    fn default() -> Self {
        Self {
            pointing_device: "usb-tablet".into(),
        }
    }
}

/// Watchdog device selection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchdogSettings {
    pub model: String,
    pub action: String,
}

impl Default for WatchdogSettings {
    fn default() -> Self {
        Self {
            model: "none".into(),
            action: "reset".into(),
        }
    }
}

/// Guest clock timer policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClockTimerSettings {
    pub rtc_tickpolicy: String,
    pub pit_tickpolicy: String,
    pub hpet_present: bool,
}

impl Default for ClockTimerSettings {
    fn default() -> Self {
        Self {
            rtc_tickpolicy: "catchup".into(),
            pit_tickpolicy: "delay".into(),
            hpet_present: false,
        }
    }
}

pub fn default_tpm_model(chipset: Chipset) -> &'static str {
    match chipset {
        Chipset::Q35 => "tpm-crb",
        Chipset::I440fx => "tpm-tis",
    }
}

pub fn validate_tpm(chipset: Chipset, firmware: FirmwareKind, tpm: &TpmSettings) -> Result<()> {
    if !tpm.enabled {
        return Ok(());
    }
    if tpm.backend.trim() != "emulator" && tpm.backend.trim() != "passthrough" {
        return Err(Error::InvalidConfig(
            "TPM backend must be emulator or an existing passthrough device".into(),
        ));
    }
    if tpm.backend.trim() == "emulator" && tpm.version.trim() != "2.0" {
        return Err(Error::InvalidConfig(
            "emulator-backed TPM configuration supports version 2.0".into(),
        ));
    }
    match tpm.model.trim() {
        "tpm-crb" | "tpm-tis" | "tpm-tis-device" => {}
        other => {
            return Err(Error::InvalidConfig(format!(
                "TPM model {other} is not supported"
            )));
        }
    }
    if tpm.model.trim() == "tpm-crb" && chipset == Chipset::I440fx {
        return Err(Error::InvalidConfig(
            "tpm-crb requires the Q35 chipset; use tpm-tis on i440FX".into(),
        ));
    }
    if matches!(firmware, FirmwareKind::Bios) && tpm.model.trim() == "tpm-crb" {
        return Err(Error::InvalidConfig(
            "tpm-crb requires UEFI firmware".into(),
        ));
    }
    Ok(())
}

pub fn validate_firmware_choice(
    chipset: Chipset,
    firmware: FirmwareKind,
    capabilities: Option<&HostHardwareCapabilities>,
) -> Result<()> {
    if matches!(firmware, FirmwareKind::UefiSecureBoot) && chipset == Chipset::I440fx {
        return Err(Error::InvalidConfig(
            "UEFI Secure Boot requires the Q35 chipset".into(),
        ));
    }
    if let Some(capabilities) = capabilities {
        match firmware {
            FirmwareKind::Bios => {}
            FirmwareKind::Uefi if !capabilities.uefi_available() => {
                return Err(Error::InvalidConfig(
                    "UEFI firmware was not found. Install the package edk2-ovmf.".into(),
                ));
            }
            FirmwareKind::UefiSecureBoot if !capabilities.secure_boot_available() => {
                return Err(Error::InvalidConfig(
                    "UEFI firmware with Secure Boot was not found. Install the package edk2-ovmf."
                        .into(),
                ));
            }
            _ => {}
        }
    }
    Ok(())
}

pub fn validate_cpu_model(model: &str, host_passthrough: bool) -> Result<()> {
    if host_passthrough {
        return Ok(());
    }
    match model.trim() {
        "" | "host-model" | "host-passthrough" | "qemu64" | "kvm64" | "Haswell"
        | "Skylake-Client" | "EPYC" | "max" => Ok(()),
        other
            if other
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.')) =>
        {
            Ok(())
        }
        other => Err(Error::InvalidConfig(format!(
            "CPU model {other} is not a supported libvirt value"
        ))),
    }
}

pub fn validate_cpu_pinning(
    pins: &[CpuPin],
    vcpus: u32,
    capabilities: Option<&HostHardwareCapabilities>,
) -> Result<()> {
    if pins.is_empty() {
        return Ok(());
    }
    if let Some(capabilities) = capabilities {
        if !capabilities.cpu_pinning_supported {
            return Err(Error::InvalidConfig(
                "CPU pinning is not supported on this host".into(),
            ));
        }
        for pin in pins {
            validate_cpuset(&pin.cpuset, capabilities.host_cpus)?;
        }
    }
    for pin in pins {
        if pin.vcpu >= vcpus {
            return Err(Error::InvalidConfig(
                "CPU pinning refers to a vCPU that is not configured".into(),
            ));
        }
        if pin.cpuset.trim().is_empty() {
            return Err(Error::InvalidConfig(
                "CPU pinning requires a host CPU set".into(),
            ));
        }
        parse_cpuset(&pin.cpuset)?;
    }
    Ok(())
}

pub fn validate_numa(cells: &[NumaCell], vcpus: u32, memory_mib: u32) -> Result<()> {
    if cells.is_empty() {
        return Ok(());
    }
    let mut total_memory = 0u32;
    for cell in cells {
        if cell.memory_mib == 0 {
            return Err(Error::InvalidConfig(
                "NUMA cell memory must be greater than zero".into(),
            ));
        }
        if cell.cpus.trim().is_empty() {
            return Err(Error::InvalidConfig("NUMA cells require a CPU set".into()));
        }
        for cpu in parse_cpuset(&cell.cpus)? {
            if cpu >= vcpus {
                return Err(Error::InvalidConfig(
                    "NUMA configuration refers to a vCPU that is not configured".into(),
                ));
            }
        }
        total_memory = total_memory.saturating_add(cell.memory_mib);
    }
    if total_memory != memory_mib {
        return Err(Error::InvalidConfig(
            "NUMA cell memory must add up to the guest memory size".into(),
        ));
    }
    Ok(())
}

pub fn validate_memory_balloon(memory_mib: u32, current_mib: u32, ballooning: bool) -> Result<()> {
    if current_mib == 0 || current_mib > memory_mib {
        return Err(Error::InvalidConfig(
            "current memory must be between 1 MiB and the configured maximum".into(),
        ));
    }
    if !ballooning && current_mib != memory_mib {
        return Err(Error::InvalidConfig(
            "current memory can differ from maximum memory only when ballooning is enabled".into(),
        ));
    }
    Ok(())
}

pub fn validate_input(pointing_device: &str) -> Result<()> {
    match pointing_device.trim() {
        "none" | "usb-tablet" | "virtio-tablet" | "ps2" => Ok(()),
        other => Err(Error::InvalidConfig(format!(
            "pointing device {other} is not supported"
        ))),
    }
}

pub fn validate_watchdog(watchdog: &WatchdogSettings) -> Result<()> {
    match watchdog.model.trim() {
        "none" => Ok(()),
        "i6300esb" | "ib700" | "itco" => match watchdog.action.trim() {
            "reset" | "shutdown" | "poweroff" | "pause" | "none" | "dump" | "inject-nmi" => Ok(()),
            other => Err(Error::InvalidConfig(format!(
                "watchdog action {other} is not supported"
            ))),
        },
        other => Err(Error::InvalidConfig(format!(
            "watchdog model {other} is not supported"
        ))),
    }
}

pub fn validate_timer_policy(value: &str, label: &str) -> Result<()> {
    match value.trim() {
        "catchup" | "delay" | "merge" | "discard" => Ok(()),
        other => Err(Error::InvalidConfig(format!(
            "{label} tick policy {other} is not supported"
        ))),
    }
}

pub fn parse_cpuset(value: &str) -> Result<Vec<u32>> {
    let mut cpus = Vec::new();
    for part in value.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        if let Some((start, end)) = part.split_once('-') {
            let start: u32 = start.trim().parse().map_err(|_| {
                Error::InvalidConfig("CPU sets must use numbers and ranges such as 0-3,5".into())
            })?;
            let end: u32 = end.trim().parse().map_err(|_| {
                Error::InvalidConfig("CPU sets must use numbers and ranges such as 0-3,5".into())
            })?;
            if end < start {
                return Err(Error::InvalidConfig("CPU set ranges must increase".into()));
            }
            cpus.extend(start..=end);
        } else {
            let cpu: u32 = part.parse().map_err(|_| {
                Error::InvalidConfig("CPU sets must use numbers and ranges such as 0-3,5".into())
            })?;
            cpus.push(cpu);
        }
    }
    if cpus.is_empty() {
        return Err(Error::InvalidConfig("CPU set must not be empty".into()));
    }
    Ok(cpus)
}

fn validate_cpuset(value: &str, host_cpus: u32) -> Result<()> {
    for cpu in parse_cpuset(value)? {
        if cpu >= host_cpus {
            return Err(Error::InvalidConfig(format!(
                "CPU set refers to host CPU {cpu}, which is not present"
            )));
        }
    }
    Ok(())
}

pub fn format_cpu_pins(pins: &[CpuPin]) -> String {
    pins.iter()
        .map(|pin| format!("{}:{}", pin.vcpu, pin.cpuset))
        .collect::<Vec<_>>()
        .join(",")
}

pub fn parse_cpu_pins(value: &str) -> Result<Vec<CpuPin>> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    let mut pins = Vec::new();
    for part in trimmed.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let Some((vcpu, cpuset)) = part.split_once(':') else {
            return Err(Error::InvalidConfig(
                "CPU pinning must use vcpu:cpuset entries such as 0:0-1,1:2".into(),
            ));
        };
        let vcpu = vcpu.trim().parse().map_err(|_| {
            Error::InvalidConfig("CPU pinning vCPU indexes must be decimal integers".into())
        })?;
        pins.push(CpuPin {
            vcpu,
            cpuset: cpuset.trim().to_string(),
        });
    }
    Ok(pins)
}

pub fn format_numa_cells(cells: &[NumaCell]) -> String {
    cells
        .iter()
        .map(|cell| format!("{}:{}:{}", cell.id, cell.cpus, cell.memory_mib))
        .collect::<Vec<_>>()
        .join(";")
}

pub fn parse_numa_cells(value: &str) -> Result<Vec<NumaCell>> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    let mut cells = Vec::new();
    for part in trimmed.split(';') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let bits: Vec<&str> = part.split(':').collect();
        if bits.len() != 3 {
            return Err(Error::InvalidConfig(
                "NUMA cells must use id:cpus:memoryMiB entries such as 0:0-1:1024".into(),
            ));
        }
        cells.push(NumaCell {
            id: bits[0].trim().parse().map_err(|_| {
                Error::InvalidConfig("NUMA cell IDs must be decimal integers".into())
            })?,
            cpus: bits[1].trim().to_string(),
            memory_mib: bits[2].trim().parse().map_err(|_| {
                Error::InvalidConfig("NUMA cell memory must be a decimal MiB value".into())
            })?,
        });
    }
    Ok(cells)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tpm_crb_is_refused_on_i440fx_and_bios() {
        let tpm = TpmSettings::emulator_v2(Chipset::Q35);
        validate_tpm(Chipset::Q35, FirmwareKind::Uefi, &tpm).unwrap();
        assert!(matches!(
            validate_tpm(Chipset::I440fx, FirmwareKind::Uefi, &tpm),
            Err(Error::InvalidConfig(_))
        ));
        assert!(matches!(
            validate_tpm(Chipset::Q35, FirmwareKind::Bios, &tpm),
            Err(Error::InvalidConfig(_))
        ));
        let tis = TpmSettings {
            model: "tpm-tis".into(),
            ..TpmSettings::emulator_v2(Chipset::I440fx)
        };
        validate_tpm(Chipset::I440fx, FirmwareKind::Bios, &tis).unwrap();
    }

    #[test]
    fn secure_boot_requires_q35_and_available_firmware() {
        validate_firmware_choice(Chipset::Q35, FirmwareKind::UefiSecureBoot, None).unwrap();
        assert!(matches!(
            validate_firmware_choice(Chipset::I440fx, FirmwareKind::UefiSecureBoot, None),
            Err(Error::InvalidConfig(_))
        ));
        let capabilities = HostHardwareCapabilities {
            host_cpus: 4,
            cpu_pinning_supported: true,
            numa_supported: false,
            tpm_emulator_supported: true,
            firmware: vec![FirmwareConfig {
                name: "OVMF".into(),
                loader: "/usr/share/edk2/x64/OVMF_CODE.4m.fd".into(),
                vars_template: "/usr/share/edk2/x64/OVMF_VARS.4m.fd".into(),
                secure_boot: false,
                available: true,
            }],
        };
        assert!(matches!(
            validate_firmware_choice(
                Chipset::Q35,
                FirmwareKind::UefiSecureBoot,
                Some(&capabilities)
            ),
            Err(Error::InvalidConfig(_))
        ));
    }

    #[test]
    fn pinning_and_numa_reject_missing_vcpus() {
        assert!(matches!(
            validate_cpu_pinning(
                &[CpuPin {
                    vcpu: 4,
                    cpuset: "0".into()
                }],
                2,
                None
            ),
            Err(Error::InvalidConfig(_))
        ));
        validate_numa(
            &[NumaCell {
                id: 0,
                cpus: "0-1".into(),
                memory_mib: 1024,
            }],
            2,
            1024,
        )
        .unwrap();
        assert!(matches!(
            validate_numa(
                &[NumaCell {
                    id: 0,
                    cpus: "0-1".into(),
                    memory_mib: 512,
                }],
                2,
                1024
            ),
            Err(Error::InvalidConfig(_))
        ));
        let pins = parse_cpu_pins("0:0-1,1:2").unwrap();
        assert_eq!(format_cpu_pins(&pins), "0:0-1,1:2");
        let cells = parse_numa_cells("0:0-1:1024").unwrap();
        assert_eq!(cells[0].memory_mib, 1024);
    }

    #[test]
    fn balloon_current_memory_cannot_exceed_maximum() {
        validate_memory_balloon(1024, 1024, false).unwrap();
        validate_memory_balloon(1024, 768, true).unwrap();
        assert!(matches!(
            validate_memory_balloon(1024, 768, false),
            Err(Error::InvalidConfig(_))
        ));
    }
}
