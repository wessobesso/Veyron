//! Helpers that imports, exports, and clones share: rewriting definitions,
//! looking at images, and running copy tools.

use std::collections::HashSet;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use veyron_core::error::{Error, Result};
use veyron_core::ids::VmId;
use veyron_core::portability::{ImageFormat, OperationControl, OperationProgress};
use veyron_core::vm::config::{DiskFormat, FirmwareKind};
use veyron_core::vm::state::VmSummary;
use virt::connect::Connect;
use virt::domain::Domain;
use virt::sys;

use crate::domain_xml::escape;
use crate::error::map_virt_error;
use crate::firmware::existing_nvram_path;
use crate::report::if_absent;
use crate::state::map_domain_state;
use crate::storage::{pool_directory, resolve_pool_by_name};
use crate::xml::ParsedDomain;

const LIST_FLAGS: sys::virConnectListAllDomainsFlags =
    sys::VIR_CONNECT_LIST_DOMAINS_ACTIVE | sys::VIR_CONNECT_LIST_DOMAINS_INACTIVE;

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

/// Rewrite each `<disk>` element. `None` removes the element.
pub(crate) fn map_disks(
    xml: &str,
    mut change: impl FnMut(&str) -> Result<Option<String>>,
) -> Result<String> {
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
pub(crate) fn without_source(block: &str, open: std::ops::Range<usize>) -> String {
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

/// Empty the drive that holds `path`.
pub(crate) fn eject(xml: &str, path: &str) -> Result<String> {
    map_disks(xml, |block| {
        Ok(Some(match open_tag(block, "<source") {
            Some(source) if disk_file(block).as_deref() == Some(path) => {
                without_source(block, source)
            }
            _ => block.to_string(),
        }))
    })
}

pub(crate) fn inspect_format(path: &str) -> (ImageFormat, u64) {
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

pub(crate) fn sanitize_export_xml(xml: &str, nvram_placeholder: Option<&str>) -> String {
    let mut updated = strip_passwords(xml);
    updated = strip_tpm_state(&updated);
    if let Some(placeholder) = nvram_placeholder {
        if existing_nvram_path(&updated).is_some() {
            updated = rewrite_nvram_path_only(&updated, placeholder);
            if nvram_template(&updated).is_some_and(|template| {
                crate::secure_boot::is_own_template(std::path::Path::new(&template))
            }) {
                updated = strip_attr(&updated, "template");
            }
        }
    } else {
        updated = strip_nvram(&updated);
    }
    updated
}

pub(crate) fn sanitize_import_xml(xml: &str) -> String {
    // PCI addresses name other hardware on another computer.
    crate::gpu_xml::without_host_pci(&strip_tpm_state(&strip_passwords(xml)))
}

pub(crate) fn strip_passwords(xml: &str) -> String {
    let mut updated = xml.to_string();
    for attr in ["passwd", "password"] {
        updated = strip_attr(&updated, attr);
    }
    updated
}

pub(crate) fn strip_attr(xml: &str, attr: &str) -> String {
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

pub(crate) fn strip_tpm_state(xml: &str) -> String {
    let mut updated = xml.to_string();
    for needle in ["source path=", "source dir="] {
        if updated.contains("<tpm") {
            let _ = needle;
        }
    }
    updated = remove_elements(&updated, "encryption");
    updated
}

pub(crate) fn strip_nvram(xml: &str) -> String {
    remove_elements(xml, "nvram")
}

pub(crate) fn rewrite_nvram(xml: &str, template: &str, path: &str) -> String {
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

pub(crate) fn rewrite_nvram_path_only(xml: &str, placeholder: &str) -> String {
    if let Some(current) = existing_nvram_path(xml) {
        xml.replacen(&current, placeholder, 1)
    } else {
        xml.to_string()
    }
}

/// Remove every element with this name, together with what it contains.
pub(crate) fn remove_elements(xml: &str, tag: &str) -> String {
    let mut kept = String::with_capacity(xml.len());
    let mut depth = 0_usize;
    let mut rest = xml;
    while let Some(start) = rest.find('<') {
        if depth == 0 {
            kept.push_str(&rest[..start]);
        }
        let from = &rest[start..];
        let end = from.find('>').map_or(from.len(), |end| end + 1);
        let markup = &from[..end];
        let name = |text: &str| {
            text.strip_prefix(tag).is_some_and(|after| {
                after.starts_with(|next: char| next == '>' || next == '/' || next.is_whitespace())
            })
        };
        if markup.strip_prefix("</").is_some_and(name) {
            depth = depth.saturating_sub(1);
        } else if markup.strip_prefix('<').is_some_and(name) {
            if !markup.ends_with("/>") {
                depth += 1;
            }
        } else if depth == 0 {
            kept.push_str(markup);
        }
        rest = &from[end..];
    }
    if depth == 0 {
        kept.push_str(rest);
    }
    kept
}

/// The package a definition belongs to. A file dialog can pick only the
/// `domain.xml` of a package, not its folder.
pub(crate) fn package_of_definition(path: &str) -> Option<String> {
    let path = Path::new(path);
    let dir = path.parent()?;
    (path.is_file()
        && path.file_name()? == "domain.xml"
        && dir.join("metadata.json").is_file()
        && dir.join("disks").is_dir())
    .then(|| dir.display().to_string())
}

pub(crate) fn find_package_xml(dir: &Path) -> Result<PathBuf> {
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

pub(crate) fn resolve_disk_path(source: &str, disk: &str) -> String {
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

pub(crate) fn require_domain_xml(xml: &str) -> Result<()> {
    if !xml.contains("<domain") {
        return Err(Error::InvalidConfig(
            "the selected file is not a libvirt domain definition".into(),
        ));
    }
    Ok(())
}

pub(crate) fn disk_file_name(source: &str, format: DiskFormat, index: usize) -> String {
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

pub(crate) fn firmware_label(kind: FirmwareKind) -> &'static str {
    match kind {
        FirmwareKind::Bios => "BIOS",
        FirmwareKind::Uefi => "UEFI",
        FirmwareKind::UefiSecureBoot => "UEFI with Secure Boot",
    }
}

pub(crate) fn parse_virtual_size(text: &str) -> Option<u64> {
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
pub(crate) fn replace_disk_path(
    xml: &str,
    source: &str,
    target: &str,
    format: &str,
) -> Result<String> {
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

pub(crate) fn open_tag(block: &str, tag: &str) -> Option<std::ops::Range<usize>> {
    let start = block.find(tag)?;
    let end = start + block[start..].find('>')? + 1;
    Some(start..end)
}

pub(crate) fn disk_file(block: &str) -> Option<String> {
    attr_value(&block[open_tag(block, "<source ")?], "file").map(|path| {
        path.replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&apos;", "'")
            .replace("&quot;", "\"")
            .replace("&amp;", "&")
    })
}

pub(crate) fn rewrite_disk_block(block: &str, target: &str, format: &str) -> String {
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
pub(crate) fn resolve_disk_references(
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

pub(crate) fn driver_type(format: DiskFormat) -> &'static str {
    match format {
        DiskFormat::Qcow2 => "qcow2",
        DiskFormat::Raw | DiskFormat::Iso => "raw",
    }
}

pub(crate) fn replace_first_child(xml: &str, tag: &str, value: &str) -> String {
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

pub(crate) fn extract_macs(xml: &str) -> Vec<String> {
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

pub(crate) fn replace_macs(xml: &str, macs: &[String]) -> String {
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

pub(crate) fn existing_macs(conn: &Connect) -> Result<HashSet<String>> {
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

pub(crate) fn first_loader(xml: &str) -> Option<String> {
    let start = xml.find("<loader")?;
    let block = &xml[start..];
    let open_end = block.find('>')?;
    let rest = &block[open_end + 1..];
    let end = rest.find("</loader>")?;
    Some(rest[..end].trim().to_string())
}

pub(crate) fn nvram_template(xml: &str) -> Option<String> {
    let start = xml.find("<nvram")?;
    let block = &xml[start..];
    let open_end = block.find('>')?;
    attr_value(&block[..open_end], "template")
}

pub(crate) fn attr_value(open: &str, attr: &str) -> Option<String> {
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

pub(crate) fn lookup_domain(conn: &Connect, id: &VmId) -> Result<Domain> {
    if_absent(|| conn.lookup_domain_by_uuid_string(id.as_str()))
        .or_else(|_| conn.lookup_domain_by_name(id.as_str()))
        .map_err(|err| map_virt_error(err, &format!("lookup {}", id.as_str())))
}

pub(crate) fn inactive_xml(domain: &Domain) -> Result<String> {
    domain
        .xml_desc(sys::VIR_DOMAIN_XML_INACTIVE)
        .or_else(|_| domain.xml_desc(0))
        .map_err(|err| map_virt_error(err, "read inactive domain XML"))
}

pub(crate) fn summary_from_domain(domain: &Domain) -> Result<VmSummary> {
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
        reason: Default::default(),
    })
}

pub(crate) fn report(control: &dyn OperationControl, stage: &str, message: &str, percent: u8) {
    control.report(OperationProgress {
        stage: stage.into(),
        message: message.into(),
        percent,
        finished: percent >= 100,
        error: None,
    });
}

pub(crate) fn check_cancelled(control: &dyn OperationControl, message: &str) -> Result<()> {
    if control.cancelled() {
        Err(Error::Interrupted(message.into()))
    } else {
        Ok(())
    }
}

/// The text of an error without the prefix of its kind, to put it into another.
pub(crate) fn detail(error: &Error) -> String {
    match error {
        Error::InvalidConfig(text)
        | Error::ConnectionFailed(text)
        | Error::PermissionDenied(text)
        | Error::NotFound(text)
        | Error::Hypervisor(text)
        | Error::AlreadyExists(text)
        | Error::InvalidState(text) => text.clone(),
        other => other.to_string(),
    }
}

pub(crate) fn chipset_name(parsed: &ParsedDomain) -> &'static str {
    match parsed.chipset {
        veyron_core::vm::config::Chipset::Q35 => "q35",
        veyron_core::vm::config::Chipset::I440fx => "i440fx",
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::import::{check_package_disk, discard, import_vm, inspect_import};
    use crate::package::{boot_disk_target, export_vm, plan_export, verify_self_contained};
    use std::os::unix::fs::MetadataExt;
    use veyron_core::portability::{
        validate_new_file, CancelAfter, ExportDiskChoice, ExportKind, ExportRequest,
        ImportInspectRequest, NoopControl,
    };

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
                passthrough: Vec::new(),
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
            import_vm(&guest.conn, &request, &CancelAfter::new(3)).expect_err("cancelled import");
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
        // The definition names a file that is only a folder.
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
    fn elements_are_removed_with_everything_inside() {
        let xml = "<a><b x='1'><c/><b><d/></b></b><bc/><b/>text</a>";
        assert_eq!(remove_elements(xml, "b"), "<a><bc/>text</a>");
        assert_eq!(remove_elements(xml, "e"), xml);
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
        assert!(outcome.checked.contains("1 disk(s)"), "{}", outcome.checked);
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

    /// Cancels as soon as the progress says `0`.
    struct CancelAt(&'static str, std::sync::atomic::AtomicBool);

    impl CancelAt {
        fn new(text: &'static str) -> Self {
            Self(text, false.into())
        }
    }

    impl OperationControl for CancelAt {
        fn cancelled(&self) -> bool {
            self.1.load(std::sync::atomic::Ordering::SeqCst)
        }

        fn report(&self, progress: OperationProgress) {
            if progress.message.contains(self.0) {
                self.1.store(true, std::sync::atomic::Ordering::SeqCst);
            }
        }
    }

    /// Identity and time of a file, which a second copy would change.
    fn written(path: &Path) -> (u64, i64, i64) {
        let facts = fs::metadata(path).unwrap();
        (facts.ino(), facts.mtime(), facts.mtime_nsec())
    }

    #[test]
    fn session_interrupted_export_continues_and_cannot_be_imported() {
        let Some(guest) = TestDomain::define("resume-export") else {
            return;
        };
        let request = guest.export(None);
        let error = export_vm(&guest.conn, &request, &CancelAt::new("Copying disk 2"))
            .expect_err("cancelled");
        assert!(matches!(error, Error::Interrupted(_)), "{error}");
        assert!(error.to_string().contains("1 finished disk"), "{error}");
        let out = guest.dir.join("out");
        let partial = out.join(format!("{}-export.partial", guest.names[0]));
        let first = fs::read_dir(partial.join("disks"))
            .unwrap()
            .flatten()
            .map(|entry| entry.path())
            .collect::<Vec<_>>();
        assert_eq!(first.len(), 1, "{first:?}");
        let before = written(&first[0]);

        // It is refused, also when it is renamed to look complete.
        let message = |path: &Path| {
            inspect_import(
                &guest.conn,
                &guest
                    .import(path.to_str().unwrap(), DiskFormat::Qcow2)
                    .inspect,
            )
            .expect_err("incomplete")
            .to_string()
        };
        assert!(message(&partial).contains("never finished"));
        let renamed = out.join("looks-complete");
        fs::rename(&partial, &renamed).unwrap();
        assert!(message(&renamed).contains("never finished"));
        fs::rename(&renamed, &partial).unwrap();

        let outcome = export_vm(&guest.conn, &request, &NoopControl).expect("continued");
        assert!(!partial.exists());
        let same = Path::new(&outcome.package_path)
            .join("disks")
            .join(first[0].file_name().unwrap());
        assert_eq!(written(&same), before, "the finished disk was copied again");

        // Another export does not replace the first one.
        let second = export_vm(&guest.conn, &request, &NoopControl).expect("second");
        assert!(second.package_path.ends_with("-export-2"));
    }

    #[test]
    fn session_changed_disks_are_exported_again() {
        let Some(guest) = TestDomain::define("changed-export") else {
            return;
        };
        let request = guest.export(None);
        export_vm(&guest.conn, &request, &CancelAt::new("Copying disk 3")).expect_err("cancelled");
        fs::write(guest.dir.join("data.raw"), vec![0x33; 2 << 20]).unwrap();
        let outcome = export_vm(&guest.conn, &request, &NoopControl).expect("continued");
        let copy = Path::new(&outcome.package_path).join("disks/data-1.img");
        assert!(fs::read(copy).unwrap().iter().all(|byte| *byte == 0x33));
        // Discarding an unfinished export deletes only that export.
        export_vm(&guest.conn, &request, &CancelAt::new("Copying disk 2")).expect_err("cancelled");
        let partial = guest
            .dir
            .join("out")
            .join(format!("{}-export.partial", guest.names[0]));
        discard(&guest.conn, partial.to_str().unwrap()).unwrap();
        assert!(!partial.exists() && Path::new(&outcome.package_path).is_dir());
        assert!(discard(&guest.conn, &outcome.package_path).is_err());
        assert!(guest.dir.join("data.raw").is_file());
    }

    #[test]
    fn session_exports_need_every_disk_and_a_machine_that_is_off() {
        let Some(guest) = TestDomain::define("missing-disk") else {
            return;
        };
        let request = guest.export(None);
        fs::remove_file(guest.dir.join("data.raw")).unwrap();
        let error = export_vm(&guest.conn, &request, &NoopControl).expect_err("missing disk");
        assert!(matches!(error, Error::NotFound(_)), "{error}");
        assert!(error.to_string().contains("data.raw"), "{error}");
        assert!(!guest.dir.join("out").exists());
        // A damaged image is noticed before the export counts as complete.
        fs::write(guest.dir.join("data.raw"), b"x").unwrap();
        fs::write(guest.dir.join("system.qcow2"), b"not an image").unwrap();
        let error = export_vm(&guest.conn, &request, &NoopControl).expect_err("damaged disk");
        assert!(error.to_string().contains("system.qcow2"), "{error}");
        assert!(!guest.dir.join("out").exists());
    }

    #[test]
    fn session_damaged_packages_are_refused() {
        let Some(guest) = TestDomain::define("damaged") else {
            return;
        };
        let package = PathBuf::from(
            export_vm(&guest.conn, &guest.export(None), &NoopControl)
                .unwrap()
                .package_path,
        );
        let request = guest.import(package.to_str().unwrap(), DiskFormat::Raw);
        let disk = package.join("disks/data-1.img");
        let good = fs::read(&disk).unwrap();

        // Same size, other contents: only the checksum shows it.
        let mut bad = good.clone();
        bad[1 << 20] ^= 1;
        fs::write(&disk, &bad).unwrap();
        assert!(inspect_import(&guest.conn, &request.inspect).is_ok());
        let error = import_vm(&guest.conn, &request, &NoopControl).expect_err("damaged");
        assert!(error.to_string().contains("checksum"), "{error}");
        assert!(guest
            .conn
            .lookup_domain_by_name(&request.inspect.name)
            .is_err());

        let message = || {
            inspect_import(&guest.conn, &request.inspect)
                .expect_err("incomplete")
                .to_string()
        };
        fs::write(&disk, &good[1..]).unwrap();
        assert!(message().contains("instead of"));
        fs::remove_file(&disk).unwrap();
        assert!(message().contains("is missing"));
        fs::write(&disk, &good).unwrap();
        let definition = package.join("domain.xml");
        let xml = fs::read_to_string(&definition).unwrap();
        fs::write(&definition, xml.replace("65536", "65537")).unwrap();
        assert!(message().contains("domain.xml"));
        fs::write(&definition, &xml).unwrap();
        fs::remove_file(package.join("manifest.json")).unwrap();
        assert!(message().contains("manifest.json"));

        // A package of version 0.1.1 had neither. It still works.
        let metadata = package.join("metadata.json");
        let old = fs::read_to_string(&metadata)
            .unwrap()
            .replace("\"format_version\": 2", "\"format_version\": 0");
        fs::write(&metadata, old).unwrap();
        // Without the manifest it counts as another source.
        let mut request = request.clone();
        request.inspect.destination_dir = guest.dir.join("older").display().to_string();
        let review = inspect_import(&guest.conn, &request.inspect).expect("older package");
        assert!(review.can_import(), "{:?}", review.problems);
        assert!(review
            .warnings
            .iter()
            .any(|line| line.contains("no checksums")));
    }

    #[test]
    fn session_interrupted_import_continues_with_finished_disks() {
        let Some(mut guest) = TestDomain::define("resume-import") else {
            return;
        };
        let package = export_vm(&guest.conn, &guest.export(None), &NoopControl)
            .unwrap()
            .package_path;
        let mut request = guest.import(&package, DiskFormat::Qcow2);
        let target = guest.dir.join("in/new");
        request.inspect.destination_dir = target.display().to_string();
        let first_review = inspect_import(&guest.conn, &request.inspect).unwrap();
        assert!(first_review.completed.is_empty());
        assert!(!target.exists(), "a review must not create anything");
        let error = import_vm(&guest.conn, &request, &CancelAt::new("Converting disk 2"))
            .expect_err("cancelled");
        assert!(error.to_string().contains("1 finished disk"), "{error}");
        let first = PathBuf::from(&first_review.disks[0].dest_path);
        let before = written(&first);
        fs::write(target.join("own-notes.txt"), "keep").unwrap();

        let review = inspect_import(&guest.conn, &request.inspect).unwrap();
        assert!(
            review.can_import(),
            "{:?} {:?}",
            review.conflicts,
            review.problems
        );
        assert_eq!(review.completed.len(), 1);
        assert!(review.disks[0].done && !review.disks[1].done);
        assert_eq!(review.uuid, first_review.uuid);
        assert_eq!(review.mac_addresses, first_review.mac_addresses);

        // Another source must not continue in the same folder.
        let other = guest.dir.join("other.raw");
        fs::write(&other, vec![1; 1 << 20]).unwrap();
        let mut foreign = guest.import(other.to_str().unwrap(), DiskFormat::Raw);
        foreign.inspect.destination_dir = target.display().to_string();
        let foreign = inspect_import(&guest.conn, &foreign.inspect).unwrap();
        assert!(
            foreign.problems[0].contains("unfinished import"),
            "{:?}",
            foreign.problems
        );

        // Discarding removes what the import made, and nothing else.
        discard(&guest.conn, target.to_str().unwrap()).unwrap();
        assert_eq!(fs::read_dir(&target).unwrap().count(), 1);
        import_vm(&guest.conn, &request, &CancelAt::new("Converting disk 2"))
            .expect_err("cancelled again");
        assert_ne!(written(&first), before);
        let before = written(&first);

        let imported = import_vm(&guest.conn, &request, &NoopControl).expect("continued");
        guest.names.push(imported.summary.name.clone());
        assert_eq!(
            written(&first),
            before,
            "the finished disk was copied again"
        );
        assert_eq!(imported.summary.id.as_str(), first_review.uuid);
        assert!(!target.join(".veyron-import.json").exists());
        assert!(target.join("own-notes.txt").exists());
        assert_eq!(
            guest
                .assert_disks_match_definition(&imported.summary.name)
                .len(),
            3
        );
    }

    #[test]
    fn session_identity_is_kept_unless_it_is_in_use() {
        let Some(mut guest) = TestDomain::define("identity") else {
            return;
        };
        let original = guest.conn.lookup_domain_by_name(&guest.names[0]).unwrap();
        let xml = inactive_xml(&original).unwrap();
        let uuid = original.uuid_string().unwrap();
        let macs = extract_macs(&xml);
        let package = export_vm(&guest.conn, &guest.export(None), &NoopControl)
            .unwrap()
            .package_path;
        let mut request = guest.import(&package, DiskFormat::Qcow2);
        request.inspect.generate_new_identity = false;
        request.inspect.name = String::new();
        let review = inspect_import(&guest.conn, &request.inspect).unwrap();
        assert!(review.can_import(), "{:?}", review.conflicts);
        assert_eq!(review.name, format!("{}-2", guest.names[0]));
        assert_ne!(review.uuid, uuid);
        assert_ne!(review.mac_addresses, macs);
        assert!(review.changes.iter().any(|line| line.contains("UUID")));
        // A name that the user chose is never changed silently.
        request.inspect.name = guest.names[0].clone();
        let taken = inspect_import(&guest.conn, &request.inspect).unwrap();
        assert_eq!(taken.conflicts[0].kind, "name");

        original.undefine().unwrap();
        request.inspect.name = String::new();
        let imported = import_vm(&guest.conn, &request, &NoopControl).expect("import");
        assert_eq!(imported.summary.id.as_str(), uuid);
        let domain = guest.conn.lookup_domain_by_name(&guest.names[0]).unwrap();
        assert_eq!(extract_macs(&inactive_xml(&domain).unwrap()), macs);
        guest.names.push(imported.summary.name);
    }

    #[test]
    fn session_firmware_and_tpm_survive_a_round_trip() {
        let Some(mut guest) = TestDomain::define("firmware") else {
            return;
        };
        let Ok(Some(files)) = crate::firmware::resolve_firmware(FirmwareKind::UefiSecureBoot)
        else {
            return;
        };
        if !Path::new("/usr/bin/swtpm").is_file() {
            return;
        }
        let domain = guest.conn.lookup_domain_by_name(&guest.names[0]).unwrap();
        let vars = guest.dir.join("own_VARS.fd");
        let mut own = fs::read(&files.vars_template).unwrap();
        let last = own.len() - 1;
        own[last] = 0x42;
        fs::write(&vars, &own).unwrap();
        let xml = inactive_xml(&domain)
            .unwrap()
            .replace(
                "</type>",
                &format!(
                    "</type><loader readonly='yes' secure='yes' type='pflash'>{}</loader>\
                     <nvram template='{}'>{}</nvram>",
                    files.loader.display(),
                    files.vars_template.display(),
                    vars.display()
                ),
            )
            .replace("<devices>", "<features><acpi/><smm state='on'/></features><devices><tpm model='tpm-crb'><backend type='emulator' version='2.0'/></tpm>");
        guest
            .conn
            .define_domain_xml(&xml)
            .expect("define with firmware");

        let outcome = export_vm(&guest.conn, &guest.export(None), &NoopControl).unwrap();
        let package = Path::new(&outcome.package_path);
        assert_eq!(fs::read(package.join("nvram/vars.fd")).unwrap(), own);
        let mut request = guest.import(&outcome.package_path, DiskFormat::Qcow2);
        let review = inspect_import(&guest.conn, &request.inspect).unwrap();
        assert_eq!(review.firmware, "UEFI with Secure Boot");
        assert!(review.changes.iter().any(|line| line.contains("restored")));
        assert!(review
            .warnings
            .iter()
            .any(|line| line.contains("BitLocker")));
        let imported = import_vm(&guest.conn, &request, &NoopControl).expect("import");
        guest.names.push(imported.summary.name.clone());
        let copy = guest
            .conn
            .lookup_domain_by_name(&imported.summary.name)
            .unwrap();
        let xml = inactive_xml(&copy).unwrap();
        let nvram = existing_nvram_path(&xml).unwrap();
        assert!(
            nvram.starts_with(guest.dir.join("in").to_str().unwrap()),
            "{nvram}"
        );
        assert_eq!(fs::read(&nvram).unwrap(), own);
        assert!(
            xml.contains("secure='yes'") && xml.contains("<smm state='on'"),
            "{xml}"
        );
        assert!(xml.contains("<tpm model='tpm-crb'>"), "{xml}");

        // Variables of another firmware size are not usable here.
        fs::write(package.join("nvram/vars.fd"), b"short").unwrap();
        fs::remove_file(package.join("manifest.json")).unwrap();
        let metadata = package.join("metadata.json");
        let old = fs::read_to_string(&metadata)
            .unwrap()
            .replace("\"format_version\": 2", "\"format_version\": 0");
        fs::write(&metadata, old).unwrap();
        request.inspect.name.push_str("-fresh");
        let review = inspect_import(&guest.conn, &request.inspect).unwrap();
        assert!(
            review
                .changes
                .iter()
                .any(|line| line.contains("another firmware variant")),
            "{:?}",
            review.changes
        );
    }

    #[test]
    fn session_pool_imports_get_a_folder_of_their_own() {
        let Some(mut guest) = TestDomain::define("pool") else {
            return;
        };
        let root = guest.dir.join("pool");
        fs::create_dir_all(&root).unwrap();
        let pool_name = format!("{}-pool", guest.names[0]);
        let pool = guest
            .conn
            .create_storage_pool_xml(
                &format!(
                    "<pool type='dir'><name>{pool_name}</name><target><path>{}</path></target></pool>",
                    root.display()
                ),
                0,
            )
            .expect("temporary pool");
        let package = export_vm(&guest.conn, &guest.export(None), &NoopControl)
            .unwrap()
            .package_path;
        let mut request = guest.import(&package, DiskFormat::Qcow2);
        request.inspect.pool = pool_name;
        request.inspect.destination_dir = String::new();
        let name = request.inspect.name.clone();
        let review = inspect_import(&guest.conn, &request.inspect);
        // The folder of the pool itself means the same as naming no folder.
        let mut same = request.inspect.clone();
        same.destination_dir = root.display().to_string();
        let same = inspect_import(&guest.conn, &same);
        // Someone else's files are never touched.
        fs::create_dir(root.join(format!("{name}-import"))).unwrap();
        fs::write(root.join(format!("{name}-import/theirs")), "x").unwrap();
        let next = inspect_import(&guest.conn, &request.inspect);
        let imported = import_vm(&guest.conn, &request, &NoopControl);

        // What an import does where the folder of the pool belongs to root.
        let folder = crate::transfer::create_pool_folder(&pool, "made by libvirt");
        let made = fs::metadata(root.join("made by libvirt")).map(|facts| facts.uid());
        let fetched = guest.dir.join("fetched");
        let meter = crate::transfer::Meter::new(&NoopControl, "copy", "Reading", (0, 1)).unwrap();
        let inside = root.join("inside.raw");
        fs::copy(guest.dir.join("data.raw"), &inside).unwrap();
        let _ = pool.refresh(0);
        let download = crate::transfer::download(&guest.conn, &inside, &fetched, &meter);
        let _ = pool.destroy();
        // Without a pool, libvirt gets a temporary one that is gone afterwards.
        let elsewhere = guest.dir.join("elsewhere");
        let pools = || guest.conn.list_all_storage_pools(0).unwrap().len();
        let before = pools();
        let outside = guest.dir.join("out");
        fs::copy(&inside, outside.join("lonely.raw")).unwrap();
        let lonely =
            crate::transfer::download(&guest.conn, &outside.join("lonely.raw"), &elsewhere, &meter);
        let after = pools();

        let expected = root.join(format!("{name}-import")).display().to_string();
        assert_eq!(review.unwrap().destination, expected);
        assert_eq!(same.unwrap().destination, expected);
        assert_eq!(next.unwrap().destination, format!("{expected}-2"));
        let imported = imported.expect("import into the pool");
        guest.names.push(imported.summary.name.clone());
        assert!(imported.disk_paths[0].starts_with(&format!("{expected}-2/")));
        folder.expect("folder through libvirt");
        // SAFETY: has no arguments and cannot fail.
        assert_eq!(made.unwrap(), unsafe { libc::getuid() });
        download.expect("download from a pool");
        assert_eq!(fs::read(&fetched).unwrap(), fs::read(&inside).unwrap());
        lonely.expect("download without a pool");
        assert_eq!(fs::read(&elsewhere).unwrap(), fs::read(&inside).unwrap());
        assert_eq!(before, after);
    }

    /// A libvirt daemon that runs as root of its own user and mount namespace,
    /// so that its files belong to another user than the test, as those of
    /// `qemu:///system` do. It cannot reach the system's libvirt or network.
    pub(crate) struct RootDaemon {
        dir: PathBuf,
        process: std::process::Child,
    }

    impl RootDaemon {
        pub(crate) fn as_root(dir: &Path, script: &str) -> Command {
            // SAFETY: these calls have no arguments and cannot fail.
            let (user, group) = unsafe { (libc::getuid(), libc::getgid()) };
            let mut command = Command::new("timeout");
            command
                .args(["60", "unshare", "--setuid", "0", "--setgid", "0"])
                .args(["-m", "-n", "-p", "--fork", "--kill-child"])
                .args(["--map-users=0:100000:1000", "--map-groups=0:100000:1000"])
                .arg(format!("--map-users={user}:{user}:1"))
                .arg(format!("--map-groups={group}:{group}:1"))
                .args(["sh", "-ec", script, "sh"])
                .arg(dir)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null());
            command
        }

        /// The daemon and a connection to it. Its pool `default` is in
        /// `<dir>/pool`, where the test may not write.
        pub(crate) fn start(dir: &Path) -> Option<(Self, Connect)> {
            let socket = dir.join("sock/libvirt-sock");
            fs::create_dir_all(dir.join("sock")).unwrap();
            fs::write(
                dir.join("conf"),
                format!(
                    "unix_sock_dir = \"{}\"\nunix_sock_rw_perms = \"0777\"\nauth_unix_rw = \"none\"\n",
                    dir.join("sock").display()
                ),
            )
            .unwrap();
            let process = Self::as_root(
                dir,
                "for place in /run /var/lib/libvirt /var/log /var/cache /etc/libvirt; do
                   mount -t tmpfs none $place
                 done
                 mkdir -p /run/libvirt /var/log/libvirt /var/cache/libvirt /etc/libvirt/qemu
                 mkdir -m 755 \"$1/pool\"
                 # The shell stays as the first process, which has to collect
                 # the ended processes of QEMU. libvirtd would wait for them.
                 libvirtd --config \"$1/conf\" --pid-file /run/libvirtd.pid & wait",
            )
            .spawn()
            .ok()?;
            let daemon = Self {
                dir: dir.into(),
                process,
            };
            let uri = format!("qemu:///system?socket={}", socket.display());
            for _ in 0..200 {
                std::thread::sleep(std::time::Duration::from_millis(50));
                if socket.exists() {
                    if let Ok(conn) = Connect::open(Some(&uri)) {
                        return Some((daemon, conn));
                    }
                }
            }
            None
        }
    }

    impl Drop for RootDaemon {
        fn drop(&mut self) {
            // SAFETY: the process was started here and was not waited for yet.
            unsafe { libc::kill(self.process.id() as i32, libc::SIGTERM) };
            let _ = self.process.wait();
            // Its files can only be deleted the way they were made.
            let _ = Self::as_root(&self.dir, "rm -rf -- \"$1/pool\"").status();
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    /// The case of a machine that belongs in `/var/lib/libvirt/images`.
    #[test]
    fn session_a_pool_of_root_can_be_imported_into_and_exported_from() {
        use std::os::unix::fs::PermissionsExt;
        let Some(guest) = TestDomain::define("rootpool") else {
            return;
        };
        let package = export_vm(&guest.conn, &guest.export(None), &NoopControl)
            .unwrap()
            .package_path;
        // Socket paths are limited to about 100 characters.
        let dir = PathBuf::from(format!("/tmp/veyron-root-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let Some((daemon, conn)) = RootDaemon::start(&dir) else {
            let _ = fs::remove_dir_all(&dir);
            eprintln!("skipped: no user namespace for a libvirtd of its own");
            return;
        };
        let root = dir.join("pool");
        let pool = conn
            .create_storage_pool_xml(
                &format!(
                    "<pool type='dir'><name>default</name><target><path>{}</path></target></pool>",
                    root.display()
                ),
                0,
            )
            .expect("pool of root");
        assert!(fs::write(root.join("mine"), "x").is_err());

        let mut request = guest.import(&package, DiskFormat::Qcow2);
        request.inspect.pool = "default".into();
        request.inspect.destination_dir = String::new();
        let review = inspect_import(&conn, &request.inspect).expect("review");
        assert!(review.can_import(), "{:?}", review.problems);
        let outcome = import_vm(&conn, &request, &NoopControl).expect("import into root's pool");
        assert_eq!(outcome.disk_paths.len(), 3);
        for path in &outcome.disk_paths {
            assert!(Path::new(path).starts_with(&root), "{path}");
        }
        assert!(identical(
            &guest.dir.join("system.qcow2"),
            &outcome.disk_paths[0]
        ));

        // A disk that only libvirt can read, as it creates them itself.
        let volume = virt::storage_vol::StorageVol::create_xml(
            &pool,
            "<volume><name>secret.qcow2</name><capacity unit='MiB'>4</capacity>\
             <target><format type='qcow2'/><permissions><mode>0600</mode></permissions></target></volume>",
            0,
        )
        .expect("volume of root");
        let path = volume.path().unwrap();
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert!(fs::read(&path).is_err());
        let domain = conn
            .define_domain_xml(&format!(
                "<domain type='kvm'><name>theirs</name><memory unit='MiB'>64</memory><vcpu>1</vcpu>\
                 <os><type arch='x86_64' machine='q35'>hvm</type></os><devices>\
                 <disk type='file' device='disk'><driver name='qemu' type='qcow2'/><source file='{path}'/><target dev='vda' bus='virtio'/></disk>\
                 </devices></domain>"
            ))
            .expect("machine of root");
        let mut request = guest.export(None);
        request.vm_id = VmId::new(domain.uuid_string().unwrap());
        request.disks = vec![ExportDiskChoice {
            path: path.clone(),
            include: true,
        }];
        let exported = export_vm(&conn, &request, &NoopControl).expect("export root's machine");
        crate::package::open(Path::new(&exported.package_path)).expect("complete package");
        drop((domain, volume, pool));
        drop(conn);
        drop(daemon);
        assert!(!dir.exists(), "{}", dir.display());
    }

    #[test]
    fn session_unwritable_destinations_are_found_before_the_import() {
        use std::os::unix::fs::PermissionsExt;
        let Some(guest) = TestDomain::define("locked") else {
            return;
        };
        let package = export_vm(&guest.conn, &guest.export(None), &NoopControl)
            .unwrap()
            .package_path;
        let locked = guest.dir.join("locked");
        fs::create_dir(&locked).unwrap();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o555)).unwrap();
        let mut request = guest.import(&package, DiskFormat::Qcow2);
        for place in [locked.clone(), locked.join("below")] {
            request.inspect.destination_dir = place.display().to_string();
            let review = inspect_import(&guest.conn, &request.inspect).unwrap();
            assert!(!review.can_import());
            assert!(
                review.problems[0].contains("Your user cannot"),
                "{:?}",
                review.problems
            );
            assert!(import_vm(&guest.conn, &request, &NoopControl).is_err());
        }
        request.inspect.destination_dir = "/proc/veyron".into();
        assert!(!inspect_import(&guest.conn, &request.inspect)
            .unwrap()
            .can_import());
    }

    #[test]
    fn session_acpi_tables_move_with_the_machine() {
        use std::os::unix::fs::PermissionsExt;
        let Some(mut guest) = TestDomain::define("acpi") else {
            return;
        };
        let acpi = guest.dir.join("acpi");
        fs::create_dir(&acpi).unwrap();
        let table = acpi.join("SSDT1.dat");
        let contents = b"SSDT of a battery".to_vec();
        fs::write(&table, &contents).unwrap();
        fs::set_permissions(&table, fs::Permissions::from_mode(0o444)).unwrap();
        let lost = acpi.join("LOST.aml").display().to_string();
        let socket = guest.dir.join("service.sock").display().to_string();
        let domain = guest.conn.lookup_domain_by_name(&guest.names[0]).unwrap();
        let options = [
            "-acpitable",
            &format!("file={}", table.display()),
            "-acpitable",
            &format!("file={lost}"),
            "-chardev",
            &format!("socket,id=ec,path={socket},server=off"),
            "-device",
            "isa-serial,chardev=ec,iobase=0x5e0,index=1,irq=3",
        ]
        .map(|value| format!("<qemu:arg value='{value}'/>"))
        .concat();
        let xml = inactive_xml(&domain).unwrap();
        let xml = remove_elements(&xml, "qemu:commandline")
            .replace(
                " xmlns:qemu='http://libvirt.org/schemas/domain/qemu/1.0'",
                "",
            )
            .replacen(
                "<domain ",
                "<domain xmlns:qemu='http://libvirt.org/schemas/domain/qemu/1.0' ",
                1,
            )
            .replace(
                "</domain>",
                &format!("<qemu:commandline>{options}</qemu:commandline></domain>"),
            );
        guest.conn.define_domain_xml(&xml).expect("define");

        let outcome = export_vm(&guest.conn, &guest.export(None), &NoopControl).unwrap();
        for named in [&lost, &socket] {
            assert!(
                outcome.warnings.iter().any(|line| line.contains(named)),
                "{named}: {:?}",
                outcome.warnings
            );
        }
        let package = Path::new(&outcome.package_path);
        assert_eq!(
            fs::read(package.join("files/0-SSDT1.dat")).unwrap(),
            contents
        );

        // The next computer has none of the original files.
        fs::remove_dir_all(&acpi).unwrap();
        let import = guest.import(&outcome.package_path, DiskFormat::Qcow2);
        let review = inspect_import(&guest.conn, &import.inspect).unwrap();
        assert!(review.can_import(), "{:?}", review.problems);
        let left_out = |text: &str| review.warnings.iter().any(|line| line.contains(text));
        assert!(left_out(&lost), "{:?}", review.warnings);
        assert!(left_out(&socket), "{:?}", review.warnings);
        assert!(!left_out("SSDT1.dat"), "{:?}", review.warnings);

        let imported = import_vm(&guest.conn, &import, &NoopControl).expect("import");
        guest.names.push(imported.summary.name.clone());
        let copy = guest
            .conn
            .lookup_domain_by_name(&imported.summary.name)
            .unwrap();
        let xml = inactive_xml(&copy).unwrap();
        let files: Vec<String> = crate::settings_xml::elements(&xml, "qemu:arg")
            .into_iter()
            .filter_map(|block| crate::settings_xml::attr_of(block, "value"))
            .collect();
        assert_eq!(files.len(), 2, "{files:?}");
        assert_eq!(files[0], "-acpitable");
        let restored = Path::new(files[1].strip_prefix("file=").unwrap());
        assert!(!restored.starts_with(&acpi) && !restored.starts_with(package));
        assert_eq!(fs::read(restored).unwrap(), contents);
        // libvirt does not hand this file to the user QEMU runs as.
        let mode = fs::metadata(restored).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o644);
    }

    #[test]
    fn session_assigned_devices_are_recorded_and_not_imported() {
        let Some(mut guest) = TestDomain::define("devices") else {
            return;
        };
        let domain = guest.conn.lookup_domain_by_name(&guest.names[0]).unwrap();
        let xml = inactive_xml(&domain).unwrap().replace(
            "</devices>",
            "<hostdev mode='subsystem' type='pci' managed='no'><source>\
             <address domain='0x0000' bus='0xe2' slot='0x00' function='0x0'/></source></hostdev></devices>",
        );
        guest.conn.define_domain_xml(&xml).expect("define");
        let mut request = guest.export(None);
        request.passthrough = vec![veyron_core::gpu::restore::PassthroughRecord {
            address: "0000:e2:00.0".into(),
            vendor_id: Some(0x10de),
            device_id: Some(0x2d04),
            name: "NVIDIA Test".into(),
            gpu: "0000:e2:00.0".into(),
            runtime: true,
            ..Default::default()
        }];
        let outcome = export_vm(&guest.conn, &request, &NoopControl).unwrap();
        assert!(outcome
            .warnings
            .iter()
            .any(|line| line.contains("assigned")));
        let import = guest.import(&outcome.package_path, DiskFormat::Qcow2);
        let review = inspect_import(&guest.conn, &import.inspect).unwrap();
        assert_eq!(review.passthrough, request.passthrough);
        assert!(!review.sanitized_xml.contains("<hostdev"));
        let imported = import_vm(&guest.conn, &import, &NoopControl).expect("import");
        guest.names.push(imported.summary.name.clone());
        let copy = guest
            .conn
            .lookup_domain_by_name(&imported.summary.name)
            .unwrap();
        assert!(!inactive_xml(&copy).unwrap().contains("<hostdev"));
    }

    #[test]
    fn session_packed_exports_are_unpacked_once() {
        let Some(guest) = TestDomain::define("packed") else {
            return;
        };
        let package = export_vm(&guest.conn, &guest.export(None), &NoopControl)
            .unwrap()
            .package_path;
        let archive = guest.dir.join("moved.tar.gz");
        let packed = Command::new("tar")
            .arg("-czf")
            .arg(&archive)
            .arg("-C")
            .arg(guest.dir.join("out"))
            .arg(Path::new(&package).file_name().unwrap())
            .status()
            .unwrap();
        assert!(packed.success());
        let archive = archive.to_str().unwrap();
        let cancelled = crate::package::unpack(archive, &CancelAt::new("Unpacking"));
        assert!(
            matches!(cancelled, Err(Error::Interrupted(_))),
            "{cancelled:?}"
        );
        let folder = crate::package::unpack(archive, &NoopControl).expect("unpack");
        let before = written(&Path::new(&folder).join("domain.xml"));
        assert_eq!(
            crate::package::unpack(archive, &NoopControl).unwrap(),
            folder
        );
        assert_eq!(written(&Path::new(&folder).join("domain.xml")), before);
        let request = guest.import(&folder, DiskFormat::Qcow2);
        assert!(inspect_import(&guest.conn, &request.inspect)
            .unwrap()
            .can_import());

        // A link could lead out of the folder.
        let tricky = guest.dir.join("tricky");
        fs::create_dir(&tricky).unwrap();
        std::os::unix::fs::symlink("/etc", tricky.join("disks")).unwrap();
        let archive = guest.dir.join("tricky.tar");
        assert!(Command::new("tar")
            .arg("-cf")
            .arg(&archive)
            .arg("-C")
            .arg(&guest.dir)
            .arg("tricky")
            .status()
            .unwrap()
            .success());
        let error = crate::package::unpack(archive.to_str().unwrap(), &NoopControl)
            .expect_err("a link")
            .to_string();
        assert!(error.contains("neither a file nor a folder"), "{error}");
    }

    /// Prints what an import of a real package would do. The connection is
    /// read-only, so libvirt refuses every change.
    #[test]
    fn a_real_package_can_be_reviewed() {
        let Ok(package) = std::env::var("VEYRON_TEST_PACKAGE") else {
            return;
        };
        let conn = Connect::open_read_only(Some("qemu:///system")).expect("system libvirt");
        let review = inspect_import(
            &conn,
            &ImportInspectRequest {
                source_path: package,
                name: String::new(),
                pool: "default".into(),
                destination_dir: String::new(),
                dest_format: DiskFormat::Qcow2,
                copy_disks: true,
                generate_new_identity: false,
            },
        )
        .expect("review");
        for (label, value) in review.review_entries() {
            eprintln!("{label}: {value}");
        }
        eprintln!("can import: {}", review.can_import());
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
