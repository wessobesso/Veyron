//! Export packages.
//!
//! A package is a folder with everything that another computer needs:
//!
//! ```text
//! domain.xml      the definition, naming the disks below by relative paths
//! metadata.json   what the machine was, what was left out, assigned devices
//! firmware.json   the firmware it used
//! disks/          the virtual disks, each complete in itself
//! nvram/vars.fd   UEFI variables: boot entries and Secure Boot keys
//! files/          small files that the definition refers to
//! manifest.json   size and SHA-256 of every file above
//! ```
//!
//! It is built in a folder whose name ends in `.partial` and gets its final
//! name when every check passed. A partial folder keeps finished disks, and
//! the next export of the same machine continues with them.

use std::fs::{self, File};
use std::io::ErrorKind;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};
use veyron_core::error::{Error, Result};
use veyron_core::gpu::restore::PassthroughRecord;
use veyron_core::portability::{
    archive_stem, validate_new_file, ExportDiskChoice, ExportKind, ExportOutcome, ExportRequest,
    OperationControl,
};
use veyron_core::storage::format_bytes;
use veyron_core::vm::config::DiskFormat;
use veyron_core::vm::create::validate_machine_name;
use veyron_core::vm::state::VmPowerState;
use virt::connect::Connect;

use crate::firmware::existing_nvram_path;
use crate::host_fit::{client_socket, option_files, unescape};
use crate::portability::*;
use crate::settings_xml::{attr_of, elements, first_element};
use crate::transfer::{self, Meter};
use crate::xml::{parse_disk, ParsedDomain};

/// Packages before this version had no manifest.
pub(crate) const FORMAT_VERSION: u32 = 2;
pub(crate) const MANIFEST: &str = "manifest.json";
const PROGRESS: &str = "export-progress.json";
const NOTE: &str = "INCOMPLETE - do not import.txt";
const PARTIAL: &str = ".partial";
const NVRAM: &str = "nvram/vars.fd";
/// Larger files that a definition names are not small helpers any more.
const LARGEST_EXTRA_FILE: u64 = 256 << 20;

