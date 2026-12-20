use std::collections::HashSet;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};
use veyron_core::error::{Error, Result};
use veyron_core::ids::VmId;
use veyron_core::portability::{
    detect_source_kind, validate_new_file, ExportDiskChoice, ExportKind, ExportOutcome,
    ExportRequest, ImageFormat, ImportConflict, ImportDiskReview, ImportInspectRequest,
    ImportOutcome, ImportReview, ImportSourceKind, OperationControl, OperationProgress,
};
use veyron_core::vm::config::{DiskFormat, FirmwareKind, VmConfig};
use veyron_core::vm::create::{fresh_vm_id, validate_machine_name};
use veyron_core::vm::state::{VmPowerState, VmSummary};
use virt::connect::Connect;
use virt::domain::Domain;
use virt::sys;

use crate::domain_xml::{escape, render_domain_xml};
use crate::error::map_virt_error;
use crate::firmware::{existing_nvram_path, resolve_firmware};
use crate::state::map_domain_state;
use crate::storage::{
    activate_storage_pool, pool_directory, refresh_storage_pool, resolve_pool_by_name,
    volume_file_name_for, volume_used_by_any_domain,
};
use crate::xml::{parse_disk, ParsedDomain};

const LIST_FLAGS: sys::virConnectListAllDomainsFlags =
    sys::VIR_CONNECT_LIST_DOMAINS_ACTIVE | sys::VIR_CONNECT_LIST_DOMAINS_INACTIVE;

