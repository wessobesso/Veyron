use veyron_core::error::{Error, Result};
use veyron_core::guest::{
    GuestIntegrationSettings, SharedFolderAccess, SharedFolderMapping, SharedFolderTransport,
};

use crate::domain_xml::escape;

const GUEST_NS: &str = "https://veyron.local/ns/guest-integration/1.0";
const GUEST_AGENT: &str = "org.qemu.guest_agent.0";
const SPICE_AGENT: &str = "com.redhat.spice.0";

/// Parse guest-integration settings from domain XML and Veyron metadata.
pub fn parse_guest_integration(xml: &str) -> GuestIntegrationSettings {
    let mut settings = GuestIntegrationSettings {
        clipboard_enabled: parse_clipboard(xml),
        guest_agent_channel: has_channel(xml, GUEST_AGENT),
        spice_agent_channel: has_channel(xml, SPICE_AGENT),
        time_sync: parse_time_sync(xml),
        shared_folders: parse_shared_folders(xml),
    };
    if settings.shared_folders.is_empty() {
        settings.shared_folders = parse_filesystem_folders(xml);
    } else {
        merge_live_filesystems(&mut settings.shared_folders, xml);
    }
    settings
}

/// Apply guest-integration settings without rewriting unrelated domain XML.
pub fn apply_guest_integration(
    xml: &str,
    original: &GuestIntegrationSettings,
    edited: &GuestIntegrationSettings,
    spice_display: bool,
) -> Result<String> {
    if original == edited {
        return Ok(xml.to_string());
    }
    edited.validate(spice_display)?;
    let mut updated = xml.to_string();
    updated = set_guest_metadata(&updated, edited)?;
    let clipboard_changed = original.clipboard_enabled != edited.clipboard_enabled;
    if original.guest_agent_channel != edited.guest_agent_channel
        || original.spice_agent_channel != edited.spice_agent_channel
        || clipboard_changed
    {
        updated = set_channels(
            &updated,
            edited.guest_agent_channel,
            edited.spice_agent_channel || (clipboard_changed && edited.clipboard_enabled),
        )?;
    }
    if clipboard_changed {
        updated = set_clipboard(&updated, edited.clipboard_enabled)?;
    }
    updated = set_shared_filesystems(&updated, original, edited)?;
    if edited.enabled_virtiofs().next().is_some() {
        updated = ensure_shared_memory(&updated)?;
    }
    preserve_guest_edit(xml, &updated)?;
    Ok(updated)
}

pub fn spice_webdav_directories(settings: &GuestIntegrationSettings) -> Vec<String> {
    settings
        .enabled_webdav()
        .map(|folder| folder.host_path.clone())
        .collect()
}

fn parse_clipboard(xml: &str) -> bool {
    if let Some(graphics) = spice_graphics(xml) {
        if let Some(clipboard) = first_element(graphics, "clipboard") {
            return attr_of(clipboard, "copypaste").as_deref() != Some("no");
        }
        // Existing SPICE guests historically enable clipboard in the viewer.
        // Veyron reports that live state and never turns it on silently.
        return true;
    }
    false
}

fn parse_time_sync(xml: &str) -> bool {
    first_element(xml, "veyron:guest-integration")
        .and_then(|block| first_element(block, "veyron:time-sync"))
        .and_then(inner_of)
        .map(|value| value == "yes" || value == "true")
        .unwrap_or(false)
}

fn parse_shared_folders(xml: &str) -> Vec<SharedFolderMapping> {
    let Some(block) = first_element(xml, "veyron:guest-integration") else {
        return Vec::new();
    };
    elements(block, "veyron:shared-folder")
        .into_iter()
        .map(|folder| SharedFolderMapping {
            id: attr_of(folder, "id").unwrap_or_else(|| "share".into()),
            host_path: child_text(folder, "veyron:host-path").unwrap_or_default(),
            mount_tag: child_text(folder, "veyron:mount-tag").unwrap_or_default(),
            access: if child_text(folder, "veyron:access").as_deref() == Some("read-write") {
                SharedFolderAccess::ReadWrite
            } else {
                SharedFolderAccess::ReadOnly
            },
            transport: if child_text(folder, "veyron:transport").as_deref() == Some("spice-webdav")
            {
                SharedFolderTransport::SpiceWebDav
            } else {
                SharedFolderTransport::VirtioFs
            },
            enabled: attr_of(folder, "enabled").as_deref() != Some("no"),
        })
        .collect()
}