#[derive(Debug, Default, Serialize, Deserialize)]
pub(crate) struct PackageMetadata {
    #[serde(default)]
    pub(crate) format_version: u32,
    pub(crate) name: String,
    pub(crate) uuid: String,
    pub(crate) firmware: String,
    pub(crate) chipset: String,
    pub(crate) vcpus: u32,
    pub(crate) memory_mib: u32,
    pub(crate) disks: Vec<PackageDisk>,
    /// Disks left out of the package and removed from its definition.
    #[serde(default)]
    pub(crate) omitted_disks: Vec<OmittedDisk>,
    /// Small files that the definition names, such as ACPI tables.
    #[serde(default)]
    pub(crate) files: Vec<PackageFile>,
    #[serde(default)]
    pub(crate) passthrough: Vec<PassthroughRecord>,
    #[serde(default)]
    pub(crate) gpu_metadata: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct OmittedDisk {
    pub(crate) target: String,
    pub(crate) file: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct PackageDisk {
    pub(crate) file: String,
    pub(crate) format: String,
    pub(crate) source_path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct PackageFile {
    pub(crate) file: String,
    pub(crate) source_path: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct FirmwareMetadata {
    firmware: String,
    chipset: String,
    loader: String,
    nvram_template: String,
    nvram_exported: bool,
    note: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub(crate) struct Manifest {
    pub(crate) format_version: u32,
    pub(crate) name: String,
    pub(crate) created_by: String,
    pub(crate) files: Vec<ManifestFile>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct ManifestFile {
    pub(crate) file: String,
    pub(crate) size: u64,
    pub(crate) sha256: String,
}

/// What a partial folder already contains.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Progress {
    vm: String,
    disks: Vec<FinishedDisk>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct FinishedDisk {
    source: String,
    /// State of the source files, so that a changed disk is copied again.
    stamp: String,
    format: String,
    entry: ManifestFile,
}

/// How this user can get at a file of a machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Access {
    Direct,
    /// Only libvirt can read it, as for machines of `qemu:///system`.
    Libvirt,
    Missing,
}

pub(crate) fn access(path: &str) -> Access {
    let file = Path::new(path);
    match fs::metadata(file) {
        Ok(facts) if !facts.is_file() => Access::Missing,
        Ok(_) if transfer::is_readable(file) => Access::Direct,
        Ok(_) => Access::Libvirt,
        Err(error) if error.kind() == ErrorKind::PermissionDenied => Access::Libvirt,
        Err(_) => Access::Missing,
    }
}

/// What `qemu-img` says about an image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ImageInfo {
    pub(crate) format: String,
    pub(crate) virtual_size: u64,
    /// The image and every file it needs.
    pub(crate) files: Vec<String>,
}

pub(crate) fn image_info(path: &str, format: Option<&str>) -> Result<ImageInfo> {
    let mut command = Command::new("qemu-img");
    command.args(["info", "--force-share", "--backing-chain", "--output=json"]);
    if let Some(format) = format {
        command.args(["-f", format]);
    }
    let output = command
        .args(["--", path])
        .env("LC_ALL", "C")
        .output()
        .map_err(|error| Error::Hypervisor(format!("could not run qemu-img: {error}")))?;
    let failed =
        |detail: &str| Error::InvalidConfig(format!("{path} is not a usable disk image: {detail}"));
    if !output.status.success() {
        return Err(failed(String::from_utf8_lossy(&output.stderr).trim()));
    }
    let chain: Vec<serde_json::Value> =
        serde_json::from_slice(&output.stdout).map_err(|error| failed(&error.to_string()))?;
    let first = chain.first().ok_or_else(|| failed("no answer"))?;
    let mut files = vec![path.to_string()];
    files.extend(
        chain
            .iter()
            .skip(1)
            .filter_map(|image| image["filename"].as_str().map(str::to_string)),
    );
    files.extend(chain.iter().filter_map(|image| {
        image["format-specific"]["data"]["data-file"]
            .as_str()
            .map(str::to_string)
    }));
    Ok(ImageInfo {
        format: first["format"].as_str().unwrap_or("unknown").into(),
        virtual_size: first["virtual-size"].as_u64().unwrap_or(0),
        files,
    })
}

/// Check an image that was just written: readable, undamaged, complete in
/// itself, and as large as the original.
pub(crate) fn check_image(
    path: &Path,
    format: DiskFormat,
    expected_size: Option<u64>,
    control: &dyn OperationControl,
) -> Result<()> {
    let text = path.display().to_string();
    let info = image_info(&text, Some(driver_type(format)))?;
    if info.files.len() > 1 {
        return Err(Error::Hypervisor(format!(
            "the copy {text} still depends on {}",
            info.files[1]
        )));
    }
    if let Some(expected) = expected_size {
        // A conversion rounds the size up to whole sectors.
        if info.virtual_size < expected || info.virtual_size - expected >= 1 << 20 {
            return Err(Error::Hypervisor(format!(
                "the copy {text} has {} instead of {}",
                format_bytes(info.virtual_size),
                format_bytes(expected)
            )));
        }
    }
    if format == DiskFormat::Qcow2 {
        run_cancellable(
            Command::new("sh").args([
                "-c",
                // Status 3 means unused space, which does no harm.
                "qemu-img check -q -f qcow2 -- \"$1\"; s=$?; [ $s = 3 ] && s=0; exit $s",
                "sh",
                &text,
            ]),
            &|| control.cancelled(),
        )
        .map_err(|error| match error {
            Error::Hypervisor(detail) => Error::Hypervisor(format!(
                "the disk image {text} has errors: {}",
                if detail.is_empty() {
                    "qemu-img found damaged data"
                } else {
                    &detail
                }
            )),
            other => other,
        })?;
    }
    Ok(())
}

/// Size and time of files, to notice a change between two attempts.
pub(crate) fn stamp(files: &[String]) -> String {
    files
        .iter()
        .map(|file| match fs::metadata(file) {
            Ok(facts) => format!("{}:{}.{}", facts.len(), facts.mtime(), facts.mtime_nsec()),
            Err(_) => "unknown".into(),
        })
        .collect::<Vec<_>>()
        .join("/")
}

pub(crate) fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let text = serde_json::to_string_pretty(value)
        .map_err(|error| Error::Hypervisor(error.to_string()))?;
    write_text(path, &text)
}

/// Replace a file in one step, so that a crash leaves the old or the new one.
fn write_text(path: &Path, text: &str) -> Result<()> {
    let part = transfer::part_of(path);
    let failed = |error: std::io::Error| {
        Error::InvalidConfig(format!("could not write {}: {error}", path.display()))
    };
    fs::write(&part, text).map_err(failed)?;
    File::open(&part)
        .and_then(|file| file.sync_all())
        .map_err(failed)?;
    fs::rename(&part, path).map_err(failed)
}

pub fn export_vm(
    conn: &Connect,
    request: &ExportRequest,
    control: &dyn OperationControl,
) -> Result<ExportOutcome> {
    request.validate()?;
    let domain = lookup_domain(conn, &request.vm_id)?;
    let source_xml = inactive_xml(&domain)?;
    let parsed = ParsedDomain::parse(&source_xml);
    let name = if parsed.name.trim().is_empty() {
        domain
            .name()
            .map_err(|err| crate::error::map_virt_error(err, "read domain name"))?
    } else {
        parsed.name.clone()
    };
    validate_machine_name(&name)?;
    report(control, "prepare", "Checking the virtual machine…", 1);
    check_cancelled(control, "export cancelled before writing files")?;

    let root = PathBuf::from(request.destination.trim());
    let created: Vec<PathBuf> = root
        .ancestors()
        .take_while(|dir| !dir.as_os_str().is_empty() && !dir.exists())
        .map(Path::to_path_buf)
        .collect();
    let export = Export {
        conn,
        control,
        request,
        xml: &source_xml,
        parsed: &parsed,
        name: &name,
        root: &root,
    };
    let result = match request.kind {
        ExportKind::Definition => export.definition(),
        ExportKind::Complete => export.complete(),
    };
    if result.is_err() {
        for dir in &created {
            // Fails, as intended, once a directory holds other files.
            let _ = fs::remove_dir(dir);
        }
    }
    result
}

struct Export<'a> {
    conn: &'a Connect,
    control: &'a dyn OperationControl,
    request: &'a ExportRequest,
    xml: &'a str,
    parsed: &'a ParsedDomain,
    name: &'a str,
    root: &'a Path,
}

impl Export<'_> {
    fn create_root(&self) -> Result<()> {
        fs::create_dir_all(self.root).map_err(|error| {
            Error::InvalidConfig(format!(
                "could not create the export folder {}: {error}. Choose a folder that your user can write to",
                self.root.display()
            ))
        })?;
        if transfer::is_writable_folder(self.root) {
            Ok(())
        } else {
            Err(Error::PermissionDenied(format!(
                "your user cannot write to {}. Choose another folder",
                self.root.display()
            )))
        }
    }

    /// The machine must not change while it is exported.
    fn require_unchanged(&self) -> Result<()> {
        let domain = lookup_domain(self.conn, &self.request.vm_id)?;
        if self.request.kind == ExportKind::Complete
            && summary_from_domain(&domain)?.state != VmPowerState::ShutOff
        {
            return Err(Error::InvalidState(
                "the virtual machine is not powered off, so its disks may be changing. Shut it down, then export again".into(),
            ));
        }
        if inactive_xml(&domain)? == self.xml {
            Ok(())
        } else {
            Err(Error::Hypervisor(
                "the virtual machine definition changed during the export. Export again; finished disks are reused".into(),
            ))
        }
    }

    fn metadata(&self) -> PackageMetadata {
        PackageMetadata {
            format_version: FORMAT_VERSION,
            name: self.parsed.name.clone(),
            uuid: self.parsed.uuid.clone(),
            firmware: firmware_label(self.parsed.firmware).into(),
            chipset: chipset_name(self.parsed).into(),
            vcpus: self.parsed.vcpus,
            memory_mib: self.parsed.memory_mib,
            passthrough: self.request.passthrough.clone(),
            gpu_metadata: if self.parsed.gpu_mode.is_empty() {
                "emulated".into()
            } else {
                self.parsed.gpu_mode.clone()
            },
            ..PackageMetadata::default()
        }
    }

    fn firmware(&self, nvram_exported: bool) -> FirmwareMetadata {
        FirmwareMetadata {
            firmware: firmware_label(self.parsed.firmware).into(),
            chipset: chipset_name(self.parsed).into(),
            loader: first_loader(self.xml).unwrap_or_default(),
            // A template of Veyron is in the home folder and means nothing on
            // another computer.
            nvram_template: nvram_template(self.xml)
                .filter(|path| !crate::secure_boot::is_own_template(Path::new(path)))
                .unwrap_or_default(),
            nvram_exported,
            note: "TPM state and passwords are never part of an export.".into(),
        }
    }

    /// The definition alone, without any disk.
    fn definition(&self) -> Result<ExportOutcome> {
        self.create_root()?;
        let at = |suffix: &str| self.root.join(format!("{}.{suffix}", self.name));
        let files = [at("xml"), at("metadata.json"), at("firmware.json")];
        for path in &files {
            validate_new_file(&path.display().to_string())?;
        }
        let result = write_text(&files[0], &sanitize_export_xml(self.xml, None))
            .and_then(|()| write_json(&files[1], &self.metadata()))
            .and_then(|()| write_json(&files[2], &self.firmware(false)))
            .and_then(|()| self.require_unchanged());
        if let Err(error) = result {
            // None of them existed before.
            for path in &files {
                let _ = fs::remove_file(path);
            }
            return Err(error);
        }
        report(self.control, "done", "Definition export completed.", 100);
        Ok(ExportOutcome {
            package_path: files[0].display().to_string(),
            files: files
                .iter()
                .map(|path| path.display().to_string())
                .collect(),
            warnings: definition_warnings(self.parsed, self.xml),
            checked: "The definition was written. It contains no disks.".into(),
        })
    }

    fn complete(&self) -> Result<ExportOutcome> {
        self.require_unchanged()?;
        let plan = plan_export(self.xml, &self.request.disks)?;
        self.create_root()?;
        let package = self.root.join(format!("{}-export{PARTIAL}", self.name));
        let mut progress = self.open_partial(&package)?;
        let result = self.fill(&package, plan, &mut progress);
        if let Err(error) = result {
            if progress.disks.is_empty() {
                // Created by this export, and nothing in it can be reused.
                let _ = fs::remove_dir_all(&package);
                return Err(error);
            }
            let kept = format!(
                "{} finished disk(s) are kept in {}. Export again to the same folder to continue",
                progress.disks.len(),
                package.display()
            );
            return Err(match error {
                Error::Interrupted(text) => Error::Interrupted(format!("{text}. {kept}")),
                other => Error::Hypervisor(format!("{}. {kept}", detail(&other))),
            });
        }
        result
    }

    /// Create the partial folder, or continue with the one of an earlier try.
    fn open_partial(&self, package: &Path) -> Result<Progress> {
        if package.exists() {
            let earlier = read_progress(package).filter(|found| found.vm == self.parsed.uuid);
            return earlier.ok_or_else(|| {
                Error::AlreadyExists(format!(
                    "{} belongs to another unfinished export. Choose another folder, or discard that export first",
                    package.display()
                ))
            });
        }
        let progress = Progress {
            vm: self.parsed.uuid.clone(),
            disks: Vec::new(),
        };
        let written = fs::create_dir_all(package.join("disks"))
            .map_err(|error| {
                Error::InvalidConfig(format!("could not create export package: {error}"))
            })
            .and_then(|()| {
                write_text(
                    &package.join(NOTE),
                    "This export has not finished. It cannot be imported.\n\
                     Export the same machine to the same folder again to continue it.\n",
                )
            })
            .and_then(|()| write_json(&package.join(PROGRESS), &progress));
        if let Err(error) = written {
            let _ = fs::remove_dir_all(package);
            return Err(error);
        }
        Ok(progress)
    }

    fn fill(
        &self,
        package: &Path,
        mut plan: ExportPlan,
        progress: &mut Progress,
    ) -> Result<ExportOutcome> {
        let stamps: Vec<String> = plan.copies.iter().map(source_stamp).collect();
        let formats: Vec<DiskFormat> = plan
            .copies
            .iter()
            .map(|disk| match (disk.removable, self.request.convert_format) {
                // Optical images are never converted.
                (true, _) => DiskFormat::Iso,
                (false, Some(format)) => format,
                (false, None) if disk.format == "raw" => DiskFormat::Raw,
                (false, None) => DiskFormat::Qcow2,
            })
            .collect();
        progress.disks.retain(|done| {
            package.join(&done.entry.file).is_file()
                && fs::metadata(package.join(&done.entry.file))
                    .is_ok_and(|facts| facts.len() == done.entry.size)
                && plan
                    .copies
                    .iter()
                    .zip(&stamps)
                    .zip(&formats)
                    .any(|((disk, stamp), format)| {
                        done.source == disk.path
                            && done.stamp == *stamp
                            && !stamp.contains("unknown")
                            && done.format == format_name(*format)
                    })
        });
        let pending: Vec<u64> = plan
            .copies
            .iter()
            .map(|disk| {
                if progress.disks.iter().any(|done| done.source == disk.path) {
                    0
                } else {
                    transfer::allocated(Path::new(&disk.path)).max(1)
                }
            })
            .collect();
        self.require_space(package, &plan, &formats, &pending)?;

        let total = pending.iter().sum::<u64>().max(1);
        let mut finished = 0;
        let mut entries = Vec::new();
        let mut metadata = self.metadata();
        for (index, disk) in plan.copies.iter().enumerate() {
            let place = |part: u64| 2 + ((finished + part) * 93 / total) as u8;
            let file = format!(
                "disks/{}",
                disk_file_name(&disk.path, formats[index], index)
            );
            let done = progress
                .disks
                .iter()
                .find(|done| done.source == disk.path)
                .cloned();
            let entry = match done {
                Some(done) => done.entry,
                None => {
                    let shown = format!("disk {} of {}", index + 1, plan.copies.len());
                    let span = (place(0), place(pending[index]));
                    let entry =
                        self.export_disk(disk, formats[index], package, &file, &shown, span)?;
                    progress.disks.push(FinishedDisk {
                        source: disk.path.clone(),
                        stamp: stamps[index].clone(),
                        format: format_name(formats[index]).into(),
                        entry: entry.clone(),
                    });
                    write_json(&package.join(PROGRESS), progress)?;
                    entry
                }
            };
            finished += pending[index];
            plan.xml = replace_disk_path(
                &plan.xml,
                &disk.path,
                &entry.file,
                driver_type(formats[index]),
            )?;
            metadata.disks.push(PackageDisk {
                file: entry.file.clone(),
                format: format_name(formats[index]).into(),
                source_path: disk.path.clone(),
            });
            entries.push(entry);
        }
        metadata.omitted_disks = std::mem::take(&mut plan.omitted);

        verify_self_contained(&plan.xml, package)?;
        let nvram = self.export_nvram(package, &mut plan.warnings)?;
        metadata.files = self.export_extra_files(package, &mut plan.warnings)?;
        let xml = sanitize_export_xml(&plan.xml, nvram.then_some(NVRAM));
        write_text(&package.join("domain.xml"), &xml)?;
        write_json(&package.join("metadata.json"), &metadata)?;
        write_json(&package.join("firmware.json"), &self.firmware(nvram))?;

        let mut small: Vec<String> = ["domain.xml", "metadata.json", "firmware.json"]
            .map(String::from)
            .into();
        small.extend(nvram.then(|| NVRAM.to_string()));
        small.extend(metadata.files.iter().map(|item| item.file.clone()));
        let meter = Meter::new(self.control, "verify", "Checking the package", (96, 98))?;
        for file in small {
            let path = package.join(&file);
            entries.push(ManifestFile {
                size: fs::metadata(&path).map_or(0, |facts| facts.len()),
                sha256: transfer::sha256(&path, &meter)?,
                file,
            });
        }
        // Read everything that an import will rely on once more.
        let written = fs::read_to_string(package.join("domain.xml")).unwrap_or_default();
        verify_self_contained(&written, package)?;
        self.require_unchanged()?;
        if plan
            .copies
            .iter()
            .map(source_stamp)
            .ne(stamps.iter().cloned())
        {
            // The changed disk is copied again, because its stamp differs.
            return Err(Error::Hypervisor(
                "a virtual disk changed during the export. Export again".into(),
            ));
        }
        let manifest = Manifest {
            format_version: FORMAT_VERSION,
            name: self.name.into(),
            created_by: format!("Veyron {}", env!("CARGO_PKG_VERSION")),
            files: entries,
        };
        write_json(&package.join(MANIFEST), &manifest)?;
        check_cancelled(self.control, "export cancelled before it was completed")?;
        for file in [PROGRESS, NOTE] {
            fs::remove_file(package.join(file)).map_err(|error| {
                Error::Hypervisor(format!("could not finish the package: {error}"))
            })?;
        }
        let target = free_name(&self.root.join(format!("{}-export", self.name)));
        fs::rename(package, &target)
            .map_err(|error| Error::Hypervisor(format!("could not finish the package: {error}")))?;
        let _ = File::open(self.root).and_then(|dir| dir.sync_all());
        let size = manifest.files.iter().map(|file| file.size).sum();
        report(self.control, "done", "Export completed and checked.", 100);
        let mut files = vec![target.join(MANIFEST).display().to_string()];
        files.extend(
            manifest
                .files
                .iter()
                .map(|file| target.join(&file.file).display().to_string()),
        );
        Ok(ExportOutcome {
            package_path: target.display().to_string(),
            files,
            warnings: plan.warnings,
            checked: format!(
                "{} disk(s) and {} other files, {} in total, were checked after writing.",
                metadata.disks.len(),
                manifest.files.len() - metadata.disks.len(),
                format_bytes(size)
            ),
        })
    }

    fn require_space(
        &self,
        package: &Path,
        plan: &ExportPlan,
        formats: &[DiskFormat],
        pending: &[u64],
    ) -> Result<()> {
        let needed: u64 = plan
            .copies
            .iter()
            .zip(formats)
            .zip(pending)
            .filter(|((disk, format), _)| {
                disk.format != driver_type(**format)
                    || access(&disk.path) != Access::Direct
                    || !transfer::may_share_blocks(Path::new(&disk.path), package)
            })
            .map(|(_, bytes)| *bytes)
            .sum();
        match transfer::free_space(package) {
            Some(free) if free < needed => Err(Error::InvalidConfig(format!(
                "the export needs {} and {} has {} free. Choose a folder on another drive",
                format_bytes(needed),
                self.root.display(),
                format_bytes(free)
            ))),
            _ => Ok(()),
        }
    }

    /// Copy one disk, check the copy, and return its manifest entry.
    fn export_disk(
        &self,
        disk: &ExportCopy,
        format: DiskFormat,
        package: &Path,
        file: &str,
        shown: &str,
        (from, to): (u8, u8),
    ) -> Result<ManifestFile> {
        let dest = package.join(file);
        // A finished copy would be in the progress record.
        let _ = fs::remove_file(&dest);
        let copied = from + (u16::from(to.saturating_sub(from)) * 3 / 5) as u8;
        let meter = Meter::new(
            self.control,
            "copy",
            format!("Copying {shown}"),
            (from, copied),
        )?;
        let fetched = package.join(format!("{file}.fetched"));
        let _ = fs::remove_file(&fetched);
        let source = match access(&disk.path) {
            Access::Direct => PathBuf::from(&disk.path),
            Access::Missing => return Err(missing_disk(&disk.path)),
            Access::Libvirt => {
                transfer::fetch(self.conn, Path::new(&disk.path), &fetched, &meter)?;
                fetched.clone()
            }
        };
        let result = (|| {
            let info = image_info(&source.display().to_string(), Some(&disk.format))?;
            if source == fetched && info.files.len() > 1 {
                return Err(Error::InvalidConfig(format!(
                    "{} is based on {}, and your user cannot read these files. Merge the external snapshots of the machine first",
                    disk.path, info.files[1]
                )));
            }
            if info.files.len() > 1 || disk.format != driver_type(format) {
                transfer::convert_image(
                    &source,
                    Some(&disk.format),
                    &dest,
                    driver_type(format),
                    &meter,
                )?;
            } else if source == fetched {
                fs::rename(&fetched, &dest)
                    .map_err(|error| Error::Hypervisor(error.to_string()))?;
            } else {
                transfer::copy_file(&source, &dest, &meter)?;
            }
            let meter = Meter::new(
                self.control,
                "verify",
                format!("Checking {shown}"),
                (copied, to),
            )?;
            check_image(&dest, format, Some(info.virtual_size), self.control)?;
            Ok(ManifestFile {
                file: file.into(),
                size: fs::metadata(&dest).map_or(0, |facts| facts.len()),
                sha256: transfer::sha256(&dest, &meter)?,
            })
        })();
        let _ = fs::remove_file(&fetched);
        if result.is_err() {
            let _ = fs::remove_file(&dest);
        }
        result
    }

    /// Copy the UEFI variables. Without them the machine still starts, so a
    /// failure is reported and does not end the export.
    fn export_nvram(&self, package: &Path, warnings: &mut Vec<String>) -> Result<bool> {
        let Some(path) = existing_nvram_path(self.xml).map(|path| unescape(&path)) else {
            return Ok(false);
        };
        let dest = package.join(NVRAM);
        let _ = fs::remove_file(&dest);
        // Keys that were added since the last start are only in the template.
        let path = nvram_template(self.xml)
            .map(|template| unescape(&template))
            .filter(|template| {
                access(&path) == Access::Missing
                    && crate::secure_boot::is_own_template(Path::new(template))
                    && Path::new(template).is_file()
            })
            .unwrap_or(path);
        let result = if access(&path) == Access::Missing {
            Err(Error::NotFound("the machine has not stored any yet".into()))
        } else {
            let meter = Meter::new(
                self.control,
                "copy",
                "Copying the firmware variables",
                (95, 95),
            )?;
            fs::create_dir_all(package.join("nvram"))
                .map_err(|error| Error::Hypervisor(error.to_string()))
                .and_then(|()| transfer::fetch(self.conn, Path::new(&path), &dest, &meter))
        };
        match result {
            Ok(()) => Ok(true),
            Err(error @ Error::Interrupted(_)) => Err(error),
            Err(error) => {
                warnings.push(format!(
                    "The firmware variables {path} are not included ({}). An import creates new ones: the machine starts, but added boot entries and own Secure Boot keys are lost.",
                    detail(&error)
                ));
                Ok(false)
            }
        }
    }

    fn export_extra_files(
        &self,
        package: &Path,
        warnings: &mut Vec<String>,
    ) -> Result<Vec<PackageFile>> {
        let mut files = Vec::new();
        let dir = package.join("files");
        let _ = fs::remove_dir_all(&dir);
        let meter = Meter::new(self.control, "copy", "Copying small files", (95, 96))?;
        for path in extra_files(self.xml) {
            let size = fs::metadata(&path).map_or(0, |facts| facts.len());
            let found = access(&path);
            if found == Access::Missing || size > LARGEST_EXTRA_FILE {
                warnings.push(format!(
                    "The definition refers to {path}, which {}. An import leaves this part out.",
                    if found == Access::Missing {
                        "does not exist on this computer, so the machine may not start here either"
                    } else {
                        "is too large to be included"
                    }
                ));
                continue;
            }
            fs::create_dir_all(&dir).map_err(|error| Error::Hypervisor(error.to_string()))?;
            let name = Path::new(&path)
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            let file = format!("files/{}-{name}", files.len());
            match transfer::fetch(self.conn, Path::new(&path), &package.join(&file), &meter) {
                Ok(()) => files.push(PackageFile {
                    file,
                    source_path: path,
                }),
                Err(error @ Error::Interrupted(_)) => return Err(error),
                Err(error) => {
                    warnings.push(format!("{path} is not included: {}.", detail(&error)));
                }
            }
        }
        Ok(files)
    }
}

/// One disk file to copy into a package.
#[derive(Debug, PartialEq, Eq)]
struct ExportCopy {
    path: String,
    /// Format named by the definition. A guest can write anything into a raw
    /// disk, so the format is never guessed from the contents.
    format: String,
    removable: bool,
}

#[derive(Debug)]
pub(crate) struct ExportPlan {
    /// The source definition without the disks that stay behind.
    xml: String,
    copies: Vec<ExportCopy>,
    omitted: Vec<OmittedDisk>,
    warnings: Vec<String>,
}

/// Decide what happens to every disk, or refuse an export that cannot work.
///
/// A disk is either copied into the package or removed from the exported
/// definition. Nothing may keep pointing at a file of this host.
pub(crate) fn plan_export(source_xml: &str, choices: &[ExportDiskChoice]) -> Result<ExportPlan> {
    let boot_target = boot_disk_target(source_xml);
    let mut plan = ExportPlan {
        xml: String::new(),
        copies: Vec::new(),
        omitted: Vec::new(),
        warnings: host_reference_warnings(source_xml),
    };
    plan.xml = map_disks(source_xml, |block| {
        let disk = parse_disk(block);
        let Some(source) = open_tag(block, "<source") else {
            return Ok(Some(block.to_string()));
        };
        let file = disk_file(block);
        let shown = file.clone().unwrap_or_else(|| disk.path.clone());
        let included = choices
            .iter()
            .find(|choice| choice.path == shown || choice.path == disk.path)
            .map(|choice| choice.include);
        let target = disk.target.as_str();

        if matches!(disk.device.as_str(), "cdrom" | "floppy") {
            return match file {
                Some(path) if included == Some(true) => {
                    add_copy(&mut plan.copies, path, driver_format(block), true);
                    Ok(Some(block.to_string()))
                }
                _ => {
                    plan.warnings.push(format!(
                        "The medium in drive {target} ({shown}) is not included. The drive is exported empty."
                    ));
                    Ok(Some(without_source(block, source)))
                }
            };
        }
        match included {
            None => Err(Error::InvalidConfig(format!(
                "disk {target} ({shown}) was added after the export was prepared; open the export window again"
            ))),
            Some(false) if boot_target.as_deref() == Some(target) => {
                Err(Error::InvalidConfig(format!(
                    "disk {target} ({shown}) is the disk this virtual machine boots from, so a complete export must include it"
                )))
            }
            Some(false) => {
                plan.warnings.push(format!(
                    "Disk {target} ({shown}) is not included and was removed from the exported definition."
                ));
                plan.omitted.push(OmittedDisk {
                    target: target.to_string(),
                    file: Path::new(&shown)
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                });
                Ok(None)
            }
            Some(true) => {
                let Some(path) = file else {
                    return Err(Error::InvalidConfig(format!(
                        "disk {target} ({shown}) is not stored in a file and cannot be copied into a package; leave it out to export the other disks"
                    )));
                };
                if block.contains("<encryption") {
                    return Err(Error::InvalidConfig(format!(
                        "disk {target} ({path}) is encrypted, and its key cannot be exported; leave it out to export the other disks"
                    )));
                }
                let format = driver_format(block);
                if !matches!(format.as_str(), "raw" | "qcow2" | "vmdk") {
                    return Err(Error::InvalidConfig(format!(
                        "disk format {format} of {path} is not supported for export"
                    )));
                }
                add_copy(&mut plan.copies, path, format, false);
                Ok(Some(block.to_string()))
            }
        }
    })?;
    for copy in &plan.copies {
        require_disk_file(&copy.path)?;
    }
    Ok(plan)
}

fn add_copy(copies: &mut Vec<ExportCopy>, path: String, format: String, removable: bool) {
    if !copies.iter().any(|copy| copy.path == path) {
        copies.push(ExportCopy {
            path,
            format,
            removable,
        });
    }
}

fn require_disk_file(path: &str) -> Result<()> {
    if access(path) == Access::Missing {
        Err(missing_disk(path))
    } else {
        Ok(())
    }
}

/// Image format named by the definition. libvirt treats a missing type as raw.
fn driver_format(block: &str) -> String {
    open_tag(block, "<driver ")
        .and_then(|range| attr_value(&block[range], "type"))
        .unwrap_or_else(|| "raw".into())
}

/// Target of the hard disk the guest boots from: the one with the lowest boot
/// order, or the first one when no order is set.
pub(crate) fn boot_disk_target(xml: &str) -> Option<String> {
    let mut first = None;
    let mut ordered: Option<(u32, String)> = None;
    let _ = map_disks(xml, |block| {
        let disk = parse_disk(block);
        if !matches!(disk.device.as_str(), "cdrom" | "floppy") {
            let order = open_tag(block, "<boot ")
                .and_then(|range| attr_value(&block[range], "order"))
                .and_then(|order| order.parse::<u32>().ok());
            if let Some(order) = order {
                if ordered.as_ref().is_none_or(|(lowest, _)| order < *lowest) {
                    ordered = Some((order, disk.target.clone()));
                }
            }
            first.get_or_insert(disk.target);
        }
        Ok(Some(String::new()))
    });
    ordered.map(|(_, target)| target).or(first)
}

/// Things besides disks that the target host has to provide itself.
fn host_reference_warnings(xml: &str) -> Vec<String> {
    let mut warnings = Vec::new();
    if xml.contains("<filesystem ") {
        warnings.push(
            "Shared folders refer to folders on this computer. Set them again after importing."
                .into(),
        );
    }
    if ["<kernel>", "<initrd>", "<dtb>"]
        .iter()
        .any(|tag| xml.contains(tag))
    {
        warnings.push(
            "The machine starts from a kernel file on this computer, which is not included.".into(),
        );
    }
    for block in elements(xml, "qemu:arg") {
        let value = unescape(&attr_of(block, "value").unwrap_or_default());
        if let Some(path) = client_socket(&value) {
            warnings.push(format!(
                "The machine connects to {path}, a socket of a program on this computer. The program is not part of the export, and an import without it leaves the connection out."
            ));
        }
    }
    if xml.contains("<hostdev ") {
        warnings.push("Devices of this computer that are assigned to the machine do not exist on another host. Importing leaves out PCI devices.".into());
    }
    warnings
}

/// A definition on its own names disks but does not carry them. Say so.
fn definition_warnings(parsed: &ParsedDomain, xml: &str) -> Vec<String> {
    let mut warnings = Vec::new();
    let disks: Vec<&str> = parsed
        .disks
        .iter()
        .map(|disk| disk.path.as_str())
        .filter(|path| !path.is_empty() && *path != "unspecified")
        .collect();
    if !disks.is_empty() {
        warnings.push(format!(
            "This definition contains no disks and still refers to {}. Use a complete export to move the machine to another computer.",
            disks.join(", ")
        ));
    }
    warnings.extend(host_reference_warnings(xml));
    warnings
}

/// Last check before a package is written: every disk must be inside it.
pub(crate) fn verify_self_contained(xml: &str, package: &Path) -> Result<()> {
    map_disks(xml, |block| {
        if open_tag(block, "<source").is_some() {
            let file = disk_file(block).unwrap_or_default();
            if !file.starts_with("disks/") || !package.join(&file).is_file() {
                return Err(Error::Hypervisor(format!(
                    "the package would depend on {file} outside of it, so it was not written"
                )));
            }
        }
        Ok(Some(String::new()))
    })
    .map(|_| ())
}

/// Files besides disks and firmware that the machine reads at its start.
fn extra_files(xml: &str) -> Vec<String> {
    let mut found = Vec::new();
    if let Some(os) = first_element(xml, "os") {
        for tag in ["kernel", "initrd", "dtb", "table"] {
            for block in elements(os, tag) {
                found.extend(
                    block
                        .split('>')
                        .nth(1)
                        .and_then(|rest| rest.split('<').next())
                        .map(|path| unescape(path.trim())),
                );
            }
        }
    }
    for block in elements(xml, "qemu:arg") {
        let value = unescape(&attr_of(block, "value").unwrap_or_default());
        // A socket belongs to a running program and not to the machine.
        if !value.starts_with("socket,") && !value.starts_with("unix:") {
            found.extend(option_files(&value));
        }
    }
    let mut files: Vec<String> = Vec::new();
    for path in found {
        let system = ["/dev/", "/run/", "/proc/", "/sys/", "/usr/share/"];
        if path.starts_with('/')
            && !system.iter().any(|dir| path.starts_with(dir))
            && !files.contains(&path)
        {
            files.push(path);
        }
    }
    files
}

fn source_stamp(disk: &ExportCopy) -> String {
    let files = match access(&disk.path) {
        Access::Direct if disk.format != "raw" => image_info(&disk.path, Some(&disk.format))
            .map_or_else(|_| vec![disk.path.clone()], |info| info.files),
        _ => vec![disk.path.clone()],
    };
    stamp(&files)
}

pub(crate) fn format_name(format: DiskFormat) -> &'static str {
    match format {
        DiskFormat::Raw => "raw",
        DiskFormat::Iso => "iso",
        DiskFormat::Qcow2 => "qcow2",
    }
}