#[derive(Debug, Serialize, Deserialize)]
struct PackageMetadata {
    name: String,
    uuid: String,
    firmware: String,
    chipset: String,
    vcpus: u32,
    memory_mib: u32,
    disks: Vec<PackageDisk>,
    /// Disks left out of the package and removed from its definition.
    #[serde(default)]
    omitted_disks: Vec<OmittedDisk>,
    gpu_metadata: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct OmittedDisk {
    target: String,
    file: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PackageDisk {
    file: String,
    format: String,
    source_path: String,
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

struct CreatedFile {
    path: String,
    pool: Option<String>,
    volume: Option<String>,
}

struct Rollback {
    files: Vec<CreatedFile>,
    defined: Option<String>,
    package_dir: Option<PathBuf>,
}

impl Rollback {
    fn new() -> Self {
        Self {
            files: Vec::new(),
            defined: None,
            package_dir: None,
        }
    }

    fn rollback(&mut self, conn: Option<&Connect>) {
        if let (Some(conn), Some(name)) = (conn, self.defined.take()) {
            if let Ok(domain) = conn.lookup_domain_by_name(&name) {
                if domain.is_active().unwrap_or(false) {
                    let _ = domain.destroy();
                }
                let _ = domain.undefine_flags(sys::VIR_DOMAIN_UNDEFINE_NVRAM);
                let _ = domain.undefine();
            }
        }
        for file in self.files.drain(..) {
            if let (Some(conn), Some(pool), Some(volume)) =
                (conn, file.pool.as_deref(), file.volume.as_deref())
            {
                if let Ok(found) = conn.lookup_storage_pool_by_name(pool) {
                    if let Ok(vol) = found.lookup_storage_vol_by_name(volume) {
                        let _ = vol.delete(0);
                        continue;
                    }
                }
            }
            let _ = fs::remove_file(&file.path);
        }
        if let Some(dir) = self.package_dir.take() {
            let _ = fs::remove_dir_all(dir);
        }
    }
}

pub fn inspect_import(conn: &Connect, request: &ImportInspectRequest) -> Result<ImportReview> {
    request.validate()?;
    build_review(conn, request)
}

pub fn import_vm(
    conn: &Connect,
    request: &veyron_core::portability::ImportRequest,
    control: &dyn OperationControl,
) -> Result<ImportOutcome> {
    request.validate()?;
    report(control, "inspect", "Validating the import source…", 5);
    check_cancelled(control, "import cancelled before validation")?;
    let review = build_review(conn, &request.inspect)?;
    if !review.can_import() {
        let detail = review
            .conflicts
            .iter()
            .map(|item| {
                format!(
                    "{} {} is already used by {}",
                    item.kind, item.value, item.existing
                )
            })
            .collect::<Vec<_>>()
            .join("; ");
        return Err(Error::AlreadyExists(format!(
            "import is blocked by conflicts: {detail}"
        )));
    }
    if review.sanitized_xml.trim().is_empty() {
        return Err(Error::InvalidConfig(
            "imported configuration did not produce a domain definition".into(),
        ));
    }

    let mut rollback = Rollback::new();
    let result = (|| {
        let mut xml = review.sanitized_xml.clone();
        let mut disk_paths = Vec::new();
        let total = review.disks.len().max(1);
        for (index, disk) in review.disks.iter().enumerate() {
            check_cancelled(control, "import cancelled while copying disks")?;
            report(
                control,
                "copy",
                &format!("Preparing disk {} of {}", index + 1, review.disks.len()),
                10 + ((index as u8) * 60 / total as u8),
            );
            if request.inspect.copy_disks {
                if disk.source_path.is_empty() || disk.source_path == "unspecified" {
                    continue;
                }
                let created =
                    copy_or_convert_disk(conn, &request.inspect, disk, control, &mut rollback)?;
                xml = replace_disk_path(
                    &xml,
                    &disk.source_path,
                    &created,
                    driver_type(disk.dest_format),
                )?;
                disk_paths.push(created);
            } else if !disk.source_path.is_empty() && disk.source_path != "unspecified" {
                if !Path::new(&disk.source_path).is_file() {
                    return Err(Error::NotFound(format!(
                        "imported disk was not found: {}",
                        disk.source_path
                    )));
                }
                disk_paths.push(disk.source_path.clone());
            }
        }

        xml = prepare_import_firmware(&xml, disk_paths.first().map(String::as_str), &mut rollback)?;
        check_cancelled(
            control,
            "import cancelled before defining the virtual machine",
        )?;
        report(
            control,
            "define",
            "Defining the imported virtual machine…",
            85,
        );
        if conn.lookup_domain_by_name(&review.name).is_ok() {
            return Err(Error::AlreadyExists(format!(
                "virtual machine {} already exists",
                review.name
            )));
        }
        if !review.uuid.is_empty() && conn.lookup_domain_by_uuid_string(&review.uuid).is_ok() {
            return Err(Error::AlreadyExists(format!(
                "virtual machine UUID {} already exists",
                review.uuid
            )));
        }
        let defined = conn
            .define_domain_xml_flags(&xml, sys::VIR_DOMAIN_DEFINE_VALIDATE)
            .or_else(|_| conn.define_domain_xml(&xml))
            .map_err(|err| map_virt_error(err, "define imported virtual machine"))?;
        rollback.defined = Some(review.name.clone());
        if defined.is_active().unwrap_or(false) {
            return Err(Error::Hypervisor(
                "imported virtual machine was defined in an active state".into(),
            ));
        }
        let summary = summary_from_domain(&defined)?;
        rollback.defined = None;
        rollback.files.clear();
        report(control, "done", "Import completed.", 100);
        Ok(ImportOutcome {
            summary,
            disk_paths,
        })
    })();

    match result {
        Ok(outcome) => Ok(outcome),
        Err(error) => {
            rollback.rollback(Some(conn));
            Err(error)
        }
    }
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
            .map_err(|err| map_virt_error(err, "read domain name"))?
    } else {
        parsed.name.clone()
    };
    validate_machine_name(&name)?;

    let dest_root = PathBuf::from(request.destination.trim());
    if dest_root.exists() && !dest_root.is_dir() {
        return Err(Error::InvalidConfig(format!(
            "export destination is not a directory: {}",
            dest_root.display()
        )));
    }
    let created_dirs: Vec<PathBuf> = dest_root
        .ancestors()
        .take_while(|dir| !dir.as_os_str().is_empty() && !dir.exists())
        .map(Path::to_path_buf)
        .collect();
    let remove_created_dirs = || {
        for dir in &created_dirs {
            // Fails, as intended, once a directory holds other files.
            let _ = fs::remove_dir(dir);
        }
    };
    fs::create_dir_all(&dest_root).map_err(|err| {
        remove_created_dirs();
        Error::InvalidConfig(format!(
            "could not create export destination {}: {err}",
            dest_root.display()
        ))
    })?;

    let mut rollback = Rollback::new();
    let result = (|| {
        report(control, "prepare", "Preparing export package…", 5);
        check_cancelled(control, "export cancelled before writing files")?;
        match request.kind {
            ExportKind::Definition => export_definition(
                &source_xml,
                &parsed,
                &name,
                &dest_root,
                control,
                &mut rollback,
            ),
            ExportKind::Complete => export_complete(
                conn,
                &source_xml,
                &parsed,
                &name,
                request,
                &dest_root,
                control,
                &mut rollback,
            ),
        }
    })();

    let result = result.and_then(|outcome| {
        if inactive_xml(&domain)? == source_xml {
            Ok(outcome)
        } else {
            Err(Error::Hypervisor(
                "the virtual machine definition changed during the export; nothing was exported"
                    .into(),
            ))
        }
    });

    match result {
        Ok(outcome) => {
            rollback.package_dir = None;
            rollback.files.clear();
            Ok(outcome)
        }
        Err(error) => {
            rollback.rollback(None);
            remove_created_dirs();
            Err(error)
        }
    }
}

pub fn read_domain_xml(conn: &Connect, id: &VmId) -> Result<String> {
    let domain = lookup_domain(conn, id)?;
    inactive_xml(&domain)
}

pub fn storage_pool_path(conn: &Connect, pool: &str) -> Result<String> {
    let uri = conn
        .uri()
        .map_err(|err| map_virt_error(err, "read connection URI"))?;
    let found = resolve_pool_by_name(conn, &uri, pool.trim())?;
    pool_directory(&found)
}

pub fn inspect_image_format(path: &str) -> (ImageFormat, u64) {
    inspect_format(path)
}

pub fn convert_disk_image(source: &str, dest: &str, dest_format: DiskFormat) -> Result<()> {
    validate_new_file(dest)?;
    let format_name = match dest_format {
        DiskFormat::Raw => "raw",
        DiskFormat::Qcow2 => "qcow2",
        DiskFormat::Iso => {
            return Err(Error::InvalidConfig(
                "ISO images are not conversion targets".into(),
            ))
        }
    };
    let output = Command::new("qemu-img")
        .args(["convert", "-O", format_name, source, dest])
        .output()
        .map_err(|err| Error::Hypervisor(format!("qemu-img convert failed to start: {err}")))?;
    if !output.status.success() {
        let _ = fs::remove_file(dest);
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(Error::Hypervisor(format!(
            "could not convert {source} to {format_name}: {}",
            stderr.trim()
        )));
    }
    Ok(())
}

fn export_definition(
    source_xml: &str,
    parsed: &ParsedDomain,
    name: &str,
    dest_root: &Path,
    control: &dyn OperationControl,
    rollback: &mut Rollback,
) -> Result<ExportOutcome> {
    let xml_path = dest_root.join(format!("{name}.xml"));
    let meta_path = dest_root.join(format!("{name}.metadata.json"));
    let firmware_path = dest_root.join(format!("{name}.firmware.json"));
    for path in [&xml_path, &meta_path, &firmware_path] {
        validate_new_file(&path.display().to_string())?;
    }
    let sanitized = sanitize_export_xml(source_xml, None);
    write_new_file(&xml_path, &sanitized, rollback)?;
    report(control, "metadata", "Writing firmware metadata…", 60);
    check_cancelled(control, "export cancelled while writing the definition")?;
    write_new_file(
        &meta_path,
        &serde_json::to_string_pretty(&package_metadata(parsed, &sanitized, &[], &[]))
            .unwrap_or_default(),
        rollback,
    )?;
    write_new_file(
        &firmware_path,
        &serde_json::to_string_pretty(&firmware_metadata(source_xml, parsed)).unwrap_or_default(),
        rollback,
    )?;
    report(control, "done", "Definition export completed.", 100);
    Ok(ExportOutcome {
        package_path: xml_path.display().to_string(),
        files: vec![
            xml_path.display().to_string(),
            meta_path.display().to_string(),
            firmware_path.display().to_string(),
        ],
        warnings: definition_warnings(parsed, source_xml),
    })
}

fn export_complete(
    conn: &Connect,
    source_xml: &str,
    parsed: &ParsedDomain,
    name: &str,
    request: &ExportRequest,
    dest_root: &Path,
    control: &dyn OperationControl,
    rollback: &mut Rollback,
) -> Result<ExportOutcome> {
    let domain = lookup_domain(conn, &request.vm_id)?;
    if summary_from_domain(&domain)?.state != VmPowerState::ShutOff {
        return Err(Error::InvalidState(
            "power off the virtual machine before exporting its disks".into(),
        ));
    }
    let package = dest_root.join(format!("{name}-export"));
    if package.exists() {
        return Err(Error::AlreadyExists(format!(
            "export package already exists: {}",
            package.display()
        )));
    }
    fs::create_dir_all(package.join("disks"))
        .map_err(|err| Error::InvalidConfig(format!("could not create export package: {err}")))?;
    rollback.package_dir = Some(package.clone());

    let plan = plan_export(source_xml, &request.disks)?;
    let mut path_map = Vec::new();
    let mut exported_disks = Vec::new();
    let total = plan.copies.len().max(1);
    for (index, disk) in plan.copies.iter().enumerate() {
        check_cancelled(control, "export cancelled while copying disks")?;
        report(
            control,
            "copy",
            &format!("Exporting disk {} of {}", index + 1, plan.copies.len()),
            10 + (index * 70 / total) as u8,
        );
        let dest_format = if disk.removable {
            // Optical images are never converted.
            DiskFormat::Iso
        } else {
            request.convert_format.unwrap_or(if disk.format == "raw" {
                DiskFormat::Raw
            } else {
                DiskFormat::Qcow2
            })
        };
        let file_name = disk_file_name(&disk.path, dest_format, index);
        let dest_path = package.join("disks").join(&file_name).display().to_string();
        copy_image(
            &disk.path,
            Some(&disk.format),
            &dest_path,
            (disk.format != driver_type(dest_format)).then_some(dest_format),
            control,
        )?;
        if dest_format == DiskFormat::Qcow2 && has_backing_file(&dest_path) {
            return Err(Error::Hypervisor(format!(
                "the copy of {} still depends on another file",
                disk.path
            )));
        }
        let relative = format!("disks/{file_name}");
        path_map.push((disk.path.clone(), relative.clone(), dest_format));
        exported_disks.push(PackageDisk {
            file: relative,
            format: match dest_format {
                DiskFormat::Raw => "raw".into(),
                DiskFormat::Iso => "iso".into(),
                DiskFormat::Qcow2 => "qcow2".into(),
            },
            source_path: disk.path.clone(),
        });
    }

    let mut rewritten = plan.xml;
    for (source, relative, format) in &path_map {
        rewritten = replace_disk_path(&rewritten, source, relative, driver_type(*format))?;
    }
    verify_self_contained(&rewritten, &package)?;
    let sanitized = sanitize_export_xml(&rewritten, Some("nvram/vars.fd"));
    let xml_path = package.join("domain.xml");
    write_new_file(&xml_path, &sanitized, rollback)?;
    write_new_file(
        &package.join("metadata.json"),
        &serde_json::to_string_pretty(&package_metadata(
            parsed,
            &sanitized,
            &exported_disks,
            &plan.omitted,
        ))
        .unwrap_or_default(),
        rollback,
    )?;
    write_new_file(
        &package.join("firmware.json"),
        &serde_json::to_string_pretty(&firmware_metadata(source_xml, parsed)).unwrap_or_default(),
        rollback,
    )?;
    report(control, "done", "Complete export completed.", 100);
    let mut files = vec![
        xml_path.display().to_string(),
        package.join("metadata.json").display().to_string(),
        package.join("firmware.json").display().to_string(),
    ];
    files.extend(
        exported_disks
            .iter()
            .map(|disk| package.join(&disk.file).display().to_string()),
    );
    Ok(ExportOutcome {
        package_path: package.display().to_string(),
        files,
        warnings: plan.warnings,
    })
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
struct ExportPlan {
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
fn plan_export(source_xml: &str, choices: &[ExportDiskChoice]) -> Result<ExportPlan> {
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
    if Path::new(path).is_file() {
        Ok(())
    } else {
        Err(Error::NotFound(format!(
            "virtual disk was not found: {path}"
        )))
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
fn boot_disk_target(xml: &str) -> Option<String> {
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
fn verify_self_contained(xml: &str, package: &Path) -> Result<()> {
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

/// Rewrite each `<disk>` element. `None` removes the element.
fn map_disks(xml: &str, mut change: impl FnMut(&str) -> Result<Option<String>>) -> Result<String> {
    const CLOSE: &str = "</disk>";
    let mut updated = String::with_capacity(xml.len());
    let mut rest = xml;
    while let Some(start) = rest.find("<disk ") {
        let Some(length) = rest[start..].find(CLOSE) else {
            break;
        };
        let end = start + length + CLOSE.len();
        match change(&rest[start..end])? {
            Some(block) => {
                updated.push_str(&rest[..start]);
                updated.push_str(&block);
            }
            None => updated.push_str(rest[..start].trim_end()),
        }
        rest = &rest[end..];
    }
    updated.push_str(rest);
    Ok(updated)
}

/// Empty a drive: drop the `<source>` whose opening tag is `open`.
fn without_source(block: &str, open: std::ops::Range<usize>) -> String {
    let end = if block[open.clone()].ends_with("/>") {
        open.end
    } else {
        block[open.start..]
            .find("</source>")
            .map_or(open.end, |close| open.start + close + "</source>".len())
    };
    let emptied = format!("{}{}", block[..open.start].trim_end(), &block[end..]);
    remove_elements(&emptied, "backingStore")
}

fn build_review(conn: &Connect, request: &ImportInspectRequest) -> Result<ImportReview> {
    let request = &ImportInspectRequest {
        source_path: package_of_definition(&request.source_path)
            .unwrap_or_else(|| request.source_path.clone()),
        ..request.clone()
    };
    let kind = detect_source_kind(&request.source_path)?;
    let (xml, source_disks, warnings) = load_import_source(conn, request, kind)?;
    let (xml, source_disks) = resolve_disk_references(&xml, &request.source_path, &source_disks)?;
    let parsed = ParsedDomain::parse(&xml);
    if parsed.name.trim().is_empty() || parsed.name == "unnamed" {
        return Err(Error::InvalidConfig(
            "imported configuration is missing a virtual machine name".into(),
        ));
    }
    let name = if request.name.trim().is_empty() {
        parsed.name.clone()
    } else {
        request.name.trim().to_string()
    };
    validate_machine_name(&name)?;
    let mut uuid = parsed.uuid.clone();
    let mut xml = xml;
    let mut extra_warnings = warnings;
    if request.generate_new_identity {
        uuid = unique_uuid(conn)?;
        xml = replace_first_child(&xml, "uuid", &uuid);
        xml = replace_first_child(&xml, "name", &name);
        let macs = allocate_macs(conn, extract_macs(&xml).len())?;
        xml = replace_macs(&xml, &macs);
        extra_warnings.push(
            "A new UUID and MAC addresses will be generated so the imported guest does not collide with existing definitions.".into(),
        );
    } else {
        xml = replace_first_child(&xml, "name", &name);
    }
    if uuid.is_empty() {
        uuid = unique_uuid(conn)?;
        xml = replace_first_child(&xml, "uuid", &uuid);
        extra_warnings
            .push("The source definition had no UUID, so a new UUID was assigned.".into());
    }

    let dest_dir = destination_directory(conn, request)?;
    let copy_media = kind == ImportSourceKind::Package && request.copy_disks;
    let mut disks = Vec::new();
    for (index, source_path) in source_disks.iter().enumerate() {
        if source_path.is_empty() || source_path == "unspecified" {
            continue;
        }
        let resolved = source_path.clone();
        let removable = parsed
            .disks
            .get(index)
            .is_some_and(|disk| matches!(disk.device.as_str(), "cdrom" | "floppy"));
        if !Path::new(&resolved).is_file() {
            if removable {
                xml = eject(&xml, &resolved)?;
                extra_warnings.push(format!(
                    "The medium {resolved} was not found. The drive is imported empty."
                ));
                continue;
            }
            return Err(Error::NotFound(format!(
                "disk image was not found: {resolved}"
            )));
        }
        let (format, capacity) = inspect_format(&resolved);
        if format == ImageFormat::Iso && copy_media {
            // The package may be deleted after the import.
            let dest_name =
                volume_file_name_for(&format!("{name}-disk{}", index + 1), DiskFormat::Iso);
            disks.push(ImportDiskReview {
                dest_path: Path::new(&dest_dir).join(&dest_name).display().to_string(),
                source_path: resolved,
                source_format: format,
                dest_name,
                dest_format: DiskFormat::Iso,
                convert: false,
                capacity_bytes: capacity,
            });
            continue;
        }
        if format == ImageFormat::Iso {
            extra_warnings.push(format!(
                "The optical image is not copied and stays at {resolved}"
            ));
            continue;
        }
        if !format.importable() {
            return Err(Error::InvalidConfig(format!(
                "disk format {} is not supported for import: {resolved}",
                format.label()
            )));
        }
        let dest_format = request.dest_format;
        let convert = format.as_disk_format() != Some(dest_format) || format == ImageFormat::Vmdk;
        let dest_name = volume_file_name_for(&format!("{name}-disk{}", index + 1), dest_format);
        let dest_path = if request.copy_disks {
            Path::new(&dest_dir).join(&dest_name).display().to_string()
        } else {
            resolved.clone()
        };
        disks.push(ImportDiskReview {
            source_path: resolved,
            source_format: format,
            dest_name,
            dest_path,
            dest_format,
            convert,
            capacity_bytes: capacity,
        });
        if convert {
            extra_warnings.push(format!(
                "{} will be converted from {} to {}",
                source_path,
                format.label(),
                match dest_format {
                    DiskFormat::Raw => "raw",
                    _ => "qcow2",
                }
            ));
        }
    }

    xml = sanitize_import_xml(&xml);
    let macs = extract_macs(&xml);
    let conflicts = detect_conflicts(conn, &name, &uuid, &macs, &disks, request.copy_disks)?;
    if parsed.tpm {
        extra_warnings.push(
            "TPM device configuration is preserved. TPM state and secrets are not imported.".into(),
        );
    }
    if existing_nvram_path(&xml).is_some() {
        extra_warnings.push(
            "Firmware variable files are not imported. A fresh NVRAM file is created when needed."
                .into(),
        );
    }
    if !parsed.host_pci_devices.is_empty() {
        extra_warnings.push(
            "Assigned host PCI devices are not imported. Assign a GPU of this computer in the GPU window."
                .into(),
        );
    }
    let gpu_metadata = if parsed.gpu_mode.is_empty() || parsed.gpu_mode == "permanent-passthrough" {
        "emulated".into()
    } else {
        format!("{} (preserved, not activated)", parsed.gpu_mode)
    };
    Ok(ImportReview {
        source_kind: kind,
        source_path: request.source_path.clone(),
        name,
        uuid,
        firmware: firmware_label(parsed.firmware).into(),
        chipset: match parsed.chipset {
            veyron_core::vm::config::Chipset::Q35 => "Q35".into(),
            veyron_core::vm::config::Chipset::I440fx => "i440FX".into(),
        },
        vcpus: parsed.vcpus.max(1),
        memory_mib: parsed.memory_mib.max(1),
        disks,
        mac_addresses: macs,
        gpu_metadata,
        warnings: extra_warnings,
        conflicts,
        sanitized_xml: xml,
    })
}

fn load_import_source(
    conn: &Connect,
    request: &ImportInspectRequest,
    kind: ImportSourceKind,
) -> Result<(String, Vec<String>, Vec<String>)> {
    let mut warnings = Vec::new();
    match kind {
        ImportSourceKind::DomainXml => {
            let xml = fs::read_to_string(&request.source_path)
                .map_err(|err| Error::InvalidConfig(format!("could not read domain XML: {err}")))?;
            require_domain_xml(&xml)?;
            let parsed = ParsedDomain::parse(&xml);
            Ok((
                xml,
                parsed.disks.iter().map(|disk| disk.path.clone()).collect(),
                warnings,
            ))
        }
        ImportSourceKind::DiskImage => {
            let (format, _) = inspect_format(&request.source_path);
            if !format.importable() {
                return Err(Error::InvalidConfig(format!(
                    "disk format {} is not supported for import",
                    format.label()
                )));
            }
            let name = if request.name.trim().is_empty() {
                Path::new(&request.source_path)
                    .file_stem()
                    .and_then(|value| value.to_str())
                    .unwrap_or("imported-guest")
                    .to_string()
            } else {
                request.name.trim().to_string()
            };
            validate_machine_name(&name)?;
            let mut config = VmConfig::new(fresh_vm_id(), name);
            config.networks = vec![veyron_core::vm::config::NetworkConfig {
                attachment: veyron_core::vm::config::NetworkAttachment::Nat,
                model: veyron_core::vm::config::NetworkModel::Virtio,
                bridge: None,
                mac_address: None,
            }];
            let firmware = resolve_firmware(config.firmware)?;
            let uri = conn.uri().unwrap_or_else(|_| "qemu:///session".into());
            let xml = render_domain_xml(
                &config,
                firmware.as_ref(),
                firmware
                    .as_ref()
                    .map(|_| "/var/lib/veyron/imported_VARS.fd"),
                &request.source_path,
                format.as_disk_format().unwrap_or(DiskFormat::Qcow2),
                None,
                uri.contains("session"),
            );
            warnings.push(
                "No domain XML was supplied, so Veyron created a default Q35/UEFI definition for the disk image.".into(),
            );
            Ok((xml, vec![request.source_path.clone()], warnings))
        }
        ImportSourceKind::Package => {
            let dir = Path::new(&request.source_path);
            let xml_path = find_package_xml(dir)?;
            let xml = fs::read_to_string(&xml_path).map_err(|err| {
                Error::InvalidConfig(format!("could not read package domain XML: {err}"))
            })?;
            require_domain_xml(&xml)?;
            if dir.join("firmware.json").is_file() {
                warnings.push("Package firmware metadata was found and will be reviewed.".into());
            }
            let parsed = ParsedDomain::parse(&xml);
            for disk in &parsed.disks {
                check_package_disk(dir, &disk.path, &mut warnings)?;
            }
            let omitted = fs::read_to_string(dir.join("metadata.json"))
                .ok()
                .and_then(|text| serde_json::from_str::<PackageMetadata>(&text).ok())
                .map(|metadata| metadata.omitted_disks)
                .unwrap_or_default();
            for disk in omitted {
                warnings.push(format!(
                    "Disk {} ({}) was left out when this package was exported.",
                    disk.target, disk.file
                ));
            }
            Ok((
                xml,
                parsed.disks.iter().map(|disk| disk.path.clone()).collect(),
                warnings,
            ))
        }
    }
}

/// Check that a disk named by a package is in the package.
///
/// Packages written before disks could be left out cleanly may name a file of
/// the original host. That works only while the file is still there.
fn check_package_disk(dir: &Path, disk: &str, warnings: &mut Vec<String>) -> Result<()> {
    if disk.is_empty() || disk == "unspecified" {
        return Ok(());
    }
    if Path::new(disk).is_absolute() {
        if Path::new(disk).exists() {
            warnings.push(format!(
                "The package does not contain {disk}. It is read from its original place on this computer."
            ));
            return Ok(());
        }
        return Err(Error::NotFound(format!(
            "the package is incomplete: it refers to {disk}, which is neither in the package nor on this computer"
        )));
    }
    let inside = match (dir.canonicalize(), dir.join(disk).canonicalize()) {
        (Ok(root), Ok(path)) => path.starts_with(root),
        // A missing file is reported when the disks are reviewed.
        _ => !Path::new(disk)
            .components()
            .any(|part| part == std::path::Component::ParentDir),
    };
    if inside {
        Ok(())
    } else {
        Err(Error::InvalidConfig(format!(
            "the package refers to {disk}, which is outside of the package"
        )))
    }
}

/// Empty the drive that holds `path`.
fn eject(xml: &str, path: &str) -> Result<String> {
    map_disks(xml, |block| {
        Ok(Some(match open_tag(block, "<source") {
            Some(source) if disk_file(block).as_deref() == Some(path) => {
                without_source(block, source)
            }
            _ => block.to_string(),
        }))
    })
}

fn detect_conflicts(
    conn: &Connect,
    name: &str,
    uuid: &str,
    macs: &[String],
    disks: &[ImportDiskReview],
    copy_disks: bool,
) -> Result<Vec<ImportConflict>> {
    let mut conflicts = Vec::new();
    if conn.lookup_domain_by_name(name).is_ok() {
        conflicts.push(ImportConflict {
            kind: "name".into(),
            value: name.to_string(),
            existing: name.to_string(),
        });
    }
    if !uuid.is_empty() && conn.lookup_domain_by_uuid_string(uuid).is_ok() {
        conflicts.push(ImportConflict {
            kind: "uuid".into(),
            value: uuid.to_string(),
            existing: uuid.to_string(),
        });
    }
    let used_macs = existing_macs(conn)?;
    for mac in macs {
        if used_macs.contains(&mac.to_ascii_lowercase()) {
            conflicts.push(ImportConflict {
                kind: "mac".into(),
                value: mac.clone(),
                existing: "another virtual machine".into(),
            });
        }
    }
    for disk in disks {
        let path = if copy_disks {
            disk.dest_path.as_str()
        } else {
            disk.source_path.as_str()
        };
        if Path::new(path).exists() && copy_disks {
            conflicts.push(ImportConflict {
                kind: "disk".into(),
                value: path.to_string(),
                existing: "an existing file".into(),
            });
        }
        if let Some((owner, _)) = volume_used_by_any_domain(conn, path)? {
            conflicts.push(ImportConflict {
                kind: "disk".into(),
                value: path.to_string(),
                existing: owner,
            });
        }
    }
    Ok(conflicts)
}

fn copy_or_convert_disk(
    conn: &Connect,
    request: &ImportInspectRequest,
    disk: &ImportDiskReview,
    control: &dyn OperationControl,
    rollback: &mut Rollback,
) -> Result<String> {
    validate_new_file(&disk.dest_path)?;
    if !Path::new(&disk.source_path).is_file() {
        return Err(Error::NotFound(format!(
            "imported disk was not found: {}",
            disk.source_path
        )));
    }
    if !request.pool.trim().is_empty() {
        let uri = conn
            .uri()
            .map_err(|err| map_virt_error(err, "read connection URI"))?;
        let pool = resolve_pool_by_name(conn, &uri, request.pool.trim())?;
        activate_storage_pool(&pool)?;
        refresh_storage_pool(&pool)?;
        if pool.lookup_storage_vol_by_name(&disk.dest_name).is_ok() {
            return Err(Error::AlreadyExists(format!(
                "storage volume {} already exists",
                disk.dest_name
            )));
        }
    } else if let Some(parent) = Path::new(&disk.dest_path).parent() {
        fs::create_dir_all(parent).map_err(|err| {
            Error::InvalidConfig(format!("could not create destination directory: {err}"))
        })?;
    }

    // Registered first, so a copy that stops halfway is removed as well.
    rollback.files.push(CreatedFile {
        path: disk.dest_path.clone(),
        pool: if request.pool.trim().is_empty() {
            None
        } else {
            Some(request.pool.trim().to_string())
        },
        volume: if request.pool.trim().is_empty() {
            None
        } else {
            Some(disk.dest_name.clone())
        },
    });
    copy_image(
        &disk.source_path,
        None,
        &disk.dest_path,
        disk.convert.then_some(disk.dest_format),
        control,
    )?;
    if !request.pool.trim().is_empty() {
        if let Ok(pool) = conn.lookup_storage_pool_by_name(request.pool.trim()) {
            let _ = refresh_storage_pool(&pool);
        }
    }
    Ok(disk.dest_path.clone())
}

fn destination_directory(conn: &Connect, request: &ImportInspectRequest) -> Result<String> {
    if !request.destination_dir.trim().is_empty() {
        return Ok(request.destination_dir.trim().to_string());
    }
    if !request.pool.trim().is_empty() {
        return storage_pool_path(conn, &request.pool);
    }
    Ok(String::new())
}

fn prepare_import_firmware(
    xml: &str,
    first_disk: Option<&str>,
    rollback: &mut Rollback,
) -> Result<String> {
    let parsed = ParsedDomain::parse(xml);
    if matches!(parsed.firmware, FirmwareKind::Bios) {
        return Ok(strip_nvram(xml));
    }
    let Some(disk_path) = first_disk else {
        return Ok(xml.to_string());
    };
    let firmware = resolve_firmware(parsed.firmware)?;
    let Some(files) = firmware else {
        return Ok(xml.to_string());
    };
    let destination = nvram_path_for(disk_path);
    if Path::new(&destination).exists() {
        return Err(Error::AlreadyExists(format!(
            "firmware variable file {destination} already exists"
        )));
    }
    if let Some(parent) = Path::new(&destination).parent() {
        fs::create_dir_all(parent).map_err(|err| {
            Error::Hypervisor(format!("could not prepare firmware directory: {err}"))
        })?;
    }
    fs::copy(&files.vars_template, &destination).map_err(|err| {
        Error::Hypervisor(format!("could not create firmware variable file: {err}"))
    })?;
    rollback.files.push(CreatedFile {
        path: destination.clone(),
        pool: None,
        volume: None,
    });
    Ok(rewrite_nvram(
        xml,
        &files.vars_template.display().to_string(),
        &destination,
    ))
}

fn inspect_format(path: &str) -> (ImageFormat, u64) {
    if path.is_empty() || !Path::new(path).is_file() {
        return (ImageFormat::Unknown, 0);
    }
    if let Ok(output) = Command::new("qemu-img")
        .args(["info", "--force-share", path])
        .output()
    {
        if output.status.success() {
            let text = String::from_utf8_lossy(&output.stdout);
            let format = if text.contains("file format: qcow2") {
                ImageFormat::Qcow2
            } else if text.contains("file format: vmdk") {
                ImageFormat::Vmdk
            } else if text.contains("file format: raw") {
                if path.ends_with(".iso") {
                    ImageFormat::Iso
                } else {
                    ImageFormat::Raw
                }
            } else {
                ImageFormat::Unknown
            };
            let capacity = parse_virtual_size(&text).unwrap_or(0);
            return (format, capacity);
        }
    }
    let format = if path.ends_with(".qcow2") {
        ImageFormat::Qcow2
    } else if path.ends_with(".vmdk") {
        ImageFormat::Vmdk
    } else if path.ends_with(".iso") {
        ImageFormat::Iso
    } else if path.ends_with(".img") || path.ends_with(".raw") {
        ImageFormat::Raw
    } else {
        ImageFormat::Unknown
    };
    let capacity = fs::metadata(path).map(|meta| meta.len()).unwrap_or(0);
    (format, capacity)
}

/// Copy a disk image, converting it when `convert` names a format.
///
/// An image with a backing file is flattened, because the copy has to work
/// without it. The copy stops when `control` is cancelled, and an incomplete
/// file is removed.
///
/// `source_format` is the format the definition names, when there is one.
fn copy_image(
    source: &str,
    source_format: Option<&str>,
    dest: &str,
    convert: Option<DiskFormat>,
    control: &dyn OperationControl,
) -> Result<()> {
    validate_new_file(dest)?;
    let convert = convert.or_else(|| {
        (source_format != Some("raw") && has_backing_file(source)).then_some(DiskFormat::Qcow2)
    });
    let mut command = match convert {
        Some(format) => {
            let mut command = Command::new("qemu-img");
            command.arg("convert");
            if let Some(source_format) = source_format {
                command.args(["-f", source_format]);
            }
            command.args(["-O", driver_type(format), source, dest]);
            command
        }
        None => {
            let mut command = Command::new("cp");
            command.args(["--reflink=auto", "--sparse=auto", "--", source, dest]);
            command
        }
    };
    let result = run_cancellable(&mut command, &|| control.cancelled());
    if result.is_err() {
        let _ = fs::remove_file(dest);
    }
    result.map_err(|error| match error {
        Error::Hypervisor(detail) => {
            Error::Hypervisor(format!("could not copy disk {source}: {detail}"))
        }
        other => other,
    })
}

/// Whether an image needs another file, as a backing file or external data.
fn has_backing_file(path: &str) -> bool {
    Command::new("qemu-img")
        .args(["info", "--force-share", path])
        .env("LC_ALL", "C")
        .output()
        .is_ok_and(|output| {
            String::from_utf8_lossy(&output.stdout).lines().any(|line| {
                line.starts_with("backing file: ") || line.trim().starts_with("data file: ")
            })
        })
}

/// Run a copy tool to the end, or stop it as soon as `cancelled` says so.
pub(crate) fn run_cancellable(command: &mut Command, cancelled: &dyn Fn() -> bool) -> Result<()> {
    let failed = |err: std::io::Error| Error::Hypervisor(err.to_string());
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(failed)?;
    let status = loop {
        if cancelled() {
            let _ = child.kill();
            let _ = child.wait();
            return Err(Error::Interrupted("the disk copy was cancelled".into()));
        }
        if let Some(status) = child.try_wait().map_err(failed)? {
            break status;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    };
    if status.success() {
        return Ok(());
    }
    let mut detail = String::new();
    if let Some(mut stderr) = child.stderr.take() {
        let _ = stderr.read_to_string(&mut detail);
    }
    Err(Error::Hypervisor(detail.trim().to_string()))
}

fn sanitize_export_xml(xml: &str, nvram_placeholder: Option<&str>) -> String {
    let mut updated = strip_passwords(xml);
    updated = strip_tpm_state(&updated);
    if let Some(placeholder) = nvram_placeholder {
        if existing_nvram_path(&updated).is_some() {
            updated = rewrite_nvram_path_only(&updated, placeholder);
        }
    } else {
        updated = strip_nvram(&updated);
    }
    updated
}

fn sanitize_import_xml(xml: &str) -> String {
    // PCI addresses name other hardware on another computer.
    crate::gpu_xml::without_host_pci(&strip_tpm_state(&strip_passwords(xml)))
}

fn strip_passwords(xml: &str) -> String {
    let mut updated = xml.to_string();
    for attr in ["passwd", "password"] {
        updated = strip_attr(&updated, attr);
    }
    updated
}

fn strip_attr(xml: &str, attr: &str) -> String {
    let mut updated = xml.to_string();
    for quote in ['\'', '"'] {
        let key = format!("{attr}={quote}");
        while let Some(start) = updated.find(&key) {
            let rest = &updated[start + key.len()..];
            if let Some(end) = rest.find(quote) {
                let remove_end = start + key.len() + end + 1;
                let mut next = String::new();
                next.push_str(updated[..start].trim_end());
                next.push_str(&updated[remove_end..]);
                updated = next;
            } else {
                break;
            }
        }
    }
    updated
}

fn strip_tpm_state(xml: &str) -> String {
    let mut updated = xml.to_string();
    for needle in ["source path=", "source dir="] {
        if updated.contains("<tpm") {
            let _ = needle;
        }
    }
    updated = remove_elements(&updated, "encryption");
    updated
}

fn strip_nvram(xml: &str) -> String {
    remove_elements(xml, "nvram")
}

fn rewrite_nvram(xml: &str, template: &str, path: &str) -> String {
    let stripped = strip_nvram(xml);
    if let Some(os_end) = stripped.find("</os>") {
        let insertion = format!(
            "    <nvram template='{}'>{}</nvram>\n  ",
            escape(template),
            escape(path)
        );
        let mut updated = String::new();
        updated.push_str(&stripped[..os_end]);
        updated.push_str(&insertion);
        updated.push_str(&stripped[os_end..]);
        updated
    } else {
        stripped
    }
}

fn rewrite_nvram_path_only(xml: &str, placeholder: &str) -> String {
    if let Some(current) = existing_nvram_path(xml) {
        xml.replacen(&current, placeholder, 1)
    } else {
        xml.to_string()
    }
}

fn remove_elements(xml: &str, tag: &str) -> String {
    let mut updated = xml.to_string();
    let open = format!("<{tag}");
    let close = format!("</{tag}>");
    while let Some(start) = updated.find(&open) {
        let rest = &updated[start..];
        let end = if let Some(self_close) = rest.find("/>") {
            let close_at = rest.find(&close).unwrap_or(usize::MAX);
            if self_close < close_at {
                start + self_close + 2
            } else if close_at != usize::MAX {
                start + close_at + close.len()
            } else {
                break;
            }
        } else if let Some(close_at) = rest.find(&close) {
            start + close_at + close.len()
        } else {
            break;
        };
        updated.replace_range(start..end, "");
    }
    updated
}

fn firmware_metadata(xml: &str, parsed: &ParsedDomain) -> FirmwareMetadata {
    let loader = first_loader(xml).unwrap_or_default();
    let template = nvram_template(xml).unwrap_or_default();
    FirmwareMetadata {
        firmware: firmware_label(parsed.firmware).into(),
        chipset: match parsed.chipset {
            veyron_core::vm::config::Chipset::Q35 => "q35".into(),
            veyron_core::vm::config::Chipset::I440fx => "i440fx".into(),
        },
        loader,
        nvram_template: template,
        nvram_exported: false,
        note: "NVRAM contents, TPM state, and credentials are omitted from export packages.".into(),
    }
}

fn package_metadata(
    parsed: &ParsedDomain,
    xml: &str,
    disks: &[PackageDisk],
    omitted: &[OmittedDisk],
) -> PackageMetadata {
    PackageMetadata {
        name: parsed.name.clone(),
        uuid: parsed.uuid.clone(),
        firmware: firmware_label(parsed.firmware).into(),
        chipset: match parsed.chipset {
            veyron_core::vm::config::Chipset::Q35 => "q35".into(),
            veyron_core::vm::config::Chipset::I440fx => "i440fx".into(),
        },
        vcpus: parsed.vcpus,
        memory_mib: parsed.memory_mib,
        disks: disks.to_vec(),
        omitted_disks: omitted.to_vec(),
        gpu_metadata: if xml.contains("veyron:assignment") || !parsed.gpu_mode.is_empty() {
            parsed.gpu_mode.clone()
        } else {
            "emulated".into()
        },
    }
}

fn write_new_file(path: &Path, contents: &str, rollback: &mut Rollback) -> Result<()> {
    validate_new_file(&path.display().to_string())?;
    fs::write(path, contents).map_err(|err| {
        Error::InvalidConfig(format!("could not write {}: {err}", path.display()))
    })?;
    rollback.files.push(CreatedFile {
        path: path.display().to_string(),
        pool: None,
        volume: None,
    });
    Ok(())
}

/// The package a definition belongs to. A file dialog can pick only the
/// `domain.xml` of a package, not its folder.
fn package_of_definition(path: &str) -> Option<String> {
    let path = Path::new(path);
    let dir = path.parent()?;
    (path.is_file()
        && path.file_name()? == "domain.xml"
        && dir.join("metadata.json").is_file()
        && dir.join("disks").is_dir())
    .then(|| dir.display().to_string())
}

fn find_package_xml(dir: &Path) -> Result<PathBuf> {
    let preferred = dir.join("domain.xml");
    if preferred.is_file() {
        return Ok(preferred);
    }
    let entries = fs::read_dir(dir)
        .map_err(|err| Error::InvalidConfig(format!("could not read export package: {err}")))?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|value| value.to_str()) == Some("xml") {
            return Ok(path);
        }
    }
    Err(Error::InvalidConfig(
        "export package does not contain a domain XML definition".into(),
    ))
}

fn resolve_disk_path(source: &str, disk: &str) -> String {
    let path = Path::new(disk);
    if path.is_absolute() {
        return disk.to_string();
    }
    let base = Path::new(source);
    let root = if base.is_dir() {
        base
    } else {
        base.parent().unwrap_or(base)
    };
    root.join(disk).display().to_string()
}

fn require_domain_xml(xml: &str) -> Result<()> {
    if !xml.contains("<domain") {
        return Err(Error::InvalidConfig(
            "the selected file is not a libvirt domain definition".into(),
        ));
    }
    Ok(())
}

fn disk_file_name(source: &str, format: DiskFormat, index: usize) -> String {
    let stem = Path::new(source)
        .file_stem()
        .and_then(|value| value.to_str())
        .unwrap_or("disk");
    match format {
        DiskFormat::Raw => format!("{stem}-{index}.img"),
        DiskFormat::Iso => format!("{stem}-{index}.iso"),
        DiskFormat::Qcow2 => format!("{stem}-{index}.qcow2"),
    }
}

fn nvram_path_for(disk_path: &str) -> String {
    let path = Path::new(disk_path);
    let stem = path
        .file_stem()
        .and_then(|value| value.to_str())
        .unwrap_or("guest");
    path.with_file_name(format!("{stem}_VARS.fd"))
        .display()
        .to_string()
}

fn firmware_label(kind: FirmwareKind) -> &'static str {
    match kind {
        FirmwareKind::Bios => "BIOS",
        FirmwareKind::Uefi => "UEFI",
        FirmwareKind::UefiSecureBoot => "UEFI with Secure Boot",
    }
}

fn parse_virtual_size(text: &str) -> Option<u64> {
    for line in text.lines() {
        if !line.to_ascii_lowercase().contains("virtual size") {
            continue;
        }
        if let Some(start) = line.find('(') {
            if let Some(end) = line[start + 1..].find(" bytes") {
                return line[start + 1..start + 1 + end].trim().parse().ok();
            }
        }
    }
    None
}

/// Point the disk that uses `source` at `target`, stored in `format`.
///
/// The driver type must follow the file. A guest that is told a qcow2 file is
/// raw sees the image headers as its disk and overwrites them.
fn replace_disk_path(xml: &str, source: &str, target: &str, format: &str) -> Result<String> {
    let mut found = false;
    let updated = map_disks(xml, |block| {
        if disk_file(block).as_deref() != Some(source) {
            return Ok(Some(block.to_string()));
        }
        found = true;
        Ok(Some(rewrite_disk_block(block, target, format)))
    })?;
    if found {
        Ok(updated)
    } else {
        Err(Error::InvalidConfig(format!(
            "domain XML is missing disk path {source}"
        )))
    }
}

fn open_tag(block: &str, tag: &str) -> Option<std::ops::Range<usize>> {
    let start = block.find(tag)?;
    let end = start + block[start..].find('>')? + 1;
    Some(start..end)
}

fn disk_file(block: &str) -> Option<String> {
    attr_value(&block[open_tag(block, "<source ")?], "file").map(|path| {
        path.replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&apos;", "'")
            .replace("&quot;", "\"")
            .replace("&amp;", "&")
    })
}

fn rewrite_disk_block(block: &str, target: &str, format: &str) -> String {
    // A copied disk stands alone, so recorded backing files no longer apply.
    let mut updated = remove_elements(block, "backingStore");
    if let Some(range) = open_tag(&updated, "<source ") {
        let tag = strip_attr(&updated[range.clone()], "file");
        let tag = tag.replacen("<source", &format!("<source file='{}'", escape(target)), 1);
        updated.replace_range(range, &tag);
    }
    if let Some(range) = open_tag(&updated, "<driver ") {
        let tag = strip_attr(&updated[range.clone()], "type");
        let tag = tag.replacen("<driver", &format!("<driver type='{format}'"), 1);
        updated.replace_range(range, &tag);
    } else if let Some(range) = open_tag(&updated, "<source ") {
        updated.insert_str(
            range.start,
            &format!("<driver name='qemu' type='{format}'/>"),
        );
    }
    updated
}

/// Make paths relative to the import source absolute.
fn resolve_disk_references(
    xml: &str,
    source: &str,
    disks: &[String],
) -> Result<(String, Vec<String>)> {
    let mut xml = xml.to_string();
    let mut resolved = Vec::new();
    for disk in disks {
        let path = resolve_disk_path(source, disk);
        if !disk.is_empty() && disk != "unspecified" && path != *disk {
            let single = format!("file='{}'", escape(disk));
            let double = format!("file=\"{}\"", escape(disk));
            let target = format!("file='{}'", escape(&path));
            xml = xml.replace(&single, &target).replace(&double, &target);
            resolved.push(path);
        } else {
            resolved.push(disk.clone());
        }
    }
    Ok((xml, resolved))
}

fn driver_type(format: DiskFormat) -> &'static str {
    match format {
        DiskFormat::Qcow2 => "qcow2",
        DiskFormat::Raw | DiskFormat::Iso => "raw",
    }
}

fn replace_first_child(xml: &str, tag: &str, value: &str) -> String {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    if let Some(start) = xml.find(&open) {
        if let Some(end) = xml[start..].find(&close) {
            let end = start + end + close.len();
            let replacement = format!("<{tag}>{}</{tag}>", escape(value));
            let mut updated = String::new();
            updated.push_str(&xml[..start]);
            updated.push_str(&replacement);
            updated.push_str(&xml[end..]);
            return updated;
        }
    }
    xml.to_string()
}

fn extract_macs(xml: &str) -> Vec<String> {
    let mut macs = Vec::new();
    let mut rest = xml;
    while let Some(start) = rest.find("<mac ") {
        let block = &rest[start..];
        if let Some(end) = block.find('>') {
            let open = &block[..end];
            if let Some(mac) = attr_value(open, "address") {
                macs.push(mac.to_ascii_lowercase());
            }
            rest = &block[end + 1..];
        } else {
            break;
        }
    }
    macs
}

fn replace_macs(xml: &str, macs: &[String]) -> String {
    let mut updated = xml.to_string();
    let mut index = 0;
    while let Some(start) = updated.find("<mac ") {
        if index >= macs.len() {
            break;
        }
        let rest = &updated[start..];
        let Some(end) = rest.find('>') else {
            break;
        };
        let block = &rest[..=end];
        let replacement = format!("<mac address='{}'/>", macs[index]);
        updated = updated.replacen(block, &replacement, 1);
        index += 1;
    }
    updated
}

fn existing_macs(conn: &Connect) -> Result<HashSet<String>> {
    let domains = conn
        .list_all_domains(LIST_FLAGS)
        .map_err(|err| map_virt_error(err, "list domains for MAC conflict detection"))?;
    let mut used = HashSet::new();
    for domain in domains {
        let xml = inactive_xml(&domain).unwrap_or_default();
        for mac in extract_macs(&xml) {
            used.insert(mac);
        }
    }
    Ok(used)
}

fn allocate_macs(conn: &Connect, count: usize) -> Result<Vec<String>> {
    let mut used = existing_macs(conn)?;
    let mut macs = Vec::new();
    for _ in 0..count.max(1) {
        let mac = fresh_mac(&used)?;
        used.insert(mac.clone());
        macs.push(mac);
    }
    Ok(macs)
}

fn fresh_mac(used: &HashSet<String>) -> Result<String> {
    for _ in 0..64 {
        let id = fresh_vm_id();
        let hex: String = id
            .as_str()
            .chars()
            .filter(|ch| ch.is_ascii_hexdigit())
            .collect();
        if hex.len() < 6 {
            continue;
        }
        let mac =
            format!("52:54:00:{}:{}:{}", &hex[0..2], &hex[2..4], &hex[4..6]).to_ascii_lowercase();
        if !used.contains(&mac) {
            return Ok(mac);
        }
    }
    Err(Error::Hypervisor(
        "could not allocate a unique MAC address for the imported virtual machine".into(),
    ))
}

fn unique_uuid(conn: &Connect) -> Result<String> {
    for _ in 0..16 {
        let id = fresh_vm_id();
        if conn.lookup_domain_by_uuid_string(id.as_str()).is_err() {
            return Ok(id.as_str().to_string());
        }
    }
    Err(Error::Hypervisor(
        "could not allocate a unique UUID for the imported virtual machine".into(),
    ))
}

fn first_loader(xml: &str) -> Option<String> {
    let start = xml.find("<loader")?;
    let block = &xml[start..];
    let open_end = block.find('>')?;
    let rest = &block[open_end + 1..];
    let end = rest.find("</loader>")?;
    Some(rest[..end].trim().to_string())
}

fn nvram_template(xml: &str) -> Option<String> {
    let start = xml.find("<nvram")?;
    let block = &xml[start..];
    let open_end = block.find('>')?;
    attr_value(&block[..open_end], "template")
}

fn attr_value(open: &str, attr: &str) -> Option<String> {
    for quote in ['"', '\''] {
        let key = format!("{attr}={quote}");
        if let Some(start) = open.find(&key) {
            let rest = &open[start + key.len()..];
            if let Some(end) = rest.find(quote) {
                return Some(rest[..end].to_string());
            }
        }
    }
    None
}

fn lookup_domain(conn: &Connect, id: &VmId) -> Result<Domain> {
    conn.lookup_domain_by_uuid_string(id.as_str())
        .or_else(|_| conn.lookup_domain_by_name(id.as_str()))
        .map_err(|err| map_virt_error(err, &format!("lookup {}", id.as_str())))
}

fn inactive_xml(domain: &Domain) -> Result<String> {
    domain
        .xml_desc(sys::VIR_DOMAIN_XML_INACTIVE)
        .or_else(|_| domain.xml_desc(0))
        .map_err(|err| map_virt_error(err, "read inactive domain XML"))
}

fn summary_from_domain(domain: &Domain) -> Result<VmSummary> {
    let name = domain
        .name()
        .map_err(|err| map_virt_error(err, "read domain name"))?;
    let uuid = domain
        .uuid_string()
        .map_err(|err| map_virt_error(err, "read domain UUID"))?;
    let managed_save = domain.has_managed_save(0).unwrap_or(false);
    let state = if let Ok((raw, _)) = domain.state() {
        map_domain_state(raw, managed_save)
    } else {
        let info = domain
            .info()
            .map_err(|err| map_virt_error(err, "read domain state"))?;
        map_domain_state(info.state, managed_save)
    };
    Ok(VmSummary {
        id: VmId::new(uuid),
        name,
        state,
    })
}

fn report(control: &dyn OperationControl, stage: &str, message: &str, percent: u8) {
    control.report(OperationProgress {
        stage: stage.into(),
        message: message.into(),
        percent,
        finished: percent >= 100,
        error: None,
    });
}

fn check_cancelled(control: &dyn OperationControl, message: &str) -> Result<()> {
    if control.cancelled() {
        Err(Error::Interrupted(message.into()))
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use veyron_core::portability::{CancelAfter, NoopControl};

    fn temp_dir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "veyron-portability-{}-{}",
            std::process::id(),
            uuid_like()
        ));
        let _ = fs::create_dir_all(&dir);
        dir
    }

    fn uuid_like() -> String {
        format!(
            "{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        )
    }

    fn qemu_available() -> bool {
        Command::new("qemu-img")
            .arg("--version")
            .output()
            .map(|output| output.status.success())
            .unwrap_or(false)
    }

    #[test]
    fn qemu_img_detects_qcow2_raw_and_vmdk() {
        if !qemu_available() {
            return;
        }
        let dir = temp_dir();
        let qcow2 = dir.join("disk.qcow2");
        let raw = dir.join("disk.img");
        let vmdk = dir.join("disk.vmdk");
        assert!(Command::new("qemu-img")
            .args(["create", "-f", "qcow2", qcow2.to_str().unwrap(), "1M"])
            .status()
            .unwrap()
            .success());
        assert!(Command::new("qemu-img")
            .args(["create", "-f", "raw", raw.to_str().unwrap(), "1M"])
            .status()
            .unwrap()
            .success());
        assert!(Command::new("qemu-img")
            .args(["create", "-f", "vmdk", vmdk.to_str().unwrap(), "1M"])
            .status()
            .unwrap()
            .success());
        assert_eq!(
            inspect_format(qcow2.to_str().unwrap()).0,
            ImageFormat::Qcow2
        );
        assert_eq!(inspect_format(raw.to_str().unwrap()).0, ImageFormat::Raw);
        assert_eq!(inspect_format(vmdk.to_str().unwrap()).0, ImageFormat::Vmdk);
        let converted = dir.join("from-vmdk.qcow2");
        convert_disk_image(
            vmdk.to_str().unwrap(),
            converted.to_str().unwrap(),
            DiskFormat::Qcow2,
        )
        .unwrap();
        assert_eq!(
            inspect_format(converted.to_str().unwrap()).0,
            ImageFormat::Qcow2
        );
        let exists = convert_disk_image(
            vmdk.to_str().unwrap(),
            converted.to_str().unwrap(),
            DiskFormat::Qcow2,
        );
        assert!(matches!(exists, Err(Error::AlreadyExists(_))));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn export_sanitizes_secrets_nvram_and_preserves_gpu_metadata() {
        let xml = r#"
<domain type='kvm'>
  <name>guest</name>
  <uuid>11111111-1111-1111-1111-111111111111</uuid>
  <metadata>
    <veyron:assignment>
      <gpu mode='permanent-passthrough' adapter='virtio' binding='deferred'>
        <device>0000:02:00.0</device>
      </gpu>
    </veyron:assignment>
  </metadata>
  <os>
    <loader>/usr/share/OVMF/OVMF_CODE.fd</loader>
    <nvram template='/usr/share/OVMF/OVMF_VARS.fd'>/tmp/guest_VARS.fd</nvram>
  </os>
  <devices>
    <graphics type='spice' passwd='secret-password'/>
    <tpm model='tpm-crb'><backend type='emulator' version='2.0'/></tpm>
  </devices>
</domain>
"#;
        let sanitized = sanitize_export_xml(xml, Some("nvram/vars.fd"));
        assert!(!sanitized.contains("secret-password"));
        assert!(!sanitized.contains("/tmp/guest_VARS.fd"));
        assert!(sanitized.contains("nvram/vars.fd"));
        assert!(sanitized.contains("permanent-passthrough"));
        assert!(sanitized.contains("0000:02:00.0"));
        assert!(sanitized.contains("<tpm"));
    }

    #[test]
    fn destination_conflicts_are_detected_for_new_files() {
        let dir = temp_dir();
        let existing = dir.join("taken.qcow2");
        fs::write(&existing, b"disk").unwrap();
        assert!(validate_new_file(existing.to_str().unwrap()).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn interrupted_package_cleanup_removes_only_created_files() {
        let dir = temp_dir();
        let package = dir.join("guest-export");
        fs::create_dir_all(package.join("disks")).unwrap();
        fs::write(package.join("domain.xml"), "<domain/>").unwrap();
        let source = dir.join("source.qcow2");
        fs::write(&source, b"source").unwrap();
        let mut rollback = Rollback::new();
        rollback.package_dir = Some(package.clone());
        rollback.rollback(None);
        assert!(!package.exists());
        assert!(source.exists());
        let _ = fs::remove_dir_all(&dir);
        let _ = CancelAfter::new(0);
        let _ = NoopControl;
        let _ = ExportDiskChoice {
            path: source.display().to_string(),
            include: true,
        };
    }

    /// Disposable powered-off domain, removed again when the test ends.
    struct TestDomain {
        conn: Connect,
        names: Vec<String>,
        dir: PathBuf,
        _turn: std::sync::MutexGuard<'static, ()>,
    }

    impl Drop for TestDomain {
        fn drop(&mut self) {
            for name in &self.names {
                if let Ok(domain) = self.conn.lookup_domain_by_name(name) {
                    let _ = domain.undefine_flags(sys::VIR_DOMAIN_UNDEFINE_NVRAM);
                }
            }
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    impl TestDomain {
        /// A guest with a raw disk, a qcow2 overlay on a backing file, and an ISO.
        fn define(label: &str) -> Option<Self> {
            if std::env::var("VEYRON_SKIP_LIBVIRT").ok().as_deref() == Some("1")
                || !qemu_available()
            {
                return None;
            }
            let turn = crate::libvirt::session_test_turn();
            let conn = Connect::open(Some("qemu:///session")).ok()?;
            let dir = temp_dir();
            let name = format!("veyron-{label}-{}", std::process::id());
            let at = |file: &str| dir.join(file).display().to_string();
            fs::write(dir.join("data.raw"), vec![0x5a; 2 << 20]).unwrap();
            fs::write(dir.join("media.iso"), vec![0x17; 1 << 20]).unwrap();
            for args in [
                vec!["create", "-q", "-f", "qcow2", &at("base.qcow2"), "4M"],
                vec![
                    "create",
                    "-q",
                    "-f",
                    "qcow2",
                    "-F",
                    "qcow2",
                    "-b",
                    &at("base.qcow2"),
                    &at("system.qcow2"),
                ],
            ] {
                assert!(Command::new("qemu-img")
                    .args(args)
                    .status()
                    .unwrap()
                    .success());
            }
            let xml = format!(
                "<domain type='kvm'><name>{name}</name><memory unit='MiB'>64</memory><vcpu>1</vcpu>\
                 <os><type arch='x86_64' machine='q35'>hvm</type></os><devices>\
                 <disk type='file' device='disk'><driver name='qemu' type='qcow2'/><source file='{}'/><target dev='vda' bus='virtio'/></disk>\
                 <disk type='file' device='disk'><driver name='qemu' type='raw'/><source file='{}'/><target dev='vdb' bus='virtio'/></disk>\
                 <disk type='file' device='cdrom'><driver name='qemu' type='raw'/><source file='{}'/><target dev='sda' bus='sata'/><readonly/></disk>\
                 <interface type='user'><model type='virtio'/></interface></devices></domain>",
                at("system.qcow2"),
                at("data.raw"),
                at("media.iso"),
            );
            conn.define_domain_xml(&xml).expect("define test domain");
            Some(Self {
                conn,
                names: vec![name],
                dir,
                _turn: turn,
            })
        }

        fn export(&self, convert: Option<DiskFormat>) -> ExportRequest {
            let domain = self.conn.lookup_domain_by_name(&self.names[0]).unwrap();
            ExportRequest {
                vm_id: VmId::new(domain.uuid_string().unwrap()),
                destination: self.dir.join("out").display().to_string(),
                kind: ExportKind::Complete,
                disks: ["system.qcow2", "data.raw", "media.iso"]
                    .iter()
                    .map(|file| ExportDiskChoice {
                        path: self.dir.join(file).display().to_string(),
                        include: true,
                    })
                    .collect(),
                convert_format: convert,
                confirmed: true,
            }
        }

        fn import(
            &self,
            source: &str,
            format: DiskFormat,
        ) -> veyron_core::portability::ImportRequest {
            let target = self.dir.join("in");
            fs::create_dir_all(&target).unwrap();
            veyron_core::portability::ImportRequest {
                inspect: ImportInspectRequest {
                    source_path: source.into(),
                    name: format!("{}-copy", self.names[0]),
                    pool: String::new(),
                    destination_dir: target.display().to_string(),
                    dest_format: format,
                    copy_disks: true,
                    generate_new_identity: true,
                },
                confirmed: true,
            }
        }

        /// Every disk must name an existing file in the format it really has.
        fn assert_disks_match_definition(&self, name: &str) -> Vec<String> {
            let domain = self.conn.lookup_domain_by_name(name).unwrap();
            let xml = inactive_xml(&domain).unwrap();
            let mut paths = Vec::new();
            for block in xml.split("<disk ").skip(1) {
                let block = block.split("</disk>").next().unwrap();
                let path = attr_value(&block[block.find("<source").unwrap()..], "file").unwrap();
                let driver = &block[block.find("<driver").unwrap()..];
                let declared = attr_value(&driver[..driver.find('>').unwrap()], "type").unwrap();
                assert!(Path::new(&path).is_file(), "missing {path}");
                let actual = match inspect_format(&path).0 {
                    ImageFormat::Qcow2 => "qcow2",
                    _ => "raw",
                };
                assert_eq!(declared, actual, "{path}");
                paths.push(path);
            }
            paths
        }
    }

    fn identical(left: &Path, right: &str) -> bool {
        Command::new("qemu-img")
            .args(["compare", "-q", left.to_str().unwrap(), right])
            .status()
            .unwrap()
            .success()
    }

    #[test]
    fn session_exported_package_can_be_imported_again() {
        for (convert, dest) in [
            (None, DiskFormat::Qcow2),
            (Some(DiskFormat::Qcow2), DiskFormat::Raw),
            (Some(DiskFormat::Raw), DiskFormat::Qcow2),
        ] {
            let Some(mut guest) = TestDomain::define("phase15-port") else {
                return;
            };
            let package = export_vm(&guest.conn, &guest.export(convert), &NoopControl)
                .expect("export")
                .package_path;
            // Picking the definition inside the package means the package.
            let source = match convert {
                None => package.clone(),
                Some(_) => format!("{package}/domain.xml"),
            };
            let imported = import_vm(&guest.conn, &guest.import(&source, dest), &NoopControl)
                .expect("import the exported package");
            guest.names.push(imported.summary.name.clone());
            // The package must be enough on its own.
            fs::remove_file(guest.dir.join("base.qcow2")).unwrap();
            let paths = guest.assert_disks_match_definition(&imported.summary.name);
            assert_eq!(paths.len(), 3);
            assert!(identical(&guest.dir.join("data.raw"), &paths[1]));
            assert!(Command::new("qemu-img")
                .args(["check", "-q", &paths[0]])
                .output()
                .map(|output| !String::from_utf8_lossy(&output.stderr).contains("base.qcow2"))
                .unwrap());
            assert_eq!(
                fs::read(&paths[2]).unwrap(),
                fs::read(guest.dir.join("media.iso")).unwrap()
            );
        }
    }

    #[test]
    fn session_cancelled_copies_leave_no_files_or_definitions() {
        let Some(guest) = TestDomain::define("phase15-cancel") else {
            return;
        };
        let error = export_vm(&guest.conn, &guest.export(None), &CancelAfter::new(2))
            .expect_err("cancelled export");
        assert!(matches!(error, Error::Interrupted(_)), "{error}");
        assert!(!guest.dir.join("out").exists());

        let package = export_vm(&guest.conn, &guest.export(None), &NoopControl)
            .unwrap()
            .package_path;
        let request = guest.import(&package, DiskFormat::Qcow2);
        let error =
            import_vm(&guest.conn, &request, &CancelAfter::new(2)).expect_err("cancelled import");
        assert!(matches!(error, Error::Interrupted(_)), "{error}");
        assert_eq!(fs::read_dir(guest.dir.join("in")).unwrap().count(), 0);
        assert!(guest
            .conn
            .lookup_domain_by_name(&request.inspect.name)
            .is_err());
    }

    #[test]
    fn session_failed_copy_removes_the_partial_disk() {
        let Some(guest) = TestDomain::define("phase15-partial") else {
            return;
        };
        let package = export_vm(&guest.conn, &guest.export(None), &NoopControl)
            .unwrap()
            .package_path;
        // A damaged second disk fails after the first one was copied.
        let disk = fs::read_dir(Path::new(&package).join("disks"))
            .unwrap()
            .flatten()
            .map(|entry| entry.path())
            .find(|path| path.to_string_lossy().contains("data"))
            .unwrap();
        fs::remove_file(&disk).unwrap();
        fs::create_dir(&disk).unwrap();
        let request = guest.import(&package, DiskFormat::Qcow2);
        assert!(import_vm(&guest.conn, &request, &NoopControl).is_err());
        assert_eq!(fs::read_dir(guest.dir.join("in")).unwrap().count(), 0);
    }

    const TWO_DISKS: &str = "<domain><devices>\
        <disk type='file' device='cdrom'><target dev='sdb' bus='sata'/></disk>\
        <disk type='file' device='disk'><driver name='qemu' type='qcow2'/><source file='/vm/a.qcow2'/><target dev='vda'/></disk>\
        <disk type='block' device='disk'><driver name='qemu' type='raw'/><source dev='/dev/vg/b'><reservations managed='no'/></source><target dev='vdb'/><boot order='1'/></disk>\
        </devices></domain>";

    fn choice(path: &str, include: bool) -> ExportDiskChoice {
        ExportDiskChoice {
            path: path.into(),
            include,
        }
    }

    #[test]
    fn the_boot_disk_follows_the_boot_order() {
        assert_eq!(boot_disk_target(TWO_DISKS).as_deref(), Some("vdb"));
        let unordered = TWO_DISKS.replace("<boot order='1'/>", "");
        assert_eq!(boot_disk_target(&unordered).as_deref(), Some("vda"));
    }

    #[test]
    fn exports_that_cannot_be_self_contained_are_refused() {
        let message = |xml: &str, choices: &[ExportDiskChoice]| {
            plan_export(xml, choices).expect_err("refused").to_string()
        };
        let boot = message(
            TWO_DISKS,
            &[choice("/vm/a.qcow2", true), choice("/dev/vg/b", false)],
        );
        assert!(boot.contains("boots from"), "{boot}");
        let block = message(
            TWO_DISKS,
            &[choice("/vm/a.qcow2", false), choice("/dev/vg/b", true)],
        );
        assert!(block.contains("not stored in a file"), "{block}");
        let unknown = message(TWO_DISKS, &[choice("/dev/vg/b", true)]);
        assert!(unknown.contains("vda"), "{unknown}");
        let encrypted = TWO_DISKS.replace(
            "<target dev='vda'/>",
            "<encryption format='luks'/><target dev='vda'/>",
        );
        let encrypted = message(
            &encrypted.replace("<boot order='1'/>", ""),
            &[choice("/vm/a.qcow2", true), choice("/dev/vg/b", false)],
        );
        assert!(encrypted.contains("encrypted"), "{encrypted}");
    }

    #[test]
    fn a_package_must_not_name_files_outside_of_it() {
        let dir = temp_dir();
        fs::create_dir_all(dir.join("package/disks")).unwrap();
        fs::write(dir.join("package/disks/a.img"), b"a").unwrap();
        fs::write(dir.join("outside.img"), b"b").unwrap();
        let package = dir.join("package");
        let xml = |file: &str| {
            format!("<disk type='file'><source file='{file}'/><target dev='vda'/></disk>")
        };
        assert!(verify_self_contained(&xml("disks/a.img"), &package).is_ok());
        assert!(verify_self_contained(&xml("disks/missing.img"), &package).is_err());
        let outside = dir.join("outside.img").display().to_string();
        assert!(verify_self_contained(&xml(&outside), &package).is_err());

        let mut warnings = Vec::new();
        assert!(check_package_disk(&package, "disks/a.img", &mut warnings).is_ok());
        assert!(warnings.is_empty());
        assert!(check_package_disk(&package, "../outside.img", &mut warnings).is_err());
        assert!(check_package_disk(&package, "/nowhere/x.img", &mut warnings).is_err());
        assert!(check_package_disk(&package, &outside, &mut warnings).is_ok());
        assert_eq!(warnings.len(), 1);
        std::os::unix::fs::symlink(&outside, package.join("disks/link.img")).unwrap();
        assert!(check_package_disk(&package, "disks/link.img", &mut warnings).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn emptying_a_drive_removes_nested_source_elements() {
        let xml = "<disk type='file' device='cdrom'><driver name='qemu'/>\
            <source file='/x.iso' index='1'><seclabel model='dac' relabel='no'/></source>\
            <target dev='sda'/></disk>";
        assert_eq!(
            eject(xml, "/x.iso").unwrap(),
            "<disk type='file' device='cdrom'><driver name='qemu'/><target dev='sda'/></disk>"
        );
        assert_eq!(eject(xml, "/y.iso").unwrap(), xml);
    }

    #[test]
    fn session_partial_export_is_portable() {
        let Some(mut guest) = TestDomain::define("phase15-some") else {
            return;
        };
        let mut request = guest.export(None);
        request.disks[1].include = false;
        request.disks[2].include = false;
        let outcome = export_vm(&guest.conn, &request, &NoopControl).expect("partial export");
        assert_eq!(outcome.warnings.len(), 2, "{:?}", outcome.warnings);
        let xml = fs::read_to_string(Path::new(&outcome.package_path).join("domain.xml")).unwrap();
        assert!(!xml.contains(guest.dir.to_str().unwrap()), "{xml}");
        assert!(!xml.contains("vdb"), "{xml}");

        // Only the package is left, as on another computer.
        let package = guest.dir.join("moved");
        fs::rename(&outcome.package_path, &package).unwrap();
        for file in ["system.qcow2", "base.qcow2", "data.raw", "media.iso"] {
            fs::remove_file(guest.dir.join(file)).unwrap();
        }
        let request = guest.import(package.to_str().unwrap(), DiskFormat::Qcow2);
        let review = inspect_import(&guest.conn, &request.inspect).expect("review");
        assert!(
            review
                .warnings
                .iter()
                .any(|line| line.contains("vdb") && line.contains("left out")),
            "{:?}",
            review.warnings
        );
        let imported = import_vm(&guest.conn, &request, &NoopControl).expect("import");
        guest.names.push(imported.summary.name.clone());
        fs::remove_dir_all(&package).unwrap();
        let domain = guest
            .conn
            .lookup_domain_by_name(&imported.summary.name)
            .unwrap();
        let disks = ParsedDomain::parse(&inactive_xml(&domain).unwrap()).disks;
        assert_eq!(disks.len(), 2);
        assert!(disks[0]
            .path
            .starts_with(guest.dir.join("in").to_str().unwrap()));
        assert!(Path::new(&disks[0].path).is_file());
        assert_eq!(disks[1].path, "unspecified");
    }

    #[test]
    fn session_refused_export_leaves_no_directories() {
        let Some(guest) = TestDomain::define("phase15-boot") else {
            return;
        };
        let mut request = guest.export(None);
        request.disks[0].include = false;
        request.destination = guest.dir.join("new/nested/place").display().to_string();
        let error = export_vm(&guest.conn, &request, &NoopControl).expect_err("no boot disk");
        assert!(error.to_string().contains("boots from"), "{error}");
        assert!(!guest.dir.join("new").exists());
    }

    /// Cancels shortly after the first disk copy started.
    struct CancelDuringCopy(std::sync::Mutex<Option<std::time::Instant>>);

    impl veyron_core::clone::CloneControl for CancelDuringCopy {
        fn cancelled(&self) -> bool {
            self.0
                .lock()
                .unwrap()
                .is_some_and(|start| start.elapsed() > std::time::Duration::from_millis(60))
        }

        fn report(&self, progress: veyron_core::clone::CloneProgress) {
            if progress.message.starts_with("Copying disk") {
                self.0
                    .lock()
                    .unwrap()
                    .get_or_insert_with(std::time::Instant::now);
            }
        }
    }

    #[test]
    fn session_clone_can_be_cancelled_during_a_copy() {
        let Some(mut guest) = TestDomain::define("phase15-stop") else {
            return;
        };
        let pool_dir = guest.dir.join("pool");
        fs::create_dir_all(&pool_dir).unwrap();
        let pool_name = format!("{}-pool", guest.names[0]);
        let pool = guest
            .conn
            .create_storage_pool_xml(
                &format!(
                "<pool type='dir'><name>{pool_name}</name><target><path>{}</path></target></pool>",
                pool_dir.display()
            ),
                0,
            )
            .expect("temporary pool");
        // Large enough that the copy is still running when it is cancelled.
        let big = guest.dir.join("data.raw");
        let mut source = fs::File::open("/dev/urandom").unwrap().take(1 << 30);
        std::io::copy(&mut source, &mut fs::File::create(&big).unwrap()).unwrap();
        let domain = guest.conn.lookup_domain_by_name(&guest.names[0]).unwrap();
        let request = veyron_core::clone::CloneVmRequest {
            source_id: VmId::new(domain.uuid_string().unwrap()),
            name: format!("{}-clone", guest.names[0]),
            kind: veyron_core::clone::CloneKind::Full,
            pool: pool_name,
            disks: ["system.qcow2", "data.raw"]
                .iter()
                .map(|file| veyron_core::clone::CloneDiskTarget {
                    source_path: guest.dir.join(file).display().to_string(),
                    target_name: format!("copy-{file}"),
                })
                .collect(),
            confirmed: true,
        };
        let before = inactive_xml(&domain).unwrap();
        let started = std::time::Instant::now();
        let cancelled = crate::clone::clone_vm(
            &guest.conn,
            &request,
            &CancelDuringCopy(std::sync::Mutex::new(None)),
        );
        let elapsed = started.elapsed();
        let leftovers = fs::read_dir(&pool_dir).unwrap().count();
        let defined = guest.conn.lookup_domain_by_name(&request.name).is_ok();
        let volumes = pool.list_all_volumes(0).unwrap().len();

        // The same request succeeds afterwards.
        let complete =
            crate::clone::clone_vm(&guest.conn, &request, &veyron_core::clone::NoopCloneControl);
        let _ = pool.destroy();
        let error = cancelled.expect_err("cancelled clone");
        assert!(matches!(error, Error::Interrupted(_)), "{error}");
        assert_eq!((leftovers, defined, volumes), (0, false, 0), "{elapsed:?}");
        guest.names.push(request.name.clone());
        let complete = complete.expect("clone after cancelling");
        assert!(identical(&big, &complete.disk_paths[1]));
        assert_eq!(inactive_xml(&domain).unwrap(), before);
    }
}
