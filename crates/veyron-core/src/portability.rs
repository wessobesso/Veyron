use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use crate::error::{Error, Result};
use crate::gpu::restore::PassthroughRecord;
use crate::ids::VmId;
use crate::vm::config::DiskFormat;
use crate::vm::create::validate_machine_name;
use crate::vm::state::VmSummary;

/// Disk image formats Veyron can inspect during import and export.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageFormat {
    Qcow2,
    Raw,
    Vmdk,
    Iso,
    Unknown,
}

impl ImageFormat {
    pub fn label(self) -> &'static str {
        match self {
            Self::Qcow2 => "qcow2",
            Self::Raw => "raw",
            Self::Vmdk => "vmdk",
            Self::Iso => "iso",
            Self::Unknown => "unknown",
        }
    }

    pub fn from_label(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "qcow2" => Self::Qcow2,
            "raw" => Self::Raw,
            "vmdk" => Self::Vmdk,
            "iso" => Self::Iso,
            _ => Self::Unknown,
        }
    }

    pub fn as_disk_format(self) -> Option<DiskFormat> {
        match self {
            Self::Qcow2 => Some(DiskFormat::Qcow2),
            Self::Raw => Some(DiskFormat::Raw),
            Self::Iso => Some(DiskFormat::Iso),
            Self::Vmdk | Self::Unknown => None,
        }
    }

    pub fn importable(self) -> bool {
        matches!(self, Self::Qcow2 | Self::Raw | Self::Vmdk)
    }
}

/// Where an import source was discovered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportSourceKind {
    DomainXml,
    DiskImage,
    Package,
    /// A packed export package. It is unpacked before it can be reviewed.
    Archive,
}

impl ImportSourceKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::DomainXml => "domain XML",
            Self::DiskImage => "disk image",
            Self::Package => "export package",
            Self::Archive => "packed export package",
        }
    }
}

/// One disk described during import review.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportDiskReview {
    pub source_path: String,
    pub source_format: ImageFormat,
    pub dest_name: String,
    pub dest_path: String,
    pub dest_format: DiskFormat,
    pub convert: bool,
    pub capacity_bytes: u64,
    /// An earlier attempt already put it in place.
    pub done: bool,
}

/// A duplicate or destination conflict found before import.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportConflict {
    pub kind: String,
    pub value: String,
    pub existing: String,
}

/// Configuration review shown before an imported VM is defined.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportReview {
    pub source_kind: ImportSourceKind,
    pub source_path: String,
    pub name: String,
    pub uuid: String,
    pub firmware: String,
    pub chipset: String,
    pub vcpus: u32,
    pub memory_mib: u32,
    pub disks: Vec<ImportDiskReview>,
    pub mac_addresses: Vec<String>,
    /// Folder that receives the disks. Empty when they stay in place.
    pub destination: String,
    /// Steps that an earlier attempt finished. They are not done again.
    pub completed: Vec<String>,
    /// What is different or created anew on this computer.
    pub changes: Vec<String>,
    pub warnings: Vec<String>,
    pub conflicts: Vec<ImportConflict>,
    /// Why the import cannot work, apart from conflicts.
    pub problems: Vec<String>,
    /// PCI devices of the original machine. They are not in `sanitized_xml`.
    pub passthrough: Vec<PassthroughRecord>,
    /// What happens about the GPU.
    pub gpu_plan: String,
    pub sanitized_xml: String,
}

impl ImportReview {
    pub fn can_import(&self) -> bool {
        self.conflicts.is_empty() && self.problems.is_empty()
    }