/// `path`, or the same with a number if it is taken.
fn free_name(path: &Path) -> PathBuf {
    let text = path.display().to_string();
    std::iter::once(path.to_path_buf())
        .chain((2..).map(|number| PathBuf::from(format!("{text}-{number}"))))
        .find(|candidate| candidate.symlink_metadata().is_err())
        .unwrap_or_else(|| path.to_path_buf())
}

fn missing_disk(path: &str) -> Error {
    Error::NotFound(format!(
        "the virtual disk {path} does not exist. Restore it or remove it from the machine, then export again"
    ))
}

fn read_progress(folder: &Path) -> Option<Progress> {
    let name = folder.file_name()?.to_string_lossy().into_owned();
    if !name.ends_with(PARTIAL) || !folder.join(NOTE).is_file() {
        return None;
    }
    serde_json::from_str(&fs::read_to_string(folder.join(PROGRESS)).ok()?).ok()
}

/// Whether `folder` is an unfinished export, which consists only of files that
/// the export created.
pub(crate) fn is_partial_export(folder: &Path) -> bool {
    read_progress(folder).is_some()
}

/// A package that is ready to be imported.
#[derive(Debug, Default)]
pub(crate) struct Package {
    pub(crate) xml: String,
    pub(crate) metadata: PackageMetadata,
    /// Missing in packages of older versions.
    pub(crate) manifest: Option<Manifest>,
    pub(crate) nvram: Option<PathBuf>,
    pub(crate) warnings: Vec<String>,
}

