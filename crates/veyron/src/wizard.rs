use veyron_core::hardware::HostHardwareCapabilities;
use veyron_core::secure_boot;
use veyron_core::vm::config::{
    Chipset, DiskConfig, DiskFormat, DisplayChannel, FirmwareKind, NetworkAttachment,
    NetworkConfig, NetworkModel, StorageControllerKind, VmConfig,
};
use veyron_core::vm::{fresh_vm_id, DiskCreateSpec, VmCreateRequest};
use veyron_core::windows_media::{
    self, find_driver_disc, is_windows_disc, DriverDisc, StorageDriver, WindowsRelease,
};

/// The entries of the list of operating systems.
const WINDOWS_11: i32 = 0;
const WINDOWS: i32 = 1;
const LINUX: i32 = 2;

/// The entries of the list of disk connections.
const AUTOMATIC: i32 = 0;
const VIRTIO: i32 = 1;
const VIRTIO_SCSI: i32 = 2;

#[derive(Debug, Clone)]
pub struct CreateDraft {
    pub name: String,
    pub os_index: i32,
    pub description: String,
    pub use_iso: bool,
    pub iso_path: String,
    /// The installation media is a Windows disc. Set by `check_media`.
    pub iso_is_windows: bool,
    /// Attach the disc with the drivers for Windows, if it is usable.
    pub use_drivers: bool,
    pub driver_iso: String,
    /// Set by `check_media`.
    pub drivers: DriverDisc,
    pub accept_missing_drivers: bool,
    pub disk_bus_index: i32,
    pub vcpus: i32,
    pub memory_mib: i32,
    pub disk_gib: i32,
    pub disk_format_index: i32,
    /// 0 is legacy BIOS, 1 is UEFI.
    pub firmware_index: i32,
    pub secure_boot: bool,
    pub tpm: bool,
    pub chipset_index: i32,
    pub network_index: i32,
    pub bridge: String,
    pub display_index: i32,
    pub audio: bool,
    /// Open the GPU window for the new machine.
    pub assign_gpu: bool,
    pub confirmed: bool,
}

impl Default for CreateDraft {
    fn default() -> Self {
        Self {
            name: String::new(),
            os_index: LINUX,
            description: String::new(),
            use_iso: false,
            iso_path: String::new(),
            iso_is_windows: false,
            use_drivers: true,
            driver_iso: String::new(),
            drivers: DriverDisc::None,
            accept_missing_drivers: false,
            disk_bus_index: AUTOMATIC,
            vcpus: 2,
            memory_mib: 4096,
            disk_gib: 32,
            disk_format_index: 0,
            firmware_index: 1,
            secure_boot: false,
            tpm: false,
            chipset_index: 0,
            network_index: 0,
            bridge: "br0".into(),
            display_index: 0,
            audio: true,
            assign_gpu: false,
            confirmed: false,
        }
    }
}

