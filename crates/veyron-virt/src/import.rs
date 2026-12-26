//! Import a machine: review, copy, define, verify.
//!
//! The review changes nothing and finds everything that would stop the import.
//! The copies go to a folder of their own, with a record of what is finished.
//! An import that stops keeps finished disks, and the next one continues with
//! them. The machine is defined last and must pass a check before the import
//! counts as successful.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use veyron_core::error::{Error, Result};
use veyron_core::gpu::restore::PassthroughRecord;
use veyron_core::portability::{
    detect_source_kind, ImageFormat, ImportConflict, ImportDiskReview, ImportInspectRequest,
    ImportOutcome, ImportRequest, ImportReview, ImportSourceKind, OperationControl,
};
use veyron_core::storage::format_bytes;
use veyron_core::vm::config::{Chipset, DiskFormat, FirmwareKind, VmConfig};
use veyron_core::vm::create::{fresh_vm_id, validate_machine_name};
use virt::connect::Connect;
use virt::domain::Domain;
use virt::sys;

use crate::domain_xml::{escape, render_domain_xml};
use crate::error::map_virt_error;
use crate::firmware::resolve_firmware;
use crate::host_fit::{self, unescape, Host};
use crate::package::{
    self, access, check_image, format_name, image_info, is_partial_export, stamp, write_json,
    Access, ManifestFile, Package,
};
use crate::portability::*;
use crate::report::if_absent;
use crate::storage::{
    activate_storage_pool, pool_directory, refresh_storage_pool, resolve_pool_by_name,
    volume_file_name_for, volume_used_by_any_domain,
};
use crate::transfer::{self, Meter};
use crate::xml::{parse_disk, ParsedDomain};

const JOURNAL: &str = ".veyron-import.json";

/// What an import has done so far, stored beside the disks.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Journal {
    /// Identifies the source, so that another one never continues this import.
    source: String,
    name: String,
    uuid: String,
    macs: Vec<String>,
    /// The folder did not exist before.
    created_folder: bool,
    /// Every file that the import creates, by name. Only these are deleted
    /// when the import is discarded.
    files: Vec<String>,
    disks: Vec<FinishedDisk>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct FinishedDisk {
    source: String,
    file: String,
    format: String,
    stamp: String,
}

impl Journal {
    fn read(dir: &Path) -> Option<Self> {
        serde_json::from_str(&fs::read_to_string(dir.join(JOURNAL)).ok()?).ok()
    }

    fn write(&self, dir: &Path) -> Result<()> {
        write_json(&dir.join(JOURNAL), self)
    }

    fn add_file(&mut self, name: &str) {
        if !self.files.iter().any(|file| file == name) {
            self.files.push(name.into());
        }
    }

    /// The finished copy of a disk, if it is still what the import wrote.
    fn finished(&self, dir: &Path, source: &str, file: &str, format: DiskFormat) -> bool {
        self.disks.iter().any(|disk| {
            disk.source == source
                && disk.file == file
                && disk.format == format_name(format)
                && disk.stamp == stamp(&[dir.join(file).display().to_string()])
                && disk.stamp != "unknown"
        })
    }
}

/// How the destination folder comes to exist.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Create {
    Exists,
    AsUser,
    /// The parent belongs to root and is the folder of this pool, so libvirt
    /// creates the folder and gives it to the user.
    InPool(String),
}

#[derive(Debug, Clone)]
struct Destination {
    dir: PathBuf,
    create: Create,
    journal: Option<Journal>,
}

/// Where the UEFI variables come from.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Nvram {
    None,
    /// A copy of this file: the one of the package, or the empty template.
    From {
        file: PathBuf,
        template: PathBuf,
    },
}

/// A review together with what is needed to carry it out.
struct Plan {
    review: ImportReview,
    destination: Option<Destination>,
    fingerprint: String,
    nvram: Nvram,
    /// Small files: where they are, their name in the destination, and the
    /// path in the definition.
    extra: Vec<(PathBuf, String, String)>,
    checksums: Vec<(String, ManifestFile)>,
    start_networks: Vec<String>,
}

pub fn inspect_import(conn: &Connect, request: &ImportInspectRequest) -> Result<ImportReview> {
    request.validate()?;
    Ok(plan(conn, request)?.review)
}

/// Everything an import does before the machine is defined.
pub struct Prepared {
    review: ImportReview,
    xml: String,
    folder: Option<PathBuf>,
    /// Files created outside of a journaled folder.
    loose: Vec<PathBuf>,
    start_networks: Vec<String>,
}

/// Both halves on one connection.
#[cfg(test)]
pub fn import_vm(
    conn: &Connect,
    request: &ImportRequest,
    control: &dyn OperationControl,
) -> Result<ImportOutcome> {
    let prepared = prepare(conn, request, control)?;
    finish(conn, prepared, control)
}

// ---------------------------------------------------------------- review ---

struct Source {
    kind: ImportSourceKind,
    path: String,
    xml: String,
    package: Option<Package>,
    changes: Vec<String>,
    warnings: Vec<String>,
}