/// Read a package and refuse one that is not complete.
pub(crate) fn open(dir: &Path) -> Result<Package> {
    let shown = dir.display();
    if dir.join(NOTE).exists()
        || dir.join(PROGRESS).exists()
        || shown.to_string().ends_with(PARTIAL)
    {
        return Err(Error::InvalidConfig(format!(
            "{shown} is an export that never finished. Export the machine to the same folder again to complete it"
        )));
    }
    let xml_path = find_package_xml(dir)?;
    let xml = fs::read_to_string(&xml_path)
        .map_err(|err| Error::InvalidConfig(format!("could not read package domain XML: {err}")))?;
    require_domain_xml(&xml)?;
    let mut package = Package {
        xml,
        ..Package::default()
    };
    let read = |name: &str| fs::read_to_string(dir.join(name)).ok();
    match read("metadata.json").map(|text| serde_json::from_str::<PackageMetadata>(&text)) {
        Some(Ok(metadata)) => package.metadata = metadata,
        Some(Err(error)) => {
            return Err(Error::InvalidConfig(format!(
                "metadata.json of the package is damaged: {error}"
            )))
        }
        None => {}
    }
    if package.metadata.format_version > FORMAT_VERSION {
        return Err(Error::InvalidConfig(format!(
            "the package was written by a newer Veyron (package format {}). Update Veyron to import it",
            package.metadata.format_version
        )));
    }
    match read(MANIFEST).map(|text| serde_json::from_str::<Manifest>(&text)) {
        Some(Ok(manifest)) => {
            let mut wrong = Vec::new();
            for file in &manifest.files {
                require_inside(dir, &file.file)?;
                match fs::metadata(dir.join(&file.file)) {
                    Ok(facts) if facts.len() == file.size => {}
                    Ok(facts) => wrong.push(format!(
                        "{} has {} instead of {} bytes",
                        file.file,
                        facts.len(),
                        file.size
                    )),
                    Err(_) => wrong.push(format!("{} is missing", file.file)),
                }
            }
            if !wrong.is_empty() {
                return Err(Error::InvalidConfig(format!(
                    "the package is incomplete: {}. Copy the whole folder again",
                    wrong.join("; ")
                )));
            }
            package.manifest = Some(manifest);
        }
        Some(Err(error)) => {
            return Err(Error::InvalidConfig(format!(
                "manifest.json of the package is damaged: {error}"
            )))
        }
        None if package.metadata.format_version >= 2 => {
            return Err(Error::InvalidConfig(
                "the package has no manifest.json, so it is not complete. Copy the whole folder again, or export the machine again".into(),
            ))
        }
        None => package.warnings.push(
            "This package comes from an older version of Veyron and has no checksums. Its disks are checked for errors, but a changed file cannot be noticed.".into(),
        ),
    }
    // The checksums cover the texts, which decide everything else.
    if let Some(manifest) = &package.manifest {
        let meter = Meter::new(
            &veyron_core::portability::NoopControl,
            "verify",
            "Checking the package",
            (0, 0),
        )?;
        for name in ["domain.xml", "metadata.json"] {
            let listed = manifest.files.iter().find(|file| file.file == name);
            if listed.map(|file| file.sha256.clone())
                != Some(transfer::sha256(&dir.join(name), &meter)?)
            {
                return Err(Error::InvalidConfig(format!(
                    "{name} of the package was changed or damaged after the export"
                )));
            }
        }
    }
    let nvram = existing_nvram_path(&package.xml)
        .filter(|path| !Path::new(path).is_absolute())
        .filter(|path| require_inside(dir, path).is_ok())
        .map(|path| dir.join(path));
    package.nvram = nvram.filter(|path| path.is_file());
    package
        .metadata
        .files
        .retain(|item| require_inside(dir, &item.file).is_ok() && dir.join(&item.file).is_file());
    Ok(package)
}