    pub fn review_entries(&self) -> Vec<(String, String)> {
        let mut entries = vec![
            (
                "Source".into(),
                format!("{} · {}", self.source_kind.label(), self.source_path),
            ),
            ("Name".into(), self.name.clone()),
            ("UUID".into(), self.uuid.clone()),
            ("Firmware".into(), self.firmware.clone()),
            ("Chipset".into(), self.chipset.clone()),
            ("vCPUs".into(), self.vcpus.to_string()),
            ("Memory".into(), format!("{} MiB", self.memory_mib)),
            (
                "MAC addresses".into(),
                if self.mac_addresses.is_empty() {
                    "none".into()
                } else {
                    self.mac_addresses.join(", ")
                },
            ),
        ];
        if !self.passthrough.is_empty() {
            entries.push(("GPU".into(), self.gpu_plan.clone()));
        }
        if !self.destination.is_empty() {
            entries.push(("Destination".into(), self.destination.clone()));
        }
        for (index, disk) in self.disks.iter().enumerate() {
            entries.push((
                format!("Disk {}", index + 1),
                format!(
                    "{} ({}) → {} ({}){}",
                    disk.source_path,
                    disk.source_format.label(),
                    disk.dest_path,
                    match disk.dest_format {
                        DiskFormat::Qcow2 => "qcow2",
                        DiskFormat::Raw => "raw",
                        DiskFormat::Iso => "iso",
                    },
                    if disk.done {
                        " · already done"
                    } else if disk.convert {
                        " · convert"
                    } else if disk.source_path == disk.dest_path {
                        " · used in place"
                    } else {
                        " · copy"
                    }
                ),
            ));
        }
        for step in &self.completed {
            entries.push(("Already done".into(), step.clone()));
        }
        for change in &self.changes {
            entries.push(("Adjusted".into(), change.clone()));
        }
        for warning in &self.warnings {
            entries.push(("Note".into(), warning.clone()));
        }
        for problem in &self.problems {
            entries.push(("Problem".into(), problem.clone()));
        }
        for conflict in &self.conflicts {
            entries.push((
                format!("Conflict: {}", conflict.kind),
                format!(
                    "{} is already used by {}",
                    conflict.value, conflict.existing
                ),
            ));
        }
        entries
    }
}

/// Read-only inspection request. Nothing is defined or copied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportInspectRequest {
    pub source_path: String,
    pub name: String,
    pub pool: String,
    pub destination_dir: String,
    pub dest_format: DiskFormat,
    pub copy_disks: bool,
    /// Always assign a new UUID and MAC addresses. Otherwise the original ones
    /// are kept unless another machine already uses them.
    pub generate_new_identity: bool,
}

impl ImportInspectRequest {
    pub fn validate(&self) -> Result<()> {
        validate_import_source(&self.source_path)?;
        if !self.name.trim().is_empty() {
            validate_machine_name(&self.name)?;
        }
        if self.copy_disks {
            if self.pool.trim().is_empty() && self.destination_dir.trim().is_empty() {
                return Err(Error::InvalidConfig(
                    "select a storage pool or destination directory for imported disks".into(),
                ));
            }
            if !self.destination_dir.trim().is_empty() {
                validate_destination_dir(&self.destination_dir)?;
            }
        }
        if !matches!(self.dest_format, DiskFormat::Qcow2 | DiskFormat::Raw) {
            return Err(Error::InvalidConfig(
                "imported disks can be stored as qcow2 or raw".into(),
            ));
        }
        Ok(())
    }
}

/// Confirmed request to copy disks if requested and define an imported VM.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportRequest {
    pub inspect: ImportInspectRequest,
    pub confirmed: bool,
}

impl ImportRequest {
    pub fn validate(&self) -> Result<()> {
        if !self.confirmed {
            return Err(Error::ImportConfirmationRequired);
        }
        self.inspect.validate()
    }
}

/// Outcome of a successful import. The VM is defined and powered off.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportOutcome {
    pub summary: VmSummary,
    pub disk_paths: Vec<String>,
    /// What the import checked, changed, and left for the user.
    pub notes: Vec<String>,
}

/// What to export from a virtual machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportKind {
    Definition,
    Complete,
}

impl ExportKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Definition => "domain definition",
            Self::Complete => "complete virtual machine",
        }
    }
}

