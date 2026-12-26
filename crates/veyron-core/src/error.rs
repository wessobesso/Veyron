use crate::status::BackendKind;

/// Errors returned by Veyron domain ports and adapters.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The requested backend is present as a port but is not wired yet.
    #[error("{backend} is not connected: {reason}")]
    BackendNotReady {
        backend: BackendKind,
        reason: String,
    },

    /// A later-phase operation was requested before its implementation exists.
    #[error("operation is reserved for a later phase: {0}")]
    Unimplemented(&'static str),

    /// DynamicGPU is optional. This error is returned only for dynamic GPU
    /// handoff requests, never for ordinary VM management.
    #[error("DynamicGPU is unavailable: {0}")]
    DynamicGpuUnavailable(String),

    /// The VM configuration is internally inconsistent.
    #[error("invalid configuration: {0}")]
    InvalidConfig(String),

    /// The hypervisor connection could not be opened.
    #[error("hypervisor connection failed: {0}")]
    ConnectionFailed(String),

    /// The current user is not allowed to access the hypervisor.
    #[error("permission denied: {0}")]
    PermissionDenied(String),

    /// The requested machine, disk, network, or file does not exist.
    #[error("not found: {0}")]
    NotFound(String),

    /// A mutating hypervisor operation was refused because it is reserved for a later phase.
    #[error("this operation is not available yet: {0}")]
    ReadOnly(&'static str),

    /// A GPU assignment, or the start of a machine that has one, was refused.
    #[error("GPU assignment refused: {0}")]
    GpuRefused(String),

    /// A GPU transfer was refused or failed. The text says where the GPU is.
    #[error("GPU transfer: {0}")]
    GpuTransfer(String),

    /// A program could not be started on a GPU with DynamicGPU's
    /// `dynamicgpu run`. Nothing was started.
    #[error("program not started on the GPU: {0}")]
    OffloadRefused(String),

    /// QEMU may not open a file of a machine, and access was not granted.
    #[error("the virtual machine cannot use its files: {0}")]
    FileAccess(String),

    /// The hypervisor returned an error during a hypervisor operation.
    #[error("hypervisor error: {0}")]
    Hypervisor(String),

    /// A VM name, UUID, or disk path is already in use.
    #[error("already exists: {0}")]
    AlreadyExists(String),

    /// Creation was requested without explicit confirmation.
    #[error("confirmation is required before creating storage or defining a virtual machine")]
    ConfirmationRequired,

    /// Settings were saved without explicit confirmation.
    #[error("confirmation is required before saving virtual machine settings")]
    SettingsConfirmationRequired,

    /// A storage volume delete was requested without explicit confirmation.
    #[error("confirmation is required before deleting a storage volume")]
    StorageDeleteConfirmationRequired,

    /// Force stop was requested without explicit confirmation.
    #[error("confirmation is required before forcing a virtual machine off")]
    ForceStopConfirmationRequired,

    /// A virtual network delete was requested without explicit confirmation.
    #[error("confirmation is required before deleting a virtual network")]
    NetworkDeleteConfirmationRequired,

    /// A VM network interface detach was requested without explicit confirmation.
    #[error("confirmation is required before detaching a network interface")]
    NicDetachConfirmationRequired,

    /// Snapshot restoration was requested without explicit confirmation.
    #[error("confirmation is required before restoring a snapshot")]
    SnapshotRestoreConfirmationRequired,

    /// Snapshot deletion was requested without explicit confirmation.
    #[error("confirmation is required before deleting a snapshot")]
    SnapshotDeleteConfirmationRequired,

    /// VM cloning was requested without explicit confirmation.
    #[error("confirmation is required before cloning a virtual machine")]
    CloneConfirmationRequired,

    #[error("confirmation is required before discarding a virtual machine's saved state")]
    SavedStateDiscardConfirmationRequired,

    #[error("confirmation is required before unregistering a virtual machine")]
    VmRemovalConfirmationRequired,

    #[error("virtual machine was unregistered, but storage cleanup was incomplete: {0}")]
    PartialVmRemoval(String),

    /// The virtual machine is not in a state that accepts the requested operation.
    #[error("invalid virtual machine state: {0}")]
    InvalidState(String),

    /// A graphical console is missing, unassigned, or cannot be opened.
    #[error("graphical console unavailable: {0}")]
    ConsoleUnavailable(String),

    /// An import was requested without explicit confirmation.
    #[error("confirmation is required before defining an imported virtual machine")]
    ImportConfirmationRequired,

    /// An export was requested without explicit confirmation.
    #[error("confirmation is required before exporting a virtual machine")]
    ExportConfirmationRequired,

    /// A template delete was requested without explicit confirmation.
    #[error("confirmation is required before deleting a virtual machine template")]
    TemplateDeleteConfirmationRequired,

    /// A guest file transfer was requested without explicit confirmation.
    #[error("confirmation is required before copying a host file into a guest")]
    GuestFileTransferConfirmationRequired,

    /// A long-running operation was interrupted and rolled back.
    #[error("operation interrupted: {0}")]
    Interrupted(String),
}

impl Error {
    /// Recovery guidance shown next to the error in the desktop manager.
    pub fn action_hint(&self) -> &'static str {
        match self {
            Self::BackendNotReady { .. } => {
                "Reconnect to libvirt, or confirm that the selected connection is running."
            }
            Self::Unimplemented(_) | Self::ReadOnly(_) => {
                "This action is not available in the current manager. Existing virtual machines were left unchanged."
            }
            Self::DynamicGpuUnavailable(_) => {
                "DynamicGPU is optional. Ordinary virtual machines can still be managed without it."
            }
            Self::InvalidConfig(_) => {
                "Correct the setting and try again. Existing definitions were not overwritten."
            }
            Self::ConnectionFailed(_) => {
                "Check that libvirt is installed, then reconnect. qemu:///session does not require administrator rights."
            }
            Self::PermissionDenied(_) => {
                "Veyron does not raise its own privileges. An administrator can grant access to libvirt or to the file."
            }
            Self::FileAccess(_) => {
                "Nothing was started or saved. The path of the file was not changed. Try again once the reason is fixed."
            }
            Self::NotFound(_) => {
                "Refresh inventory. The virtual machine, disk, or network may have been removed outside Veyron."
            }
            Self::Hypervisor(_) => {
                "Refresh inventory and retry. If the connection dropped, reconnect before repeating the operation."
            }
            Self::PartialVmRemoval(_) => {
                "The VM definition is gone but selected storage cleanup was incomplete. Check the paths in the error before retrying."
            }
            Self::GuestFileTransferConfirmationRequired => {
                "Review the host and guest paths before confirming the file transfer."
            }
            Self::AlreadyExists(_) => {
                "Choose a different name or path. Existing storage and definitions were not overwritten."
            }
            Self::ConfirmationRequired
            | Self::SettingsConfirmationRequired
            | Self::StorageDeleteConfirmationRequired
            | Self::ForceStopConfirmationRequired
            | Self::NetworkDeleteConfirmationRequired
            | Self::NicDetachConfirmationRequired
            | Self::SnapshotRestoreConfirmationRequired
            | Self::SnapshotDeleteConfirmationRequired
            | Self::CloneConfirmationRequired
            | Self::SavedStateDiscardConfirmationRequired
            | Self::VmRemovalConfirmationRequired
            | Self::ImportConfirmationRequired
            | Self::ExportConfirmationRequired
            | Self::TemplateDeleteConfirmationRequired => {
                "Review the confirmation dialog and confirm only if the described change is intended."
            }
            Self::GpuTransfer(_) => {
                "Open GPUs to see the current state of the GPU."
            }
            Self::OffloadRefused(_) => {
                "The GPUs window shows whether programs can start on the GPU now, and why not."
            }
            Self::GpuRefused(_) => {
                "The GPUs window shows every check and the host preparation that is missing."
            }
            Self::InvalidState(_) => {
                "Wait until the virtual machine reaches a compatible power state, then retry."
            }
            Self::ConsoleUnavailable(_) => {
                "Start the virtual machine and install a compatible SPICE or VNC viewer if none is available."
            }
            Self::Interrupted(_) => {
                "Refresh inventory to confirm the current state before retrying the interrupted operation."
            }
        }
    }
}

pub type Result<T> = std::result::Result<T, Error>;
