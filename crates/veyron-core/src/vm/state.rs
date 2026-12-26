/// Runtime power state of a virtual machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VmPowerState {
    Undefined,
    ShutOff,
    Running,
    Paused,
    /// The guest put itself to sleep (ACPI S3). Its processors do not run, and
    /// only a wake-up, not a resume, continues it.
    Asleep,
    Saved,
    Crashed,
}

impl VmPowerState {
    /// Whether the machine exists in memory and holds its devices, whether or
    /// not its processors run.
    pub fn is_active(self) -> bool {
        matches!(self, Self::Running | Self::Paused | Self::Asleep)
    }
}

/// Why a machine is in its state, as far as the hypervisor tells.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StateReason {
    /// Nothing worth telling.
    #[default]
    Ordinary,
    /// Someone asked for the pause, in Veyron or another program.
    PausedByUser,
    /// Paused for a moment for a snapshot, a save, or a migration.
    Working,
    DiskError,
    Watchdog,
    GuestCrashed,
    /// Paused, and libvirt does not know why. QEMU does this after an internal
    /// error.
    Unexplained,
    GuestSleeps,
    WokeUp,
    Resumed,
    GuestShutdown,
    ForcedOff,
    QemuEnded,
    StartFailed,
}

impl StateReason {
    /// For the user, or empty.
    pub fn describe(self) -> &'static str {
        match self {
            Self::Ordinary => "",
            Self::PausedByUser => "Paused on request.",
            Self::Working => "Paused for a moment by a snapshot, a save, or a migration.",
            Self::DiskError => "QEMU paused it because reading or writing a disk failed. Check the free space and the disk of the host, then resume.",
            Self::Watchdog => "The watchdog of the machine paused it because the guest no longer answered.",
            Self::GuestCrashed => "The operating system in the guest crashed.",
            Self::Unexplained => "QEMU stopped it without a request, and libvirt knows no reason. This is typical of an internal error; the QEMU log of the machine has the details.",
            Self::GuestSleeps => "The guest went to sleep by itself. Its programs stand still until it is resumed.",
            Self::WokeUp => "The guest woke up.",
            Self::Resumed => "Resumed.",
            Self::GuestShutdown => "The guest shut down.",
            Self::ForcedOff => "It was forced off.",
            Self::QemuEnded => "QEMU ended unexpectedly.",
            Self::StartFailed => "It could not start.",
        }
    }

    /// Whether the machine stopped although nobody wanted it.
    pub fn is_problem(self) -> bool {
        matches!(
            self,
            Self::DiskError
                | Self::Watchdog
                | Self::GuestCrashed
                | Self::Unexplained
                | Self::QemuEnded
        )
    }
}

/// Compact listing used by the machine inventory UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VmSummary {
    pub id: crate::ids::VmId,
    pub name: String,
    pub state: VmPowerState,
    pub reason: StateReason,
}

/// Read-only details shown in the VM details panel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VmDetails {
    pub id: crate::ids::VmId,
    pub name: String,
    pub title: String,
    pub description: String,
    pub state: VmPowerState,
    pub reason: StateReason,
    pub memory_mib: u32,
    pub vcpus: u32,
    pub os_type: String,
    pub firmware: String,
    pub chipset: String,
    pub storage: String,
    pub network: String,
    pub display: String,
    pub gpu_assignment: String,
    pub audio: String,
    pub usb: String,
    pub tpm: String,
    /// Whether the guest may put itself to sleep or hibernate.
    pub guest_sleep: bool,
}