/// Refuse a relative path that leaves the package, also through a link.
pub(crate) fn require_inside(dir: &Path, file: &str) -> Result<()> {
    let inside = !Path::new(file).is_absolute()
        && match (dir.canonicalize(), dir.join(file).canonicalize()) {
            (Ok(root), Ok(path)) => path.starts_with(root),
            // Whether it exists is checked separately.
            _ => !Path::new(file)
                .components()
                .any(|part| part == std::path::Component::ParentDir),
        };
    if inside {
        Ok(())
    } else {
        Err(Error::InvalidConfig(format!(
            "the package refers to {file}, which is outside of the package"
        )))
    }
}

/// Unpack `NAME.tar.gz` to a folder `NAME` beside it, once.
///
/// The folder gets its name when everything is unpacked, so a folder with that
/// name is complete and is used again.
pub fn unpack(archive: &str, control: &dyn OperationControl) -> Result<String> {
    let stem = archive_stem(archive)
        .ok_or_else(|| Error::InvalidConfig(format!("{archive} is not a packed export")))?;
    let target = PathBuf::from(format!("{stem}-unpacked"));
    if !target.is_dir() {
        let parent = target.parent().unwrap_or(Path::new("/"));
        if !transfer::is_writable_folder(parent) {
            return Err(Error::PermissionDenied(format!(
                "your user cannot write to {}, where the archive would be unpacked. Move the archive to another folder",
                parent.display()
            )));
        }
        let size = fs::metadata(archive).map_or(0, |facts| facts.len());
        if transfer::free_space(parent).is_some_and(|free| free < size) {
            return Err(Error::InvalidConfig(format!(
                "there is not enough free space in {} to unpack the archive",
                parent.display()
            )));
        }
        let part = PathBuf::from(format!("{stem}-unpacking{PARTIAL}"));
        // Only this function creates a folder of this name.
        let _ = fs::remove_dir_all(&part);
        fs::create_dir(&part).map_err(|error| {
            Error::InvalidConfig(format!("could not create {}: {error}", part.display()))
        })?;
        report(control, "unpack", "Unpacking the archive…", 5);
        let result = run_cancellable(
            Command::new("tar")
                .args([
                    "--extract",
                    "--sparse",
                    "--no-same-owner",
                    "--no-same-permissions",
                ])
                .arg("--file")
                .arg(archive)
                .arg("--directory")
                .arg(&part),
            &|| control.cancelled(),
        )
        .and_then(|()| require_plain_files(&part))
        .and_then(|()| {
            fs::rename(&part, &target).map_err(|error| Error::Hypervisor(error.to_string()))
        });
        if let Err(error) = result {
            let _ = fs::remove_dir_all(&part);
            return Err(match error {
                Error::Hypervisor(detail) => {
                    Error::InvalidConfig(format!("could not unpack {archive}: {detail}"))
                }
                other => other,
            });
        }
    }
    // The archive holds either the package folder or its contents.
    let mut candidates = vec![target.clone()];
    candidates.extend(
        fs::read_dir(&target)
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.path()),
    );
    candidates
        .iter()
        .find(|dir| dir.is_dir() && find_package_xml(dir).is_ok())
        .map(|dir| dir.display().to_string())
        .ok_or_else(|| {
            Error::InvalidConfig(format!(
                "{archive} does not contain an export package. It was unpacked to {}",
                target.display()
            ))
        })
}

/// Links in a foreign archive could point anywhere on this computer.
fn require_plain_files(dir: &Path) -> Result<()> {
    let failed = |error: std::io::Error| Error::Hypervisor(error.to_string());
    for entry in fs::read_dir(dir).map_err(failed)? {
        let entry = entry.map_err(failed)?;
        let kind = entry.file_type().map_err(failed)?;
        if kind.is_dir() {
            require_plain_files(&entry.path())?;
        } else if !kind.is_file() {
            return Err(Error::InvalidConfig(format!(
                "the archive contains {}, which is neither a file nor a folder",
                entry.file_name().to_string_lossy()
            )));
        }
    }
    Ok(())
}