impl CreateDraft {
    pub fn os_label(&self) -> &'static str {
        match self.os_index {
            WINDOWS_11 => "Windows 11",
            WINDOWS => "Windows",
            LINUX => "Linux",
            _ => "Other",
        }
    }

    pub fn firmware(&self) -> FirmwareKind {
        match self.firmware_index {
            0 => FirmwareKind::Bios,
            _ if self.secure_boot => FirmwareKind::UefiSecureBoot,
            _ => FirmwareKind::Uefi,
        }
    }

    /// Windows, as the user says or as the disc says.
    fn windows(&self) -> Option<WindowsRelease> {
        match self.os_index {
            WINDOWS_11 => Some(WindowsRelease::Windows11),
            WINDOWS => Some(WindowsRelease::Other),
            _ => (self.use_iso && self.iso_is_windows).then_some(WindowsRelease::Other),
        }
    }

    pub fn is_windows(&self) -> bool {
        self.windows().is_some()
    }

    /// Look at the discs again. Searches for a driver disc when the machine
    /// turns out to be for Windows and none was chosen yet.
    pub fn check_media(&mut self, search: impl Fn(&Self) -> Option<String>) {
        let before = self.is_windows();
        self.iso_is_windows = self.use_iso && is_windows_disc(&self.iso_path);
        if self.is_windows() && !before && self.driver_iso.trim().is_empty() {
            self.driver_iso = search(self).unwrap_or_default();
        }
        self.check_drivers();
    }

    fn check_drivers(&mut self) {
        self.drivers = DriverDisc::check(
            &self.driver_iso,
            self.wanted_bus(),
            self.windows().unwrap_or(WindowsRelease::Other),
        );
    }

    /// Search again because the user asked for it.
    pub fn search_drivers(&mut self, search: impl Fn(&Self) -> Option<String>) {
        if let Some(path) = search(self) {
            self.driver_iso = path;
            self.use_drivers = true;
        }
        self.check_drivers();
    }

    /// The usual places on this computer.
    pub fn find_drivers(&self) -> Option<String> {
        find_driver_disc(
            if self.use_iso { &self.iso_path } else { "" },
            self.wanted_bus(),
            self.windows()?,
        )
    }

    pub fn drivers_attached(&self) -> bool {
        self.is_windows() && self.use_drivers && self.drivers.is_ready()
    }

    fn wanted_bus(&self) -> StorageControllerKind {
        match self.disk_bus_index {
            AUTOMATIC | VIRTIO => StorageControllerKind::Virtio,
            VIRTIO_SCSI => StorageControllerKind::Scsi,
            _ => StorageControllerKind::Sata,
        }
    }

    /// The connection of the disk. Automatic is VirtIO, except for a Windows
    /// that would get no driver for it.
    pub fn disk_bus(&self) -> StorageControllerKind {
        if self.disk_bus_index == AUTOMATIC && self.is_windows() && !self.drivers_attached() {
            StorageControllerKind::Sata
        } else {
            self.wanted_bus()
        }
    }

    /// Windows has a driver for the Intel adapter, and none for VirtIO.
    fn network_model(&self) -> NetworkModel {
        if self.is_windows() && !self.drivers_attached() {
            NetworkModel::E1000
        } else {
            NetworkModel::Virtio
        }
    }

    /// The driver that Windows Setup will lack. Empty if it can see the disk.
    pub fn missing_driver_warning(&self) -> String {
        match StorageDriver::for_bus(self.disk_bus()) {
            Some(driver) if self.is_windows() && !self.drivers_attached() => format!(
                "Windows Setup will not find the virtual disk. The disk uses {}, whose driver {} is not on the installation media, and no driver disc will be attached. Attach one in step 2, or choose Automatic or SATA in step 4.",
                bus_name(self.disk_bus()),
                driver.name()
            ),
            _ => String::new(),
        }
    }

    pub fn can_create(&self) -> bool {
        self.confirmed && (self.missing_driver_warning().is_empty() || self.accept_missing_drivers)
    }

    /// The state of the driver disc, and what follows from it.
    pub fn drivers_status(&self) -> String {
        let Some(release) = self.windows() else {
            return String::new();
        };
        let state = self.drivers.describe(&self.driver_iso);
        let effect = if self.drivers_attached() {
            windows_media::setup_steps(self.disk_bus(), release).unwrap_or_else(|| {
                "The disk uses SATA, which Windows Setup sees without a driver.".into()
            })
        } else {
            let warning = self.missing_driver_warning();
            if warning.is_empty() {
                "Without the disc, the disk is connected through SATA and the network through an emulated Intel adapter. Windows supports both by itself, so the installation works, but they are slower than VirtIO.".into()
            } else {
                warning
            }
        };
        let hint = if self.iso_is_windows && !matches!(self.os_index, WINDOWS_11 | WINDOWS) {
            "The installation media is a Windows disc. Choose Windows 11 or Windows in step 1 to get the matching settings.\n\n"
        } else {
            ""
        };
        format!("{hint}{state}\n\n{effect}")
    }

    pub fn disk_bus_status(&self) -> String {
        let warning = self.missing_driver_warning();
        if !warning.is_empty() {
            return warning;
        }
        let automatic = self.disk_bus_index == AUTOMATIC;
        match (self.disk_bus(), self.is_windows()) {
            (StorageControllerKind::Sata, true) if automatic => "Now: SATA, because no usable driver disc is attached. Windows Setup sees the disk at once. VirtIO is faster; attach a driver disc in step 2 to use it.".into(),
            (StorageControllerKind::Sata, _) => "SATA works with every system without extra drivers. It is slower than VirtIO, because QEMU has to imitate a real controller.".into(),
            (bus, true) => format!(
                "{}: {}. The fastest connection. The driver is on the attached disc, and Windows Setup asks for it once.",
                if automatic { "Now" } else { "Selected" },
                bus_name(bus)
            ),
            (bus, false) => format!(
                "{}: {}. The fastest connection. Linux has the driver built in.",
                if automatic { "Now" } else { "Selected" },
                bus_name(bus)
            ),
        }
    }

    /// What to do in Windows Setup, for the message after the creation.
    pub fn setup_hint(&self) -> String {
        match self.windows().filter(|_| self.drivers_attached()) {
            Some(release) => windows_media::setup_steps(self.disk_bus(), release)
                .into_iter()
                .chain([windows_media::network_steps(release)])
                .collect::<Vec<_>>()
                .join(" "),
            None => String::new(),
        }
    }

    /// Choose what the operating system needs. Called when the user picks one.
    pub fn apply_os_defaults(&mut self, host: Option<&HostHardwareCapabilities>) {
        let windows_11 = self.os_index == WINDOWS_11;
        self.secure_boot = windows_11;
        self.tpm = windows_11;
        if windows_11 {
            self.firmware_index = 1;
            self.chipset_index = 0;
            self.vcpus = self.vcpus.max(2);
            self.memory_mib = self.memory_mib.max(4096);
            self.disk_gib = self.disk_gib.max(64);
        }
        self.drop_unsupported(host);
    }

    /// Switch off what this computer or the chosen hardware does not support.
    pub fn drop_unsupported(&mut self, host: Option<&HostHardwareCapabilities>) {
        self.secure_boot &= self.secure_boot_unavailable(host).is_none();
        self.tpm &= tpm_available(host);
    }

    pub fn secure_boot_unavailable(
        &self,
        host: Option<&HostHardwareCapabilities>,
    ) -> Option<&'static str> {
        secure_boot::unavailable(self.firmware(), self.chipset(), host)
    }

    pub fn secure_boot_status(&self, host: Option<&HostHardwareCapabilities>) -> String {
        if let Some(reason) = self.secure_boot_unavailable(host) {
            return reason.into();
        }
        let state = if self.secure_boot {
            "The machine starts only systems with a trusted signature. Veyron creates its UEFI variables with Microsoft's keys, which Windows and most large Linux distributions are signed for. Installation media without a signature, such as that of Arch Linux, does not start."
        } else {
            "The machine starts any system. Windows 11 requires Secure Boot."
        };
        match host.and_then(|host| host.firmware.iter().find(|item| item.secure_boot)) {
            Some(item) => format!("{state} Firmware: {}.", item.loader),
            None => state.into(),
        }
    }

    /// Which requirements of Windows 11 the machine meets. Empty for others.
    pub fn windows_11_status(&self) -> String {
        if self.os_index != WINDOWS_11 {
            return String::new();
        }
        let requirements = secure_boot::windows_11_requirements(
            self.firmware(),
            self.tpm,
            self.vcpus.max(0) as u32,
            self.memory_mib.max(0) as u32,
            self.disk_gib.max(0) as u32,
        );
        let missing = requirements
            .iter()
            .filter(|(_, met)| !met)
            .map(|(name, _)| *name)
            .collect::<Vec<_>>();
        if missing.is_empty() {
            "This machine has what Windows 11 Setup asks for: UEFI, Secure Boot, TPM 2.0, 2 processors, 4 GiB of memory, and a 64 GiB disk.".into()
        } else {
            format!(
                "Windows 11 Setup will refuse this machine. Missing: {}.",
                missing.join(", ")
            )
        }
    }

    pub fn chipset(&self) -> Chipset {
        if self.chipset_index == 1 {
            Chipset::I440fx
        } else {
            Chipset::Q35
        }
    }

    pub fn disk_format(&self) -> DiskFormat {
        if self.disk_format_index == 1 {
            DiskFormat::Raw
        } else {
            DiskFormat::Qcow2
        }
    }

    pub fn request(&self) -> Result<VmCreateRequest, String> {
        let mut config = VmConfig::new(fresh_vm_id(), self.name.trim());
        config.description = self.description.trim().to_string();
        config.os_type = self.os_label().to_ascii_lowercase();
        config.firmware = self.firmware();
        config.chipset = self.chipset();
        config.tpm = self.tpm;
        config.cpu.cores = self.vcpus.max(1) as u16;
        config.cpu.sockets = 1;
        config.cpu.threads = 1;
        config.memory.size_mib = self.memory_mib.max(0) as u32;
        config.display = match self.display_index {
            1 => DisplayChannel::Vnc,
            2 => DisplayChannel::None,
            _ => DisplayChannel::Spice,
        };
        config.audio = self.audio;
        config.networks = vec![network_from_draft(self)];
        config.disks = vec![DiskConfig {
            path: String::new(),
            format: self.disk_format(),
            controller: self.disk_bus(),
            bootable: true,
            readonly: false,
        }];

        Ok(VmCreateRequest {
            config,
            disk: DiskCreateSpec {
                size_gib: self.disk_gib.max(0) as u32,
                format: self.disk_format(),
            },
            iso_path: if self.use_iso {
                Some(self.iso_path.trim().to_string())
            } else {
                None
            },
            driver_iso_path: self
                .drivers_attached()
                .then(|| self.driver_iso.trim().to_string()),
            accept_missing_drivers: self.accept_missing_drivers,
            confirmed: self.confirmed,
        })
    }

    pub fn review_lines(&self) -> Vec<(String, String)> {
        let gpu = if self.assign_gpu {
            "Emulated graphics. The GPU window opens after creation."
        } else {
            "Emulated graphics"
        };
        let mut lines = vec![
            ("Name".into(), self.name.clone()),
            ("Operating system".into(), self.os_label().into()),
            (
                "Installation media".into(),
                if self.use_iso {
                    self.iso_path.clone()
                } else {
                    "None".into()
                },
            ),
            ("Processors".into(), format!("{} vCPU", self.vcpus)),
            ("Memory".into(), format!("{} MiB", self.memory_mib)),
            (
                "Virtual disk".into(),
                format!(
                    "{} GiB {}, {}",
                    self.disk_gib,
                    if self.disk_format_index == 1 {
                        "raw"
                    } else {
                        "qcow2"
                    },
                    bus_name(self.disk_bus())
                ),
            ),
            (
                "Firmware".into(),
                match self.firmware_index {
                    0 => "Legacy BIOS".into(),
                    _ => "UEFI".into(),
                },
            ),
            (
                "Secure Boot".into(),
                match self.firmware() {
                    FirmwareKind::UefiSecureBoot => "On, with Microsoft's keys".into(),
                    FirmwareKind::Uefi => "Off".into(),
                    FirmwareKind::Bios => "Not available with legacy BIOS".into(),
                },
            ),
            (
                "Virtual TPM 2.0".into(),
                if self.tpm { "Enabled" } else { "Disabled" }.into(),
            ),
            (
                "Chipset".into(),
                if self.chipset_index == 1 {
                    "i440FX".into()
                } else {
                    "Q35".into()
                },
            ),
            (
                "Network".into(),
                format!(
                    "{}, {}",
                    match self.network_index {
                        1 => "User-mode networking".into(),
                        2 => format!("Bridged ({})", self.bridge),
                        _ => "NAT".to_string(),
                    },
                    match self.network_model() {
                        NetworkModel::Virtio => "VirtIO adapter",
                        _ => "Intel adapter",
                    }
                ),
            ),
            (
                "Display".into(),
                match self.display_index {
                    1 => "VNC".into(),
                    2 => "None".into(),
                    _ => "SPICE".into(),
                },
            ),
            (
                "Audio".into(),
                if self.audio && matches!(self.display_index, 1 | 2) {
                    "None, only SPICE displays carry sound".into()
                } else if self.audio {
                    "Enabled".into()
                } else {
                    "Disabled".into()
                },
            ),
            ("GPU assignment".into(), gpu.into()),
            ("Initial power state".into(), "Powered off".into()),
        ];
        let status = self.windows_11_status();
        if !status.is_empty() {
            lines.push(("Windows 11".into(), status));
        }
        if self.is_windows() {
            let drivers = match self.drivers_attached() {
                true => self.driver_iso.trim().to_string(),
                false => "None".into(),
            };
            lines.insert(3, ("Windows driver disc".into(), drivers));
            let warning = self.missing_driver_warning();
            let setup = self.setup_hint();
            if !warning.is_empty() {
                lines.push(("Warning".into(), warning));
            } else if !setup.is_empty() {
                lines.push(("In Windows Setup".into(), setup));
            }
        }
        lines
    }
}