fn load(conn: &Connect, request: &ImportInspectRequest) -> Result<Source> {
    let path = package_of_definition(&request.source_path)
        .unwrap_or_else(|| request.source_path.trim().to_string());
    let kind = detect_source_kind(&path)?;
    let mut source = Source {
        kind,
        path: path.clone(),
        xml: String::new(),
        package: None,
        changes: Vec::new(),
        warnings: Vec::new(),
    };
    match kind {
        ImportSourceKind::Archive => {
            return Err(Error::InvalidConfig(format!(
                "{path} has to be unpacked before it can be reviewed"
            )));
        }
        ImportSourceKind::DomainXml => {
            source.xml = fs::read_to_string(&path)
                .map_err(|err| Error::InvalidConfig(format!("could not read domain XML: {err}")))?;
            require_domain_xml(&source.xml)?;
        }
        ImportSourceKind::DiskImage => {
            let (format, _) = inspect_format(&path);
            if !format.importable() {
                return Err(Error::InvalidConfig(format!(
                    "disk format {} is not supported for import",
                    format.label()
                )));
            }
            let name = if request.name.trim().is_empty() {
                Path::new(&path)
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
            source.xml = render_domain_xml(
                &config,
                firmware.as_ref(),
                firmware
                    .as_ref()
                    .map(|_| "/var/lib/veyron/imported_VARS.fd"),
                &path,
                format.as_disk_format().unwrap_or(DiskFormat::Qcow2),
                Default::default(),
                conn.uri().is_ok_and(|uri| uri.contains("session")),
            );
            source.changes.push(
                "The source is a disk without a definition, so the machine gets default hardware (Q35, UEFI). Change it in the settings if the guest needs something else, such as BIOS."
                    .into(),
            );
        }
        ImportSourceKind::Package => {
            let mut package = package::open(Path::new(&path))?;
            source.xml = std::mem::take(&mut package.xml);
            source.warnings.append(&mut package.warnings);
            for disk in &ParsedDomain::parse(&source.xml).disks {
                check_package_disk(Path::new(&path), &disk.path, &mut source.warnings)?;
            }
            for disk in &package.metadata.omitted_disks {
                source.warnings.push(format!(
                    "Disk {} ({}) was left out when this package was exported.",
                    disk.target, disk.file
                ));
            }
            source.package = Some(package);
        }
    }
    Ok(source)
}

fn plan(conn: &Connect, request: &ImportInspectRequest) -> Result<Plan> {
    let mut source = load(conn, request)?;
    let listed: Vec<String> = ParsedDomain::parse(&source.xml)
        .disks
        .iter()
        .map(|disk| disk.path.clone())
        .collect();
    let (xml, source_disks) = resolve_disk_references(&source.xml, &source.path, &listed)?;
    let original = ParsedDomain::parse(&xml);
    if original.name.trim().is_empty() || original.name == "unnamed" {
        return Err(Error::InvalidConfig(
            "imported configuration is missing a virtual machine name".into(),
        ));
    }
    let fingerprint = fingerprint(&source, &source_disks);
    let passthrough = passthrough_records(&source, &xml);

    // Adapt the definition. Files that the package brings count as present.
    let extra_files = source
        .package
        .as_ref()
        .map(|package| package.metadata.files.clone())
        .unwrap_or_default();
    let mut host = Host::read(conn);
    let brought: Vec<String> = extra_files
        .iter()
        .map(|file| file.source_path.clone())
        .collect();
    host.exists =
        Box::new(move |path| brought.iter().any(|file| file == path) || Path::new(path).exists());
    let fit = host_fit::fit(&sanitize_import_xml(&xml), &host);
    let mut xml = fit.xml;
    let mut problems = fit.problems;
    let mut changes = std::mem::take(&mut source.changes);
    changes.extend(fit.changes);
    let mut warnings = std::mem::take(&mut source.warnings);
    warnings.extend(fit.warnings);

    let typed = request.name.trim();
    let name = if typed.is_empty() {
        let name = free_machine_name(conn, &original.name);
        if name != original.name {
            changes.push(format!(
                "A machine named {} already exists, so this one is named {name}.",
                original.name
            ));
        }
        name
    } else {
        typed.to_string()
    };
    validate_machine_name(&name)?;
    set_child(&mut xml, "name", &name);

    let destination = if request.copy_disks {
        match find_destination(conn, request, &name, &fingerprint) {
            Ok(found) => Some(found),
            Err(Error::PermissionDenied(text) | Error::AlreadyExists(text)) => {
                problems.push(capitalized(&text));
                None
            }
            Err(error) => return Err(error),
        }
    } else {
        None
    };
    let journal = destination.as_ref().and_then(|found| found.journal.clone());
    let uuid = identity(
        conn,
        request,
        &original.uuid,
        journal.as_ref(),
        &format!("{fingerprint}/{name}"),
        &mut xml,
        &mut changes,
    )?;

    let dir = destination.as_ref().map(|found| found.dir.clone());
    let mut disks = Vec::new();
    let mut checksums = Vec::new();
    let mut completed = Vec::new();
    for (index, path) in source_disks.iter().enumerate() {
        if path.is_empty() || path == "unspecified" {
            continue;
        }
        let device = original.disks.get(index).map(|disk| disk.device.as_str());
        let removable = matches!(device, Some("cdrom" | "floppy"));
        let found = access(path);
        if found == Access::Missing {
            if removable {
                xml = eject(&xml, path)?;
                changes.push(format!(
                    "The medium {path} was not found. The drive is imported empty."
                ));
                continue;
            }
            return Err(Error::NotFound(format!("disk image was not found: {path}")));
        }
        if removable && (source.kind != ImportSourceKind::Package || dir.is_none()) {
            changes.push(format!("The medium {path} is not copied and stays there."));
            continue;
        }
        let (format, capacity) = source_format(&xml, path, found)?;
        let format = if removable { ImageFormat::Iso } else { format };
        if let Some(package) = &source.package {
            problems.extend(depends_on_outside(path, format, &source.path));
            if let Some(entry) = checksum_of(package, &source.path, path) {
                checksums.push((path.clone(), entry));
            }
        }
        let own = format.as_disk_format();
        let dest_format = match (removable, &dir) {
            (true, _) => DiskFormat::Iso,
            (false, Some(_)) => request.dest_format,
            (false, None) => own.ok_or_else(|| {
                Error::InvalidConfig(format!(
                    "{path} is a {} image, which has to be copied and converted. Turn on copying the disks",
                    format.label()
                ))
            })?,
        };
        let convert = own != Some(dest_format);
        let dest_name = volume_file_name_for(&format!("{name}-disk{}", index + 1), dest_format);
        let dest_path = dir.as_ref().map_or_else(
            || path.clone(),
            |dir| dir.join(&dest_name).display().to_string(),
        );
        let done = match (&dir, &journal) {
            (Some(dir), Some(journal)) => journal.finished(dir, path, &dest_name, dest_format),
            _ => false,
        };
        if done {
            completed.push(format!(
                "{dest_name} was copied and checked by an earlier attempt."
            ));
        } else if convert {
            changes.push(format!(
                "{path} will be converted from {} to {}.",
                format.label(),
                format_name(dest_format)
            ));
        }
        disks.push(ImportDiskReview {
            source_path: path.clone(),
            source_format: format,
            dest_name,
            dest_path,
            dest_format,
            convert,
            capacity_bytes: capacity,
            done,
        });
    }

    let nvram = plan_firmware(&mut xml, &source, &mut changes, &mut problems);
    if original.tpm {
        warnings.push(
            "The machine gets a new, empty TPM. The contents of the original TPM are never exported. If Windows in this machine uses BitLocker or a Windows Hello PIN, have the BitLocker recovery key ready for the first start."
                .into(),
        );
    }
    if let Some(found) = &destination {
        problems.extend(space_problem(found, &disks));
        warnings.extend(reach_warning(conn, &found.dir));
    } else if let Some(folder) = disks
        .first()
        .and_then(|disk| Path::new(&disk.dest_path).parent())
    {
        warnings.extend(reach_warning(conn, folder));
    }
    let mut extra: Vec<_> = extra_files
        .into_iter()
        .enumerate()
        .map(|(index, file)| {
            let from = Path::new(&source.path).join(&file.file);
            let original = Path::new(&file.source_path)
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            (
                from,
                format!("{name}-file{}-{original}", index + 1),
                file.source_path,
            )
        })
        .collect();
    // A path that begins with another path is replaced before that one.
    extra.sort_by_key(|(_, _, path): &(PathBuf, String, String)| std::cmp::Reverse(path.len()));

    let conflicts = detect_conflicts(conn, &name, &uuid, &disks)?;
    Ok(Plan {
        review: ImportReview {
            source_kind: source.kind,
            source_path: source.path,
            name,
            uuid,
            firmware: firmware_label(original.firmware).into(),
            chipset: match original.chipset {
                Chipset::Q35 => "Q35".into(),
                Chipset::I440fx => "i440FX".into(),
            },
            vcpus: original.vcpus.max(1),
            memory_mib: original.memory_mib.max(1),
            disks,
            mac_addresses: extract_macs(&xml),
            destination: dir.map(|dir| dir.display().to_string()).unwrap_or_default(),
            completed,
            changes,
            warnings,
            conflicts,
            problems,
            passthrough,
            gpu_plan: String::new(),
            sanitized_xml: xml,
        },
        destination,
        fingerprint,
        nvram,
        extra,
        checksums,
        start_networks: fit.start_networks,
    })
}

/// The devices of the package's record, or what an old definition tells.
fn passthrough_records(source: &Source, xml: &str) -> Vec<PassthroughRecord> {
    let recorded = source
        .package
        .as_ref()
        .map(|package| package.metadata.passthrough.clone())
        .unwrap_or_default();
    if !recorded.is_empty() {
        return recorded;
    }
    crate::gpu_xml::assigned_devices(xml)
        .into_iter()
        .map(|device| PassthroughRecord {
            address: device.address.to_string(),
            managed: device.managed,
            ..PassthroughRecord::default()
        })
        .collect()
}

fn fingerprint(source: &Source, disks: &[String]) -> String {
    let manifest = source
        .package
        .as_ref()
        .and_then(|package| package.manifest.as_ref())
        .and_then(|manifest| serde_json::to_string(manifest).ok());
    let text = manifest.unwrap_or_else(|| {
        // A generated definition has a random UUID, so only the disk counts.
        let mut text = if source.kind == ImportSourceKind::DiskImage {
            String::new()
        } else {
            source.xml.clone()
        };
        for disk in disks {
            text.push_str(&format!("\n{disk} {}", stamp(std::slice::from_ref(disk))));
        }
        text
    });
    transfer::sha256_text(&text)
}

fn checksum_of(package: &Package, root: &str, path: &str) -> Option<ManifestFile> {
    let file = Path::new(path).strip_prefix(root).ok()?.to_str()?;
    package
        .manifest
        .as_ref()?
        .files
        .iter()
        .find(|entry| entry.file == file)
        .cloned()
}

/// Format and size of a source disk.
///
/// The definition decides about raw disks. A guest can write anything into
/// one, also a header that makes it look like an image with a backing file.
fn source_format(xml: &str, path: &str, found: Access) -> Result<(ImageFormat, u64)> {
    let mut declared = None;
    let _ = map_disks(xml, |block| {
        if disk_file(block).as_deref() == Some(path) {
            declared = open_tag(block, "<driver ")
                .and_then(|range| attr_value(&block[range], "type"))
                .map(|kind| ImageFormat::from_label(&kind));
        }
        Ok(Some(String::new()))
    });
    if found == Access::Libvirt {
        return Ok((declared.unwrap_or(ImageFormat::Raw), 0));
    }
    let format = match declared {
        Some(ImageFormat::Unknown) | None => inspect_format(path).0,
        Some(format) => format,
    };
    if !matches!(
        format,
        ImageFormat::Qcow2 | ImageFormat::Raw | ImageFormat::Vmdk | ImageFormat::Iso
    ) {
        return Err(Error::InvalidConfig(format!(
            "disk format {} is not supported for import: {path}",
            format.label()
        )));
    }
    let probe = match format {
        ImageFormat::Iso => "raw",
        other => other.label(),
    };
    Ok((format, image_info(path, Some(probe))?.virtual_size))
}

/// A package must bring every file its disks are based on.
fn depends_on_outside(path: &str, format: ImageFormat, root: &str) -> Option<String> {
    if !matches!(format, ImageFormat::Qcow2 | ImageFormat::Vmdk) {
        return None;
    }
    let root = Path::new(root).canonicalize().ok()?;
    match image_info(path, Some(format.label())) {
        Ok(info) => info
            .files
            .iter()
            .find(|file| {
                Path::new(file)
                    .canonicalize()
                    .map_or(true, |file| !file.starts_with(&root))
            })
            .map(|file| {
                format!("The disk {path} needs {file}, which is not in the package. Export the machine again.")
            }),
        Err(error) => Some(capitalized(&detail(&error))),
    }
}

fn free_machine_name(conn: &Connect, wanted: &str) -> String {
    let taken = |name: &str| if_absent(|| conn.lookup_domain_by_name(name)).is_ok();
    std::iter::once(wanted.to_string())
        .chain((2..100).map(|number| format!("{wanted}-{number}")))
        .find(|name| !taken(name))
        .unwrap_or_else(|| wanted.to_string())
}

/// Keep the UUID and MAC addresses, or replace those that are in use here.
///
/// New values are derived from the source and this computer, so that the
/// review shows the same values that the import uses.
fn identity(
    conn: &Connect,
    request: &ImportInspectRequest,
    original: &str,
    journal: Option<&Journal>,
    seed: &str,
    xml: &mut String,
    changes: &mut Vec<String>,
) -> Result<String> {
    let taken = |uuid: &str| if_absent(|| conn.lookup_domain_by_uuid_string(uuid)).is_ok();
    let computer = fs::read_to_string("/etc/machine-id").unwrap_or_default();
    let derive = |what: &str| transfer::sha256_text(&format!("{computer}/{seed}/{what}"));
    let used = existing_macs(conn)?;
    let macs = extract_macs(xml);

    if let Some(journal) = journal.filter(|journal| !taken(&journal.uuid)) {
        if journal.macs.len() == macs.len() && !journal.macs.iter().any(|mac| used.contains(mac)) {
            set_child(xml, "uuid", &journal.uuid);
            *xml = replace_macs(xml, &journal.macs);
            return Ok(journal.uuid.clone());
        }
    }
    let new_uuid = request.generate_new_identity || original.is_empty() || taken(original);
    let new_macs = new_uuid || macs.iter().any(|mac| used.contains(mac));
    let uuid = if new_uuid {
        let uuid = (0..16)
            .map(|try_number| uuid_from(&derive(&format!("uuid{try_number}"))))
            .find(|uuid| !taken(uuid))
            .ok_or_else(|| {
                Error::Hypervisor("could not find an unused UUID for the machine".into())
            })?;
        changes.push(
            if request.generate_new_identity {
                "The machine gets a new UUID and new MAC addresses."
            } else if original.is_empty() {
                "The definition had no UUID. The machine gets a new one, and new MAC addresses."
            } else {
                "Another machine here already uses the original UUID, so this one gets a new UUID and new MAC addresses. Windows may ask for activation."
            }
            .into(),
        );
        uuid
    } else {
        if new_macs {
            changes.push(
                "Another machine here already uses an original MAC address, so this one gets new ones."
                    .into(),
            );
        }
        original.to_string()
    };
    set_child(xml, "uuid", &uuid);
    if new_macs && !macs.is_empty() {
        let mut used = used;
        let mut fresh = Vec::new();
        for number in 0.. {
            let hash = derive(&format!("mac{number}"));
            let mac = format!("52:54:00:{}:{}:{}", &hash[..2], &hash[2..4], &hash[4..6]);
            if used.insert(mac.clone()) {
                fresh.push(mac);
            }
            if fresh.len() == macs.len() {
                break;
            }
        }
        *xml = replace_macs(xml, &fresh);
    }
    Ok(uuid)
}

/// A UUID of the random kind, made from a hash.
fn uuid_from(hash: &str) -> String {
    let variant =
        ["8", "9", "a", "b"][usize::from_str_radix(&hash[16..17], 16).unwrap_or_default() % 4];
    format!(
        "{}-{}-4{}-{variant}{}-{}",
        &hash[..8],
        &hash[8..12],
        &hash[13..16],
        &hash[17..20],
        &hash[20..32]
    )
}

/// Set the text of a direct child, which is added when it is missing.
fn set_child(xml: &mut String, tag: &str, value: &str) {
    if xml.contains(&format!("<{tag}>")) {
        *xml = replace_first_child(xml, tag, value);
    } else if let Some(range) = open_tag(xml, "<domain") {
        xml.insert_str(range.end, &format!("\n  <{tag}>{}</{tag}>", escape(value)));
    }
}

fn capitalized(text: &str) -> String {
    let mut chars = text.chars();
    let mut text: String = chars
        .next()
        .map(|first| first.to_uppercase().chain(chars).collect())
        .unwrap_or_default();
    if !text.ends_with('.') {
        text.push('.');
    }
    text
}

fn all_pools(conn: &Connect) -> Vec<(String, PathBuf)> {
    conn.list_all_storage_pools(0)
        .unwrap_or_default()
        .iter()
        .filter_map(|pool| Some((pool.name().ok()?, PathBuf::from(pool_directory(pool).ok()?))))
        .collect()
}

/// Choose the folder for the disks.
///
/// A folder that the user names is used as it is. Below a storage pool, the
/// machine gets a folder of its own: `NAME-import`, or the next free name.
fn find_destination(
    conn: &Connect,
    request: &ImportInspectRequest,
    name: &str,
    fingerprint: &str,
) -> Result<Destination> {
    let chosen = request.destination_dir.trim().trim_end_matches('/');
    let pools = all_pools(conn);
    let parent = if chosen.is_empty() {
        PathBuf::from(storage_pool_path(conn, &request.pool)?)
    } else if pools.iter().any(|(_, dir)| dir == Path::new(chosen)) {
        PathBuf::from(chosen)
    } else {
        let dir = PathBuf::from(chosen);
        let journal = Journal::read(&dir);
        if journal
            .as_ref()
            .is_some_and(|found| found.source != fingerprint)
        {
            return Err(Error::AlreadyExists(format!(
                "{chosen} contains an unfinished import of another machine. Choose another folder, or discard that import"
            )));
        }
        let create = how_to_create(&dir, &pools)?;
        return Ok(Destination {
            dir,
            create,
            journal,
        });
    };
    for number in 1..100 {
        let dir = parent.join(match number {
            1 => format!("{name}-import"),
            _ => format!("{name}-import-{number}"),
        });
        if dir.symlink_metadata().is_ok() {
            let journal = Journal::read(&dir).filter(|found| found.source == fingerprint);
            let empty = fs::read_dir(&dir).is_ok_and(|mut files| files.next().is_none());
            if !(journal.is_some() || empty) || !transfer::is_writable_folder(&dir) {
                continue;
            }
            return Ok(Destination {
                dir,
                create: Create::Exists,
                journal,
            });
        }
        let create = how_to_create(&dir, &pools)?;
        return Ok(Destination {
            dir,
            create,
            journal: None,
        });
    }
    Err(Error::AlreadyExists(format!(
        "{} already has many folders for {name}. Choose another folder",
        parent.display()
    )))
}

fn how_to_create(dir: &Path, pools: &[(String, PathBuf)]) -> Result<Create> {
    if dir.is_dir() {
        return if transfer::is_writable_folder(dir) {
            Ok(Create::Exists)
        } else {
            Err(Error::PermissionDenied(format!(
                "your user cannot write to {}. Leave the folder empty to use a new folder in the storage pool, or choose another one",
                dir.display()
            )))
        };
    }
    let existing = dir.ancestors().find(|place| place.exists());
    if existing.is_some_and(transfer::is_writable_folder) {
        return Ok(Create::AsUser);
    }
    let pool = pools
        .iter()
        .find(|(_, root)| dir.parent() == Some(root.as_path()) && root.is_dir());
    match pool {
        Some((pool, _)) => Ok(Create::InPool(pool.clone())),
        None => Err(Error::PermissionDenied(format!(
            "your user cannot create {}. Leave the folder empty to use a new folder in the storage pool, or choose another one",
            dir.display()
        ))),
    }
}

fn space_problem(destination: &Destination, disks: &[ImportDiskReview]) -> Option<String> {
    let dir = &destination.dir;
    let needed: u64 = disks
        .iter()
        .filter(|disk| {
            !disk.done
                && (disk.convert
                    || access(&disk.source_path) != Access::Direct
                    || !transfer::may_share_blocks(Path::new(&disk.source_path), dir))
        })
        .map(|disk| transfer::allocated(Path::new(&disk.source_path)))
        .sum();
    let free = transfer::free_space(dir)?;
    (free < needed).then(|| {
        format!(
            "The disks need {} and {} has {} free. Choose a folder on another drive, or free some space.",
            format_bytes(needed),
            dir.display(),
            format_bytes(free)
        )
    })
}

/// QEMU of the system connection runs as its own user. Veyron lets it enter the
/// folders of this user when the machine starts, but not every folder.
fn reach_warning(conn: &Connect, dir: &Path) -> Option<String> {
    if !conn.uri().is_ok_and(|uri| uri.contains("/system")) {
        return None;
    }
    let reason = crate::file_access::cannot_reach(&conn.capabilities().ok()?, dir)?;
    Some(format!(
        "{reason}. A folder in the storage pool avoids this problem."
    ))
}

/// Point the definition at the firmware of this computer.
fn plan_firmware(
    xml: &mut String,
    source: &Source,
    changes: &mut Vec<String>,
    problems: &mut Vec<String>,
) -> Nvram {
    let kind = ParsedDomain::parse(xml).firmware;
    if kind == FirmwareKind::Bios {
        *xml = strip_nvram(xml);
        return Nvram::None;
    }
    let files = match resolve_firmware(kind) {
        Ok(Some(files)) => files,
        Ok(None) => return Nvram::None,
        Err(error) => {
            problems.push(capitalized(&detail(&error)));
            return Nvram::None;
        }
    };
    let size = |path: &Path| fs::metadata(path).map(|facts| facts.len()).ok();
    // A template without keys, or one that Veyron made for a single machine,
    // is not the right start for new variables.
    let mut template = nvram_template(xml)
        .map(|path| PathBuf::from(unescape(&path)))
        .filter(|path| path.is_file() && !crate::secure_boot::is_own_template(path))
        .filter(|path| !files.secure_boot || size(path) != size(&files.vars_template))
        .unwrap_or_else(|| files.vars_template.clone());
    if let Some(loader) = first_loader(xml).filter(|path| !Path::new(path).is_file()) {
        *xml = xml.replacen(
            &format!(">{loader}</loader>"),
            &format!(">{}</loader>", escape(&files.loader.display().to_string())),
            1,
        );
        template = files.vars_template;
        changes.push(format!(
            "The UEFI firmware {loader} is not installed here. {} replaces it.",
            files.loader.display()
        ));
    }
    let saved = source
        .package
        .as_ref()
        .and_then(|package| package.nvram.clone());
    let file = match saved {
        Some(saved) if size(&saved) == size(&template) => {
            changes.push(
                "The UEFI variables are restored: boot entries and Secure Boot keys stay the same."
                    .into(),
            );
            saved
        }
        saved => {
            changes.push(if saved.is_some() {
                "The UEFI variables of the package belong to another firmware variant. New ones are created, with Microsoft's keys if the machine uses Secure Boot. The guest is found by its default boot file.".into()
            } else {
                "New UEFI variables are created, with Microsoft's keys if the machine uses Secure Boot, because the source does not contain any. The guest is found by its default boot file.".to_string()
            });
            template.clone()
        }
    };
    Nvram::From { file, template }
}

fn detect_conflicts(
    conn: &Connect,
    name: &str,
    uuid: &str,
    disks: &[ImportDiskReview],
) -> Result<Vec<ImportConflict>> {
    let mut conflicts = Vec::new();
    let mut add = |kind: &str, value: &str, existing: String| {
        conflicts.push(ImportConflict {
            kind: kind.into(),
            value: value.into(),
            existing,
        });
    };
    if if_absent(|| conn.lookup_domain_by_name(name)).is_ok() {
        add("name", name, "another virtual machine".into());
    }
    if if_absent(|| conn.lookup_domain_by_uuid_string(uuid)).is_ok() {
        add("uuid", uuid, "another virtual machine".into());
    }
    for disk in disks {
        let path = disk.dest_path.as_str();
        if path != disk.source_path && !disk.done && Path::new(path).exists() {
            add("disk", path, "an existing file".into());
        }
        if let Some((owner, _)) = volume_used_by_any_domain(conn, path)? {
            add("disk", path, owner);
        }
    }
    Ok(conflicts)
}

/// Check that a disk named by a package is in the package.
///
/// Packages written before disks could be left out cleanly may name a file of
/// the original host. That works only while the file is still there.
pub(crate) fn check_package_disk(dir: &Path, disk: &str, warnings: &mut Vec<String>) -> Result<()> {
    if disk.is_empty() || disk == "unspecified" {
        return Ok(());
    }
    if !Path::new(disk).is_absolute() {
        return package::require_inside(dir, disk);
    }
    if Path::new(disk).exists() {
        warnings.push(format!(
            "The package does not contain {disk}. It is read from its original place on this computer."
        ));
        return Ok(());
    }
    Err(Error::NotFound(format!(
        "the package is incomplete: it refers to {disk}, which is neither in the package nor on this computer"
    )))
}

// ----------------------------------------------------------------- files ---

/// Validate again, then put every file in place. Nothing is defined yet.
pub fn prepare(
    conn: &Connect,
    request: &ImportRequest,
    control: &dyn OperationControl,
) -> Result<Prepared> {
    request.validate()?;
    report(control, "inspect", "Checking the import source…", 1);
    check_cancelled(control, "import cancelled before anything was changed")?;
    let mut plan = plan(conn, &request.inspect)?;
    if !plan.review.can_import() {
        let mut reasons: Vec<String> = plan
            .review
            .conflicts
            .iter()
            .map(|item| {
                format!(
                    "{} {} is already used by {}",
                    item.kind, item.value, item.existing
                )
            })
            .collect();
        reasons.extend(plan.review.problems.iter().cloned());
        return Err(Error::AlreadyExists(format!(
            "import is blocked: {}",
            reasons.join("; ")
        )));
    }
    let Some(destination) = plan.destination.take() else {
        return in_place(plan, control);
    };
    let dir = destination.dir.clone();
    let mut journal = open_folder(conn, &destination, &plan)?;
    match fill(conn, &plan, &dir, &mut journal, control) {
        Ok(xml) => Ok(Prepared {
            review: plan.review,
            xml,
            folder: Some(dir),
            loose: Vec::new(),
            start_networks: plan.start_networks,
        }),
        Err(error) if journal.disks.is_empty() => {
            let _ = remove_created(conn, &dir, &journal);
            Err(error)
        }
        Err(error) => Err(keep_note(error, &dir, journal.disks.len())),
    }
}

fn keep_note(error: Error, dir: &Path, disks: usize) -> Error {
    let kept = format!(
        "{disks} finished disk(s) are kept in {}. Import again to continue from there",
        dir.display()
    );
    match error {
        Error::Interrupted(text) => Error::Interrupted(format!("{text}. {kept}")),
        other => Error::Hypervisor(format!("{}. {kept}", detail(&other))),
    }
}

/// Create the folder, or continue with the one of an earlier attempt.
fn open_folder(conn: &Connect, destination: &Destination, plan: &Plan) -> Result<Journal> {
    let dir = &destination.dir;
    let failed = |error: std::io::Error| {
        Error::PermissionDenied(format!("could not create {}: {error}", dir.display()))
    };
    match &destination.create {
        Create::Exists => {}
        Create::AsUser => {
            fs::create_dir_all(dir).map_err(failed)?;
            // QEMU of the system connection has to pass through.
            if conn.uri().is_ok_and(|uri| uri.contains("/system")) {
                fs::set_permissions(dir, fs::Permissions::from_mode(0o711)).map_err(failed)?;
            }
        }
        Create::InPool(name) => {
            let pool = find_pool(conn, name)?;
            activate_storage_pool(&pool)?;
            let folder = dir.file_name().unwrap_or_default().to_string_lossy();
            transfer::create_pool_folder(&pool, &folder)?;
        }
    }
    if !transfer::is_writable_folder(dir) {
        return Err(Error::PermissionDenied(format!(
            "your user cannot write to {}",
            dir.display()
        )));
    }
    let mut journal = destination.journal.clone().unwrap_or_else(|| Journal {
        source: plan.fingerprint.clone(),
        created_folder: destination.create != Create::Exists,
        ..Journal::default()
    });
    journal.name.clone_from(&plan.review.name);
    journal.uuid.clone_from(&plan.review.uuid);
    journal.macs.clone_from(&plan.review.mac_addresses);
    // Only what the review found intact is reused.
    let done: Vec<&str> = plan
        .review
        .disks
        .iter()
        .filter(|disk| disk.done)
        .map(|disk| disk.dest_name.as_str())
        .collect();
    journal
        .disks
        .retain(|disk| done.contains(&disk.file.as_str()));
    journal.write(dir)?;
    Ok(journal)
}

fn find_pool(conn: &Connect, name: &str) -> Result<virt::storage_pool::StoragePool> {
    let uri = conn
        .uri()
        .map_err(|err| map_virt_error(err, "read connection URI"))?;
    resolve_pool_by_name(conn, &uri, name)
}

fn fill(
    conn: &Connect,
    plan: &Plan,
    dir: &Path,
    journal: &mut Journal,
    control: &dyn OperationControl,
) -> Result<String> {
    let mut xml = plan.review.sanitized_xml.clone();
    let disks = &plan.review.disks;
    let weights: Vec<u64> = disks
        .iter()
        .map(|disk| {
            if disk.done {
                0
            } else {
                transfer::allocated(Path::new(&disk.source_path)).max(1)
            }
        })
        .collect();
    let total = weights.iter().sum::<u64>().max(1);
    let mut before = 0;
    for (index, disk) in disks.iter().enumerate() {
        let place = |part: u64| 3 + ((before + part) * 85 / total) as u8;
        if !disk.done {
            journal.add_file(&disk.dest_name);
            journal.write(dir)?;
            let shown = format!("disk {} of {}", index + 1, disks.len());
            let span = (place(0), place(weights[index]));
            let result = import_disk(conn, plan, disk, &shown, span, control);
            if result.is_err() {
                let _ = fs::remove_file(&disk.dest_path);
            }
            result?;
            journal.disks.push(FinishedDisk {
                source: disk.source_path.clone(),
                file: disk.dest_name.clone(),
                format: format_name(disk.dest_format).into(),
                stamp: stamp(std::slice::from_ref(&disk.dest_path)),
            });
            journal.write(dir)?;
        }
        before += weights[index];
        xml = replace_disk_path(
            &xml,
            &disk.source_path,
            &disk.dest_path,
            driver_type(disk.dest_format),
        )?;
    }

    let meter = Meter::new(control, "copy", "Copying firmware variables", (88, 90))?;
    let mut small = Vec::new();
    if let Nvram::From { file, template } = &plan.nvram {
        let name = format!("{}_VARS.fd", plan.review.name);
        let dest = dir.join(&name);
        xml = rewrite_nvram(
            &xml,
            &template.display().to_string(),
            &dest.display().to_string(),
        );
        small.push((file.clone(), name, PRIVATE));
    }
    for (from, name, original) in &plan.extra {
        let dest = escape(&dir.join(name).display().to_string());
        xml = xml.replace(&escape(original), &dest);
        small.push((from.clone(), name.clone(), READABLE));
    }
    for (from, name, mode) in small {
        let dest = dir.join(&name);
        if journal.files.contains(&name) {
            // Written by an earlier attempt. The machine was never started.
            let _ = fs::remove_file(&dest);
        }
        journal.add_file(&name);
        journal.write(dir)?;
        copy_small(&from, &dest, mode, &meter)?;
    }
    check_cancelled(
        control,
        "import cancelled before defining the virtual machine",
    )?;
    Ok(xml)
}

/// For files that libvirt hands over to the user QEMU runs as.
const PRIVATE: u32 = 0o600;
/// For files that only an extra QEMU option names. libvirt does not know them
/// and changes nothing, so QEMU of the system connection reads them as another
/// user.
const READABLE: u32 = 0o644;

/// Copy a small file. The original may be read-only, the copy must not be.
fn copy_small(from: &Path, dest: &Path, mode: u32, meter: &Meter) -> Result<()> {
    transfer::copy_file(from, dest, meter)?;
    fs::set_permissions(dest, fs::Permissions::from_mode(mode)).map_err(|error| {
        Error::Hypervisor(format!("could not prepare {}: {error}", dest.display()))
    })
}

fn import_disk(
    conn: &Connect,
    plan: &Plan,
    disk: &ImportDiskReview,
    shown: &str,
    (from, to): (u8, u8),
    control: &dyn OperationControl,
) -> Result<()> {
    let source = Path::new(&disk.source_path);
    let dest = Path::new(&disk.dest_path);
    let expected = plan
        .checksums
        .iter()
        .find(|(path, _)| *path == disk.source_path)
        .map(|(_, entry)| entry);
    let own_format = match disk.source_format {
        ImageFormat::Iso => "raw",
        other => other.label(),
    };
    let direct = access(&disk.source_path) == Access::Direct;
    let based_on_others = direct
        && own_format != "raw"
        && image_info(&disk.source_path, Some(own_format))?.files.len() > 1;
    let half = from + to.saturating_sub(from) / 2;
    if disk.convert || based_on_others {
        // The checksum belongs to the original, so it is compared first.
        let mut start = from;
        if let Some(entry) = expected {
            let meter = Meter::new(control, "verify", format!("Checking {shown}"), (from, half))?;
            require_checksum(source, entry, &meter)?;
            start = half;
        }
        let meter = Meter::new(control, "copy", format!("Converting {shown}"), (start, to))?;
        let fetched = dest.with_extension("fetched");
        let _ = fs::remove_file(&fetched);
        let from_file = if direct {
            source
        } else {
            transfer::fetch(conn, source, &fetched, &meter)?;
            &fetched
        };
        let result = transfer::convert_image(
            from_file,
            Some(own_format),
            dest,
            driver_type(disk.dest_format),
            &meter,
        );
        let _ = fs::remove_file(&fetched);
        result?;
    } else {
        let meter = Meter::new(control, "copy", format!("Copying {shown}"), (from, half))?;
        transfer::fetch(conn, source, dest, &meter)?;
        fs::set_permissions(dest, fs::Permissions::from_mode(0o600)).map_err(|error| {
            Error::Hypervisor(format!("could not prepare {}: {error}", dest.display()))
        })?;
        if let Some(entry) = expected {
            // Reading the copy checks both the package and the copy.
            let meter = Meter::new(control, "verify", format!("Checking {shown}"), (half, to))?;
            require_checksum(dest, entry, &meter)?;
        }
    }
    let size = (disk.capacity_bytes > 0).then_some(disk.capacity_bytes);
    check_image(dest, disk.dest_format, size, control)
}

fn require_checksum(path: &Path, entry: &ManifestFile, meter: &Meter) -> Result<()> {
    if transfer::sha256(path, meter)? == entry.sha256 {
        Ok(())
    } else {
        Err(Error::InvalidConfig(format!(
            "{} does not have the checksum that was written at the export, so it is damaged. Copy the package again",
            entry.file
        )))
    }
}

/// Use the disks where they are. Only the firmware variables are created.
fn in_place(plan: Plan, control: &dyn OperationControl) -> Result<Prepared> {
    let mut xml = plan.review.sanitized_xml.clone();
    let mut loose = Vec::new();
    let result = (|| {
        for (index, disk) in plan.review.disks.iter().enumerate() {
            let shown = format!("disk {} of {}", index + 1, plan.review.disks.len());
            let meter = Meter::new(control, "verify", format!("Checking {shown}"), (5, 80))?;
            if let Some((_, entry)) = plan
                .checksums
                .iter()
                .find(|(path, _)| *path == disk.source_path)
            {
                require_checksum(Path::new(&disk.source_path), entry, &meter)?;
            }
            xml = replace_disk_path(
                &xml,
                &disk.source_path,
                &disk.source_path,
                driver_type(disk.dest_format),
            )?;
        }
        for (from, _, original) in &plan.extra {
            xml = xml.replace(&escape(original), &escape(&from.display().to_string()));
        }
        let Nvram::From { file, template } = &plan.nvram else {
            return Ok(());
        };
        let folder = plan
            .review
            .disks
            .first()
            .and_then(|disk| Path::new(&disk.dest_path).parent())
            .filter(|dir| transfer::is_writable_folder(dir));
        match folder {
            Some(dir) => {
                let dest = dir.join(format!("{}_VARS.fd", plan.review.name));
                let meter = Meter::new(control, "copy", "Copying firmware variables", (80, 85))?;
                copy_small(file, &dest, PRIVATE, &meter)?;
                loose.push(dest.clone());
                xml = rewrite_nvram(
                    &xml,
                    &template.display().to_string(),
                    &dest.display().to_string(),
                );
            }
            // libvirt creates the file from the template at the first start.
            None => xml = strip_nvram(&xml),
        }
        check_cancelled(
            control,
            "import cancelled before defining the virtual machine",
        )
    })();
    if let Err(error) = result {
        for file in &loose {
            let _ = fs::remove_file(file);
        }
        return Err(error);
    }
    Ok(Prepared {
        review: plan.review,
        xml,
        folder: None,
        loose,
        start_networks: plan.start_networks,
    })
}

// ---------------------------------------------------------------- define ---

/// Define the machine and check it. After a failure nothing stays defined, and
/// the finished files are kept for the next attempt.
pub fn finish(
    conn: &Connect,
    prepared: Prepared,
    control: &dyn OperationControl,
) -> Result<ImportOutcome> {
    let review = &prepared.review;
    report(control, "define", "Defining the virtual machine…", 92);
    let mut notes = Vec::new();
    let result = define(conn, &prepared, control, &mut notes);
    let summary = match result {
        Ok(summary) => summary,
        Err(error) => {
            for file in &prepared.loose {
                let _ = fs::remove_file(file);
            }
            return Err(match &prepared.folder {
                Some(dir) => keep_note(error, dir, review.disks.len()),
                None => error,
            });
        }
    };
    if let Some(dir) = &prepared.folder {
        let _ = fs::remove_file(dir.join(JOURNAL));
        // So that storage views list the new files.
        for (name, root) in all_pools(conn) {
            if dir.starts_with(&root) {
                if let Ok(pool) = if_absent(|| conn.lookup_storage_pool_by_name(&name)) {
                    if pool.is_active().unwrap_or(false) {
                        let _ = refresh_storage_pool(&pool);
                    }
                }
            }
        }
    }
    notes.extend(review.changes.iter().cloned());
    notes.extend(review.warnings.iter().cloned());
    report(control, "done", "Import completed and checked.", 100);
    Ok(ImportOutcome {
        summary,
        disk_paths: review
            .disks
            .iter()
            .map(|disk| disk.dest_path.clone())
            .collect(),
        notes,
    })
}

fn define(
    conn: &Connect,
    prepared: &Prepared,
    control: &dyn OperationControl,
    notes: &mut Vec<String>,
) -> Result<veyron_core::vm::state::VmSummary> {
    let review = &prepared.review;
    // Something may have been created during the copies. libvirt would replace
    // a machine with the same UUID without a question.
    for taken in [
        if_absent(|| conn.lookup_domain_by_name(&review.name)).is_ok(),
        if_absent(|| conn.lookup_domain_by_uuid_string(&review.uuid)).is_ok(),
    ] {
        if taken {
            return Err(Error::AlreadyExists(format!(
                "a virtual machine named {} or with UUID {} was created in the meantime",
                review.name, review.uuid
            )));
        }
    }
    for name in &prepared.start_networks {
        let started = if_absent(|| conn.lookup_network_by_name(name)).and_then(|network| {
            if network.is_active()? {
                Ok(())
            } else {
                network.create()
            }
        });
        if let Err(error) = started {
            notes.push(format!(
                "The virtual network {name} could not be started ({}). Start it in the network window before the machine.",
                error.message()
            ));
        }
    }
    let domain = conn
        .define_domain_xml_flags(&prepared.xml, sys::VIR_DOMAIN_DEFINE_VALIDATE)
        .or_else(|_| conn.define_domain_xml(&prepared.xml))
        .map_err(|err| map_virt_error(err, "define imported virtual machine"))?;
    report(control, "verify", "Checking the virtual machine…", 96);
    match verify(conn, &domain, review) {
        Ok(summary) => {
            notes.insert(
                0,
                format!(
                    "Checked: the definition, {} disk(s), the firmware, and that QEMU accepts the configuration. The machine was not started.",
                    review.disks.len()
                ),
            );
            Ok(summary)
        }
        Err(error) => {
            let _ = domain
                .undefine_flags(sys::VIR_DOMAIN_UNDEFINE_KEEP_NVRAM)
                .or_else(|_| domain.undefine());
            Err(Error::Hypervisor(format!(
                "the imported machine did not pass the final check and was removed again: {}",
                detail(&error)
            )))
        }
    }
}

fn wrong<T>(text: String) -> Result<T> {
    Err(Error::InvalidConfig(text))
}

/// Read the machine back from libvirt and check everything its start needs.
fn verify(
    conn: &Connect,
    domain: &Domain,
    review: &ImportReview,
) -> Result<veyron_core::vm::state::VmSummary> {
    let xml = inactive_xml(domain)?;
    let summary = summary_from_domain(domain)?;
    if summary.name != review.name || !summary.id.as_str().eq_ignore_ascii_case(&review.uuid) {
        return wrong("libvirt stored another name or UUID".into());
    }
    if domain.is_active().unwrap_or(false) {
        return wrong("the machine is already running".into());
    }
    let mut stored = Vec::new();
    map_disks(&xml, |block| {
        if let Some(path) = disk_file(block) {
            let disk = parse_disk(block);
            let format = open_tag(block, "<driver ")
                .and_then(|range| attr_value(&block[range], "type"))
                .unwrap_or_else(|| "raw".into());
            match access(&path) {
                Access::Missing => return wrong(format!("disk {path} does not exist")),
                Access::Direct if disk.device == "disk" => {
                    image_info(&path, Some(&format))?;
                }
                _ => {}
            }
            stored.push(path);
        }
        Ok(None)
    })?;
    if let Some(disk) = review
        .disks
        .iter()
        .find(|disk| !stored.contains(&disk.dest_path))
    {
        return wrong(format!("the machine does not use {}", disk.dest_path));
    }
    if let Some(nvram) = crate::firmware::existing_nvram_path(&xml).map(|path| unescape(&path)) {
        let folder = Path::new(&review.destination);
        if !review.destination.is_empty()
            && Path::new(&nvram).starts_with(folder)
            && !Path::new(&nvram).is_file()
        {
            return wrong(format!("the firmware variables {nvram} do not exist"));
        }
    }
    // libvirt builds the QEMU command line without running it, which finds
    // devices and options that this QEMU does not support.
    if conn
        .driver_type()
        .is_ok_and(|kind| kind.eq_ignore_ascii_case("QEMU"))
    {
        // For a network interface it would create a real device, so the
        // interfaces, which were checked before, are left out.
        let dry = remove_elements(&xml, "interface");
        conn.domain_xml_to_native("qemu-argv", &dry, 0)
            .map_err(|error| map_virt_error(error, "build the QEMU command"))?;
    }
    Ok(summary)
}

// --------------------------------------------------------------- discard ---

/// Delete the files of an unfinished import or export, and nothing else.
pub fn discard(conn: &Connect, folder: &str) -> Result<()> {
    let dir = Path::new(folder.trim());
    if is_partial_export(dir) {
        return fs::remove_dir_all(dir).map_err(|error| {
            Error::Hypervisor(format!("could not delete {}: {error}", dir.display()))
        });
    }
    let journal = Journal::read(dir).ok_or_else(|| {
        Error::NotFound(format!(
            "{} contains no unfinished import or export",
            dir.display()
        ))
    })?;
    for file in &journal.files {
        let path = dir.join(file).display().to_string();
        if let Some((owner, _)) = volume_used_by_any_domain(conn, &path)? {
            return Err(Error::InvalidState(format!(
                "{path} is used by {owner}, so nothing was deleted"
            )));
        }
    }
    remove_created(conn, dir, &journal)
}

fn remove_created(conn: &Connect, dir: &Path, journal: &Journal) -> Result<()> {
    let mut names = journal.files.clone();
    names.push(JOURNAL.into());
    for name in names {
        // A name is never a path, whatever the record says.
        if Path::new(&name).file_name() != Some(std::ffi::OsStr::new(&name)) {
            continue;
        }
        let path = dir.join(&name);
        for path in [
            transfer::part_of(&path),
            path.with_extension("fetched"),
            path,
        ] {
            match fs::remove_file(&path) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                    return Err(Error::Hypervisor(format!(
                        "could not delete {}: {error}",
                        path.display()
                    )));
                }
                _ => {}
            }
        }
    }
    if journal.created_folder && fs::remove_dir(dir).is_err() {
        // The parent belongs to root. libvirt deletes only an empty folder.
        let empty = fs::read_dir(dir).is_ok_and(|mut files| files.next().is_none());
        for (name, root) in all_pools(conn) {
            if empty && dir.parent() == Some(root.as_path()) {
                let pool = find_pool(conn, &name)?;
                refresh_storage_pool(&pool)?;
                let folder = dir.file_name().unwrap_or_default().to_string_lossy();
                if let Ok(volume) = if_absent(|| pool.lookup_storage_vol_by_name(&folder)) {
                    let _ = volume.delete(0);
                }
            }
        }
    }
    Ok(())
}