fn parse_filesystem_folders(xml: &str) -> Vec<SharedFolderMapping> {
    elements(xml, "filesystem")
        .into_iter()
        .enumerate()
        .filter_map(|(index, block)| filesystem_mapping(block, index))
        .collect()
}

fn merge_live_filesystems(folders: &mut [SharedFolderMapping], xml: &str) {
    for folder in folders.iter_mut() {
        if folder.transport != SharedFolderTransport::VirtioFs {
            continue;
        }
        let present = elements(xml, "filesystem").into_iter().any(|block| {
            first_element(block, "target")
                .and_then(|target| attr_of(target, "dir"))
                .as_deref()
                == Some(folder.mount_tag.as_str())
        });
        if folder.enabled && !present {
            folder.enabled = false;
        }
    }
}

fn filesystem_mapping(block: &str, index: usize) -> Option<SharedFolderMapping> {
    let host_path = first_element(block, "source").and_then(|source| attr_of(source, "dir"))?;
    let mount_tag = first_element(block, "target")
        .and_then(|target| attr_of(target, "dir"))
        .unwrap_or_else(|| format!("share{}", index + 1));
    let driver = first_element(block, "driver").and_then(|driver| attr_of(driver, "type"));
    if driver.as_deref() == Some("mtp") {
        return None;
    }
    Some(SharedFolderMapping {
        id: format!("share-{}", index + 1),
        host_path,
        mount_tag,
        access: if block.contains("<readonly") {
            SharedFolderAccess::ReadOnly
        } else {
            SharedFolderAccess::ReadWrite
        },
        transport: SharedFolderTransport::VirtioFs,
        enabled: true,
    })
}

fn set_guest_metadata(xml: &str, settings: &GuestIntegrationSettings) -> Result<String> {
    let block = render_guest_metadata(settings);
    if let Some(existing) = first_element(xml, "veyron:guest-integration") {
        return Ok(xml.replacen(existing, block.trim(), 1));
    }
    if let Some(metadata) = first_element(xml, "metadata") {
        let updated = insert_before_close(metadata, "metadata", &format!("    {block}"))?;
        return Ok(xml.replacen(metadata, &updated, 1));
    }
    insert_after_uuid_or_name(xml, &format!("  <metadata>\n    {block}  </metadata>\n"))
}

fn render_guest_metadata(settings: &GuestIntegrationSettings) -> String {
    let mut xml = format!(
        "<veyron:guest-integration xmlns:veyron='{GUEST_NS}'>\n      <veyron:clipboard enabled='{}'/>\n      <veyron:time-sync>{}</veyron:time-sync>\n",
        if settings.clipboard_enabled { "yes" } else { "no" },
        if settings.time_sync { "yes" } else { "no" }
    );
    for folder in &settings.shared_folders {
        xml.push_str(&format!(
            "      <veyron:shared-folder id='{}' enabled='{}'>\n        <veyron:host-path>{}</veyron:host-path>\n        <veyron:mount-tag>{}</veyron:mount-tag>\n        <veyron:access>{}</veyron:access>\n        <veyron:transport>{}</veyron:transport>\n      </veyron:shared-folder>\n",
            escape(folder.id.trim()),
            if folder.enabled { "yes" } else { "no" },
            escape(folder.host_path.trim()),
            escape(folder.mount_tag.trim()),
            folder.access.label(),
            match folder.transport {
                SharedFolderTransport::VirtioFs => "virtiofs",
                SharedFolderTransport::SpiceWebDav => "spice-webdav",
            }
        ));
    }
    xml.push_str("    </veyron:guest-integration>\n");
    xml
}

fn set_channels(xml: &str, guest_agent: bool, spice_agent: bool) -> Result<String> {
    let Some(devices) = first_element(xml, "devices") else {
        return Err(Error::InvalidConfig(
            "domain XML is missing <devices>".into(),
        ));
    };
    let mut updated = devices.to_string();
    updated = set_named_channel(&updated, GUEST_AGENT, guest_agent, true)?;
    updated = set_named_channel(&updated, SPICE_AGENT, spice_agent, false)?;
    if (guest_agent || spice_agent) && !has_virtio_serial(&updated) {
        updated = insert_into_devices(
            &updated,
            "    <controller type='virtio-serial' index='0'/>\n",
        )?;
    }
    Ok(xml.replacen(devices, &updated, 1))
}