/// One disk selected for a complete export.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportDiskChoice {
    pub path: String,
    pub include: bool,
}

/// Confirmed export request. The source VM is never modified.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportRequest {
    pub vm_id: VmId,
    pub destination: String,
    pub kind: ExportKind,
    pub disks: Vec<ExportDiskChoice>,
    pub convert_format: Option<DiskFormat>,
    /// Assigned PCI devices, filled in from the host's hardware.
    pub passthrough: Vec<PassthroughRecord>,
    pub confirmed: bool,
}

impl ExportRequest {
    pub fn validate(&self) -> Result<()> {
        if !self.confirmed {
            return Err(Error::ExportConfirmationRequired);
        }
        validate_destination_dir(&self.destination)?;
        if matches!(self.kind, ExportKind::Complete) && !self.disks.iter().any(|disk| disk.include)
        {
            return Err(Error::InvalidConfig(
                "a complete export must include at least one virtual disk".into(),
            ));
        }
        if let Some(format) = self.convert_format {
            if !matches!(format, DiskFormat::Qcow2 | DiskFormat::Raw) {
                return Err(Error::InvalidConfig(
                    "exported disks can be converted to qcow2 or raw".into(),
                ));
            }
        }
        Ok(())
    }
}

/// Outcome of a successful export package write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportOutcome {
    pub package_path: String,
    pub files: Vec<String>,
    /// What the export leaves out or still expects from the target host.
    pub warnings: Vec<String>,
    /// What was checked before the export counted as complete.
    pub checked: String,
}

/// Progress reported by a long-running import or export.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OperationProgress {
    pub stage: String,
    pub message: String,
    pub percent: u8,
    pub finished: bool,
    pub error: Option<String>,
}

impl Default for OperationProgress {
    fn default() -> Self {
        Self {
            stage: String::new(),
            message: String::new(),
            percent: 0,
            finished: false,
            error: None,
        }
    }
}

/// Shared cancellation and progress for import/export workers.
pub trait OperationControl: Send + Sync {
    fn cancelled(&self) -> bool;
    fn report(&self, progress: OperationProgress);
}

/// Control handle that never cancels and ignores progress.
pub struct NoopControl;

impl OperationControl for NoopControl {
    fn cancelled(&self) -> bool {
        false
    }

    fn report(&self, _progress: OperationProgress) {}
}

/// Shared worker handle used by the desktop UI.
#[derive(Clone, Default)]
pub struct SharedControl {
    cancelled: Arc<AtomicBool>,
    progress: Arc<Mutex<OperationProgress>>,
}

impl SharedControl {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
    }

    pub fn snapshot(&self) -> OperationProgress {
        self.progress
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}

impl OperationControl for SharedControl {
    fn cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    fn report(&self, progress: OperationProgress) {
        *self
            .progress
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = progress;
    }
}

/// Control handle that cancels after a fixed number of progress reports.
pub struct CancelAfter {
    remaining: Mutex<u32>,
}

impl CancelAfter {
    pub fn new(reports: u32) -> Self {
        Self {
            remaining: Mutex::new(reports),
        }
    }
}

impl OperationControl for CancelAfter {
    fn cancelled(&self) -> bool {
        let mut remaining = self
            .remaining
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if *remaining == 0 {
            true
        } else {
            *remaining -= 1;
            false
        }
    }

    fn report(&self, _progress: OperationProgress) {}
}

pub fn validate_import_source(path: &str) -> Result<()> {
    let path = path.trim();
    if path.is_empty() {
        return Err(Error::InvalidConfig(
            "an import source path is required".into(),
        ));
    }
    let source = Path::new(path);
    if !source.is_absolute() {
        return Err(Error::InvalidConfig(
            "import source paths must be absolute".into(),
        ));
    }
    if !(source.is_file() || source.is_dir()) {
        return Err(Error::InvalidConfig(format!(
            "import source was not found: {path}"
        )));
    }
    Ok(())
}