fn bus_name(bus: StorageControllerKind) -> &'static str {
    match bus {
        StorageControllerKind::Virtio => "VirtIO",
        StorageControllerKind::Scsi => "VirtIO SCSI",
        StorageControllerKind::Sata => "SATA",
        StorageControllerKind::Ide => "IDE",
        StorageControllerKind::Nvme => "NVMe",
    }
}

pub fn tpm_available(host: Option<&HostHardwareCapabilities>) -> bool {
    host.is_none_or(|host| host.tpm_emulator_supported)
}

fn network_from_draft(draft: &CreateDraft) -> NetworkConfig {
    let attachment = match draft.network_index {
        1 => NetworkAttachment::Isolated,
        2 => NetworkAttachment::Bridged,
        _ => NetworkAttachment::Nat,
    };
    NetworkConfig {
        attachment,
        model: draft.network_model(),
        bridge: if attachment == NetworkAttachment::Bridged {
            Some(draft.bridge.trim().to_string())
        } else {
            None
        },
        mac_address: None,
    }
}

pub fn step_title(step: i32) -> &'static str {
    match step {
        0 => "Name and operating system",
        1 => "Installation media",
        2 => "CPU and memory",
        3 => "Virtual disk",
        4 => "Firmware and chipset",
        5 => "Network",
        6 => "Display and audio",
        7 => "GPU assignment",
        _ => "Review and confirmation",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn draft_defaults_match_product_defaults() {
        let draft = CreateDraft {
            name: "linux-guest".into(),
            confirmed: true,
            ..CreateDraft::default()
        };
        let request = draft.request().unwrap();
        request.validate().unwrap();
        assert_eq!(request.config.chipset, Chipset::Q35);
        assert_eq!(request.config.firmware, FirmwareKind::Uefi);
        assert!(!request.config.tpm);
        assert_eq!(request.disk.format, DiskFormat::Qcow2);
        assert_eq!(request.config.gpu.role, veyron_core::gpu::GpuRole::Emulated);
    }

    #[test]
    fn review_includes_confirmation_categories() {
        let draft = CreateDraft {
            name: "linux-guest".into(),
            ..CreateDraft::default()
        };
        let lines = draft.review_lines();
        assert!(lines.iter().any(|(label, _)| label == "GPU assignment"));
        assert!(lines
            .iter()
            .any(|(label, value)| label == "Initial power state" && value == "Powered off"));
    }

    fn host(secure_boot: bool, tpm: bool) -> HostHardwareCapabilities {
        HostHardwareCapabilities {
            host_cpus: 8,
            cpu_pinning_supported: true,
            numa_supported: false,
            tpm_emulator_supported: tpm,
            firmware: [false, true]
                .map(|secure| veyron_core::hardware::FirmwareConfig {
                    name: "OVMF".into(),
                    loader: "/firmware/code.fd".into(),
                    vars_template: "/firmware/vars.fd".into(),
                    secure_boot: secure,
                    available: !secure || secure_boot,
                })
                .to_vec(),
        }
    }

    #[test]
    fn windows_11_gets_everything_its_setup_asks_for() {
        let host = host(true, true);
        let mut draft = CreateDraft {
            name: "win11".into(),
            os_index: WINDOWS_11,
            chipset_index: 1,
            firmware_index: 0,
            memory_mib: 8192,
            confirmed: true,
            ..CreateDraft::default()
        };
        assert!(draft.windows_11_status().contains("refuse"));
        draft.apply_os_defaults(Some(&host));
        let request = draft.request().unwrap();
        request.validate().unwrap();
        assert_eq!(request.config.firmware, FirmwareKind::UefiSecureBoot);
        assert_eq!(request.config.chipset, Chipset::Q35);
        assert!(request.config.tpm);
        assert_eq!(request.config.memory.size_mib, 8192, "more is kept");
        assert_eq!(request.disk.size_gib, 64);
        assert!(draft.windows_11_status().starts_with("This machine has"));

        // Every part stays the choice of the user.
        draft.secure_boot = false;
        draft.drop_unsupported(Some(&host));
        assert_eq!(draft.firmware(), FirmwareKind::Uefi);
        assert!(draft.windows_11_status().contains("Missing: Secure Boot."));
    }

    #[test]
    fn secure_boot_is_not_offered_where_it_cannot_work() {
        let supported = host(true, true);
        let on = CreateDraft {
            secure_boot: true,
            tpm: true,
            ..CreateDraft::default()
        };
        let after = |change: fn(&mut CreateDraft), host| {
            let mut draft = on.clone();
            change(&mut draft);
            draft.drop_unsupported(Some(host));
            draft
        };
        assert!(after(|_| (), &supported).secure_boot);
        let bios = after(|draft| draft.firmware_index = 0, &supported);
        assert_eq!(bios.firmware(), FirmwareKind::Bios);
        assert!(!bios.secure_boot && bios.tpm);
        assert!(bios.secure_boot_status(Some(&supported)).contains("UEFI"));
        assert!(!after(|draft| draft.chipset_index = 1, &supported).secure_boot);

        let old = host(false, false);
        let draft = after(|_| (), &old);
        assert!(!draft.secure_boot && !draft.tpm);
        assert!(draft.secure_boot_status(Some(&old)).contains("edk2-ovmf"));
    }

    /// A folder with a Windows disc and driver discs.
    struct Discs(std::path::PathBuf);

    impl Discs {
        fn new(name: &str) -> Self {
            let path =
                std::env::temp_dir().join(format!("veyron-wizard-{name}-{}", std::process::id()));
            std::fs::create_dir_all(&path).unwrap();
            let folder = Self(path);
            use veyron_core::windows_media::samples;
            std::fs::write(folder.at("windows.iso"), samples::windows()).unwrap();
            let both = samples::drivers(&["viostor", "vioscsi"]);
            std::fs::write(folder.at("both.iso"), both).unwrap();
            let block = samples::drivers(&["viostor"]);
            std::fs::write(folder.at("block.iso"), block).unwrap();
            folder
        }

        fn at(&self, name: &str) -> String {
            self.0.join(name).display().to_string()
        }

        /// Windows 11 from this disc, with what the search finds.
        fn draft(&self, found: Option<&str>) -> CreateDraft {
            let mut draft = CreateDraft {
                name: "win11".into(),
                use_iso: true,
                iso_path: self.at("windows.iso"),
                confirmed: true,
                ..CreateDraft::default()
            };
            draft.check_media(|_| None);
            draft.os_index = WINDOWS_11;
            draft.apply_os_defaults(None);
            draft.driver_iso = found.map(|name| self.at(name)).unwrap_or_default();
            draft.check_media(|_| None);
            draft
        }
    }

    impl Drop for Discs {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn bus_of(request: &VmCreateRequest) -> StorageControllerKind {
        request.config.disks[0].controller
    }

    #[test]
    fn windows_uses_virtio_with_drivers_and_sata_without() {
        let discs = Discs::new("automatic");
        let draft = discs.draft(Some("both.iso"));
        let request = draft.request().unwrap();
        request.validate().unwrap();
        assert_eq!(bus_of(&request), StorageControllerKind::Virtio);
        assert_eq!(request.driver_iso_path, Some(discs.at("both.iso")));
        assert_eq!(request.iso_path, Some(discs.at("windows.iso")));
        assert_eq!(request.config.networks[0].model, NetworkModel::Virtio);
        assert!(draft.setup_hint().contains("viostor\\w11\\amd64"));
        assert!(draft.setup_hint().contains("NetKVM\\w11\\amd64"));
        assert!(draft.can_create());

        let draft = discs.draft(None);
        let request = draft.request().unwrap();
        request.validate().unwrap();
        assert_eq!(bus_of(&request), StorageControllerKind::Sata);
        assert_eq!(request.driver_iso_path, None);
        assert_eq!(request.config.networks[0].model, NetworkModel::E1000);
        assert!(draft.drivers_status().contains("Download"));
        assert!(draft.disk_bus_status().contains("Now: SATA"));
        assert!(draft.setup_hint().is_empty() && draft.can_create());

        // A file that is no driver disc, or that the user does not want.
        let wrong = discs.draft(Some("windows.iso"));
        assert_eq!(wrong.disk_bus(), StorageControllerKind::Sata);
        let mut declined = discs.draft(Some("both.iso"));
        declined.use_drivers = false;
        assert_eq!(declined.disk_bus(), StorageControllerKind::Sata);
        assert_eq!(declined.request().unwrap().driver_iso_path, None);
    }

    #[test]
    fn a_disk_that_setup_cannot_see_has_to_be_accepted() {
        let discs = Discs::new("warning");
        for (index, disc, driver) in [
            (VIRTIO, None, "viostor"),
            (VIRTIO_SCSI, Some("block.iso"), "vioscsi"),
        ] {
            let mut draft = discs.draft(disc);
            draft.disk_bus_index = index;
            draft.check_media(|_| None);
            assert!(draft.missing_driver_warning().contains(driver));
            assert!(draft
                .review_lines()
                .iter()
                .any(|(name, _)| name == "Warning"));
            assert!(!draft.can_create());
            assert!(draft.request().unwrap().validate().is_err());
            draft.accept_missing_drivers = true;
            assert!(draft.can_create());
            draft.request().unwrap().validate().unwrap();
        }
        let mut scsi = discs.draft(Some("both.iso"));
        scsi.disk_bus_index = VIRTIO_SCSI;
        scsi.check_media(|_| None);
        assert!(scsi.drivers_status().contains("vioscsi\\w11\\amd64"));
        let request = scsi.request().unwrap();
        request.validate().unwrap();
        assert_eq!(bus_of(&request), StorageControllerKind::Scsi);
    }

    #[test]
    fn drivers_are_searched_when_windows_is_recognized() {
        let discs = Discs::new("search");
        let found = |_: &CreateDraft| Some(discs.at("both.iso"));
        // The disc says that it is Windows. The user chose nothing yet.
        let mut draft = CreateDraft {
            name: "guest".into(),
            use_iso: true,
            iso_path: discs.at("windows.iso"),
            ..CreateDraft::default()
        };
        draft.check_media(found);
        assert!(draft.drivers_attached());
        assert!(draft.drivers_status().contains("step 1"));
        // A path that the user removed does not come back by itself.
        draft.driver_iso.clear();
        draft.check_media(found);
        assert!(!draft.drivers_attached());
        draft.search_drivers(found);
        assert!(draft.drivers_attached());

        // Linux needs none of this.
        let mut linux = CreateDraft {
            name: "linux".into(),
            use_iso: true,
            iso_path: discs.at("both.iso"),
            confirmed: true,
            ..CreateDraft::default()
        };
        linux.check_media(found);
        assert!(!linux.is_windows() && linux.drivers_status().is_empty());
        let request = linux.request().unwrap();
        request.validate().unwrap();
        assert_eq!(bus_of(&request), StorageControllerKind::Virtio);
        assert_eq!(request.driver_iso_path, None);
    }
}