fn set_named_channel(
    devices: &str,
    name: &str,
    enabled: bool,
    unix_channel: bool,
) -> Result<String> {
    let existing = elements(devices, "channel")
        .into_iter()
        .find(|block| channel_name(block).as_deref() == Some(name))
        .map(str::to_string);
    match (existing, enabled) {
        (Some(_), true) | (None, false) => Ok(devices.to_string()),
        (Some(block), false) => Ok(devices.replacen(&block, "", 1)),
        (None, true) if unix_channel => insert_into_devices(
            devices,
            &format!(
                "    <channel type='unix'>\n      <target type='virtio' name='{name}'/>\n    </channel>\n"
            ),
        ),
        (None, true) => insert_into_devices(
            devices,
            &format!(
                "    <channel type='spicevmc'>\n      <target type='virtio' name='{name}'/>\n    </channel>\n"
            ),
        ),
    }
}

fn set_clipboard(xml: &str, enabled: bool) -> Result<String> {
    let Some(graphics) = spice_graphics(xml).map(str::to_string) else {
        if enabled {
            return Err(Error::InvalidConfig(
                "clipboard sharing requires a SPICE display".into(),
            ));
        }
        return Ok(xml.to_string());
    };
    let value = if enabled { "yes" } else { "no" };
    let updated = if graphics.trim_end().ends_with("/>") {
        // Libvirt emits self-closing graphics elements when they have no
        // child options yet. Expand that element before adding clipboard.
        let opening = graphics.trim_end().trim_end_matches("/>").trim_end();
        format!("{opening}><clipboard copypaste='{value}'/></graphics>")
    } else if let Some(existing) = first_element(&graphics, "clipboard") {
        graphics.replacen(existing, &format!("<clipboard copypaste='{value}'/>"), 1)
    } else {
        insert_before_close(
            &graphics,
            "graphics",
            &format!("      <clipboard copypaste='{value}'/>\n    "),
        )?
    };
    Ok(xml.replacen(&graphics, &updated, 1))
}

fn set_shared_filesystems(
    xml: &str,
    original: &GuestIntegrationSettings,
    edited: &GuestIntegrationSettings,
) -> Result<String> {
    let Some(devices) = first_element(xml, "devices") else {
        return Err(Error::InvalidConfig(
            "domain XML is missing <devices>".into(),
        ));
    };
    let mut updated = devices.to_string();
    let managed_tags: Vec<String> = original
        .shared_folders
        .iter()
        .filter(|folder| folder.transport == SharedFolderTransport::VirtioFs)
        .map(|folder| folder.mount_tag.clone())
        .collect();
    let existing: Vec<String> = elements(&updated, "filesystem")
        .into_iter()
        .filter(|block| {
            first_element(block, "target")
                .and_then(|target| attr_of(target, "dir"))
                .is_some_and(|tag| managed_tags.iter().any(|item| item == &tag))
        })
        .map(str::to_string)
        .collect();
    for block in existing {
        updated = updated.replacen(&block, "", 1);
    }
    for folder in edited.enabled_virtiofs() {
        let conflicting = elements(&updated, "filesystem").into_iter().any(|block| {
            first_element(block, "target")
                .and_then(|target| attr_of(target, "dir"))
                .as_deref()
                == Some(folder.mount_tag.as_str())
        });
        if conflicting {
            return Err(Error::InvalidConfig(format!(
                "VirtIO-FS mount tag {} is already used by an existing filesystem device",
                folder.mount_tag
            )));
        }
    }
    for folder in edited.enabled_virtiofs() {
        updated = insert_into_devices(&updated, &render_virtiofs(folder))?;
    }
    Ok(xml.replacen(devices, &updated, 1))
}

fn render_virtiofs(folder: &SharedFolderMapping) -> String {
    let readonly = if folder.access.readonly() {
        "      <readonly/>\n"
    } else {
        ""
    };
    format!(
        "    <filesystem type='mount' accessmode='passthrough'>\n      <driver type='virtiofs'/>\n      <binary path='{}'/>\n      <source dir='{}'/>\n      <target dir='{}'/>\n{readonly}    </filesystem>\n",
        escape(&virtiofsd_binary()),
        escape(folder.host_path.trim()),
        escape(folder.mount_tag.trim())
    )
}