pub fn validate_destination_dir(path: &str) -> Result<()> {
    let path = path.trim();
    if path.is_empty() {
        return Err(Error::InvalidConfig(
            "a destination directory is required".into(),
        ));
    }
    let dest = Path::new(path);
    if !dest.is_absolute() {
        return Err(Error::InvalidConfig(
            "destination paths must be absolute".into(),
        ));
    }
    if dest.exists() && !dest.is_dir() {
        return Err(Error::InvalidConfig(format!(
            "destination is not a directory: {path}"
        )));
    }
    Ok(())
}

pub fn validate_new_file(path: &str) -> Result<()> {
    let file = Path::new(path);
    if file.exists() {
        return Err(Error::AlreadyExists(format!(
            "destination already exists: {path}"
        )));
    }
    Ok(())
}

/// The path of a packed export without its archive extension.
pub fn archive_stem(path: &str) -> Option<&str> {
    [".tar.gz", ".tgz", ".tar.zst", ".tar.xz", ".tar.bz2", ".tar"]
        .iter()
        .find_map(|extension| path.strip_suffix(extension))
        .filter(|stem| !stem.is_empty() && !stem.ends_with('/'))
}

pub fn detect_source_kind(path: &str) -> Result<ImportSourceKind> {
    validate_import_source(path)?;
    let source = Path::new(path);
    if source.is_dir() {
        return Ok(ImportSourceKind::Package);
    }
    if archive_stem(path).is_some() {
        return Ok(ImportSourceKind::Archive);
    }
    let name = source
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if name.ends_with(".xml") {
        Ok(ImportSourceKind::DomainXml)
    } else {
        Ok(ImportSourceKind::DiskImage)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::VmId;

    #[test]
    fn import_requires_confirmation() {
        let request = ImportRequest {
            inspect: ImportInspectRequest {
                source_path: "/tmp/guest.xml".into(),
                name: String::new(),
                pool: "veyron".into(),
                destination_dir: String::new(),
                dest_format: DiskFormat::Qcow2,
                copy_disks: true,
                generate_new_identity: false,
            },
            confirmed: false,
        };
        assert!(matches!(
            request.validate(),
            Err(Error::ImportConfirmationRequired)
        ));
    }

    #[test]
    fn export_requires_confirmation_and_a_disk() {
        let request = ExportRequest {
            vm_id: VmId::new("vm-1"),
            destination: "/tmp/export".into(),
            kind: ExportKind::Complete,
            disks: vec![ExportDiskChoice {
                path: "/tmp/guest.qcow2".into(),
                include: false,
            }],
            convert_format: None,
            passthrough: Vec::new(),
            confirmed: true,
        };
        assert!(matches!(request.validate(), Err(Error::InvalidConfig(_))));
        let mut confirmed = request;
        confirmed.confirmed = false;
        confirmed.disks[0].include = true;
        assert!(matches!(
            confirmed.validate(),
            Err(Error::ExportConfirmationRequired)
        ));
    }

    #[test]
    fn relative_paths_are_rejected() {
        assert!(validate_import_source("guest.xml").is_err());
        assert!(validate_destination_dir("exports").is_err());
    }

    #[test]
    fn packed_exports_are_recognized_by_their_name() {
        assert_eq!(archive_stem("/a/vm-export.tar.gz"), Some("/a/vm-export"));
        assert_eq!(archive_stem("/a/vm.tgz"), Some("/a/vm"));
        assert_eq!(archive_stem("/a/.tar"), None);
        assert_eq!(archive_stem("/a/vm.qcow2"), None);
    }

    #[test]
    fn vmdk_is_importable_and_unknown_is_not() {
        assert!(ImageFormat::Vmdk.importable());
        assert!(ImageFormat::Qcow2.importable());
        assert!(!ImageFormat::Unknown.importable());
        assert_eq!(ImageFormat::from_label("VMDK"), ImageFormat::Vmdk);
    }
}