fn ensure_shared_memory(xml: &str) -> Result<String> {
    if let Some(existing) = first_element(xml, "memoryBacking") {
        let mut updated = existing.to_string();
        if first_element(existing, "source").is_none() {
            updated =
                insert_before_close(&updated, "memoryBacking", "    <source type='memfd'/>\n  ")?;
        }
        if first_element(&updated, "access").is_none() {
            updated =
                insert_before_close(&updated, "memoryBacking", "    <access mode='shared'/>\n  ")?;
        }
        return Ok(xml.replacen(existing, &updated, 1));
    }
    if let Some(memory) =
        first_element(xml, "currentMemory").or_else(|| first_element(xml, "memory"))
    {
        let insertion = format!(
            "{memory}\n  <memoryBacking>\n    <source type='memfd'/>\n    <access mode='shared'/>\n  </memoryBacking>"
        );
        return Ok(xml.replacen(memory, &insertion, 1));
    }
    Err(Error::InvalidConfig(
        "VirtIO-FS requires shared memory backing, but the domain memory element is missing".into(),
    ))
}

fn preserve_guest_edit(original: &str, updated: &str) -> Result<()> {
    if child_text(original, "uuid") != child_text(updated, "uuid") {
        return Err(preservation_error("the domain UUID changed"));
    }
    for block in elements(original, "hostdev") {
        if !updated.contains(block) {
            return Err(preservation_error(
                "a PCI host device assignment would be lost",
            ));
        }
    }
    if let Some(assignment) = first_element(original, "veyron:assignment") {
        if !updated.contains(assignment) {
            return Err(preservation_error("GPU metadata would be lost"));
        }
    }
    for disk in elements(original, "disk") {
        if attr_of(disk, "device").as_deref() == Some("cdrom") {
            continue;
        }
        if let Some(source) = first_element(disk, "source") {
            if !updated.contains(source) {
                return Err(preservation_error(
                    "an existing disk volume path would change",
                ));
            }
        }
    }
    Ok(())
}

fn preservation_error(reason: &str) -> Error {
    Error::InvalidConfig(format!(
        "guest integration cannot be saved because existing XML could not be preserved: {reason}"
    ))
}

fn spice_graphics(xml: &str) -> Option<&str> {
    elements(xml, "graphics")
        .into_iter()
        .find(|block| attr_of(block, "type").as_deref() == Some("spice"))
}

fn has_channel(xml: &str, name: &str) -> bool {
    elements(xml, "channel")
        .into_iter()
        .any(|block| channel_name(block).as_deref() == Some(name))
}

fn channel_name(block: &str) -> Option<String> {
    first_element(block, "target").and_then(|target| attr_of(target, "name"))
}

fn has_virtio_serial(devices: &str) -> bool {
    elements(devices, "controller")
        .into_iter()
        .any(|block| attr_of(block, "type").as_deref() == Some("virtio-serial"))
}

fn insert_after_uuid_or_name(xml: &str, insertion: &str) -> Result<String> {
    if let Some(uuid) = first_element(xml, "uuid") {
        return Ok(xml.replacen(uuid, &format!("{uuid}\n{insertion}"), 1));
    }
    if let Some(name) = first_element(xml, "name") {
        return Ok(xml.replacen(name, &format!("{name}\n{insertion}"), 1));
    }
    Err(Error::InvalidConfig(
        "domain XML is missing a name or UUID, so guest metadata cannot be stored".into(),
    ))
}

fn insert_into_devices(devices: &str, insertion: &str) -> Result<String> {
    insert_before_close(devices, "devices", insertion)
}

fn insert_before_close(block: &str, tag: &str, insertion: &str) -> Result<String> {
    let close = format!("</{tag}>");
    let Some(index) = block.rfind(&close) else {
        return Err(Error::InvalidConfig(format!(
            "domain XML is missing </{tag}>"
        )));
    };
    let mut updated = String::new();
    updated.push_str(&block[..index]);
    updated.push_str(insertion);
    updated.push_str(&block[index..]);
    Ok(updated)
}

fn first_element<'a>(xml: &'a str, tag: &str) -> Option<&'a str> {
    elements(xml, tag).into_iter().next()
}

fn elements<'a>(xml: &'a str, tag: &str) -> Vec<&'a str> {
    let mut found = Vec::new();
    let open = format!("<{tag}");
    let close = format!("</{tag}>");
    let mut rest = xml;
    while let Some(start) = rest.find(&open) {
        let after = &rest[start + open.len()..];
        let next = after.chars().next().unwrap_or('\0');
        if !(next == '>' || next == '/' || next.is_ascii_whitespace()) {
            rest = &rest[start + 1..];
            continue;
        }
        let from_tag = &rest[start..];
        if let Some(self_end) = from_tag.find("/>") {
            if from_tag.find('>').is_some_and(|gt| self_end < gt) {
                found.push(&from_tag[..=self_end + 1]);
                rest = &from_tag[self_end + 2..];
                continue;
            }
        }
        if let Some(end) = from_tag.find(&close) {
            found.push(&from_tag[..end + close.len()]);
            rest = &from_tag[end + close.len()..];
        } else {
            break;
        }
    }
    found
}

fn attr_of(block: &str, attr: &str) -> Option<String> {
    let open_end = block.find('>')?;
    let open = &block[..open_end];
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

fn child_text(xml: &str, tag: &str) -> Option<String> {
    first_element(xml, tag).and_then(inner_of)
}

fn inner_of(block: &str) -> Option<String> {
    if block.ends_with("/>") {
        return Some(String::new());
    }
    let start = block.find('>')? + 1;
    let end = block.rfind("</")?;
    if end < start {
        return Some(String::new());
    }
    Some(unescape(block[start..end].trim()))
}

fn virtiofsd_binary() -> String {
    for candidate in [
        "/usr/lib/virtiofsd",
        "/usr/libexec/virtiofsd",
        "/usr/bin/virtiofsd",
        "/usr/lib/qemu/virtiofsd",
    ] {
        if std::path::Path::new(candidate).is_file() {
            return candidate.into();
        }
    }
    "/usr/lib/virtiofsd".into()
}

fn unescape(value: &str) -> String {
    value
        .replace("&apos;", "'")
        .replace("&quot;", "\"")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use veyron_core::guest::SharedFolderAccess;

    const GUEST: &str = r#"
<domain type='kvm'>
  <name>demo</name>
  <uuid>11111111-1111-1111-1111-111111111111</uuid>
  <metadata>
    <veyron:assignment xmlns:veyron='https://veyron.local/ns/assignment/1.0'>
      <gpu mode='emulated' adapter='virtio' binding='deferred'>
      </gpu>
    </veyron:assignment>
  </metadata>
  <memory unit='KiB'>1048576</memory>
  <currentMemory unit='KiB'>1048576</currentMemory>
  <vcpu>2</vcpu>
  <os>
    <type arch='x86_64' machine='q35'>hvm</type>
  </os>
  <devices>
    <emulator>/usr/bin/qemu-system-x86_64</emulator>
    <disk type='file' device='disk'>
      <driver name='qemu' type='qcow2'/>
      <source file='/tmp/demo.qcow2'/>
      <target dev='vda' bus='virtio'/>
    </disk>
    <graphics type='spice' autoport='yes'/>
    <video><model type='virtio'/></video>
    <hostdev mode='subsystem' type='pci' managed='yes'>
      <source>
        <address domain='0x0000' bus='0x02' slot='0x00' function='0x0'/>
      </source>
    </hostdev>
  </devices>
</domain>
"#;

    fn share_dir() -> String {
        // Tests run in parallel, and each one deletes its folder.
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "veyron-share-xml-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).unwrap();
        path.display().to_string()
    }

    #[test]
    fn virtiofs_xml_is_generated_and_gpu_metadata_is_preserved() {
        let original = parse_guest_integration(GUEST);
        assert!(original.clipboard_enabled);
        let path = share_dir();
        let mut edited = original.clone();
        edited.clipboard_enabled = false;
        edited.guest_agent_channel = true;
        edited.spice_agent_channel = true;
        edited.shared_folders.push(SharedFolderMapping {
            id: "share-1".into(),
            host_path: path.clone(),
            mount_tag: "docs".into(),
            access: SharedFolderAccess::ReadOnly,
            transport: SharedFolderTransport::VirtioFs,
            enabled: true,
        });
        let xml = apply_guest_integration(GUEST, &original, &edited, true).unwrap();
        assert!(xml.contains("driver type='virtiofs'"));
        assert!(xml.contains("target dir='docs'"));
        assert!(xml.contains("<readonly/>"));
        assert!(xml.contains("org.qemu.guest_agent.0"));
        assert!(xml.contains("com.redhat.spice.0"));
        assert!(xml.contains("clipboard copypaste='no'"));
        assert!(xml.contains("memoryBacking"));
        assert!(xml.contains("veyron:assignment"));
        assert!(xml.contains("bus='0x02' slot='0x00'"));
        assert!(xml.contains("/tmp/demo.qcow2"));
        let parsed = parse_guest_integration(&xml);
        assert!(!parsed.clipboard_enabled);
        assert_eq!(parsed.shared_folders.len(), 1);
        assert_eq!(parsed.shared_folders[0].mount_tag, "docs");
        let _ = fs::remove_dir_all(path);
    }

    #[test]
    fn disabled_shares_stay_in_metadata_without_exposing_the_directory() {
        let original = parse_guest_integration(GUEST);
        let path = share_dir();
        let mut edited = original.clone();
        edited.shared_folders.push(SharedFolderMapping {
            id: "share-1".into(),
            host_path: path.clone(),
            mount_tag: "docs".into(),
            access: SharedFolderAccess::ReadWrite,
            transport: SharedFolderTransport::VirtioFs,
            enabled: false,
        });
        let xml = apply_guest_integration(GUEST, &original, &edited, true).unwrap();
        assert!(xml.contains("veyron:shared-folder"));
        assert!(xml.contains("enabled='no'"));
        assert!(!xml.contains("driver type='virtiofs'"));
        let parsed = parse_guest_integration(&xml);
        assert_eq!(parsed.shared_folders.len(), 1);
        assert!(!parsed.shared_folders[0].enabled);
        let _ = fs::remove_dir_all(path);
    }

    #[test]
    fn clipboard_disable_is_written_explicitly() {
        let original = parse_guest_integration(GUEST);
        let mut edited = original.clone();
        edited.clipboard_enabled = false;
        let xml = apply_guest_integration(GUEST, &original, &edited, true).unwrap();
        assert!(xml.contains("copypaste='no'"));
        assert!(!parse_guest_integration(&xml).clipboard_enabled);
    }

    #[test]
    fn unmanaged_filesystem_is_preserved_and_tag_conflicts_are_refused() {
        let path = share_dir();
        let external = "<filesystem type='mount'><driver type='mtp'/><source dir='/srv/external'/><target dir='external'/></filesystem>";
        let xml = GUEST.replace("  </devices>", &format!("    {external}\n  </devices>"));
        let original = parse_guest_integration(&xml);
        let mut edited = original.clone();
        edited.shared_folders.push(SharedFolderMapping {
            id: "share-1".into(),
            host_path: path.clone(),
            mount_tag: "docs".into(),
            access: SharedFolderAccess::ReadOnly,
            transport: SharedFolderTransport::VirtioFs,
            enabled: true,
        });
        let updated = apply_guest_integration(&xml, &original, &edited, true).unwrap();
        assert!(updated.contains("source dir='/srv/external'"));
        assert!(updated.contains("target dir='external'"));
        assert!(updated.contains("target dir='docs'"));

        edited.shared_folders[0].mount_tag = "external".into();
        assert!(apply_guest_integration(&xml, &original, &edited, true).is_err());
        let _ = fs::remove_dir_all(path);
    }

    #[test]
    fn adding_share_does_not_change_implicit_spice_clipboard_defaults() {
        let original = parse_guest_integration(GUEST);
        assert!(original.clipboard_enabled);
        let path = share_dir();
        let mut edited = original.clone();
        edited.shared_folders.push(SharedFolderMapping {
            id: "share-1".into(),
            host_path: path.clone(),
            mount_tag: "docs".into(),
            access: SharedFolderAccess::ReadOnly,
            transport: SharedFolderTransport::VirtioFs,
            enabled: true,
        });
        let xml = apply_guest_integration(GUEST, &original, &edited, true).unwrap();
        assert!(!xml.contains("clipboard copypaste="));
        assert!(!xml.contains("com.redhat.spice.0"));
        assert!(xml.contains("target dir='docs'"));
        let _ = fs::remove_dir_all(path);
    }
}
