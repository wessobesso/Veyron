use veyron_core::snapshot::{
    format_unix_time, SnapshotDiskInfo, SnapshotGuestState, SnapshotKind, SnapshotMemory,
    SnapshotSummary,
};
use veyron_core::storage::format_bytes;

use crate::domain_xml::escape;

/// Parse a libvirt snapshot XML document into a typed summary.
pub fn parse_snapshot_xml(xml: &str, current: bool, parent: Option<String>) -> SnapshotSummary {
    let name = child_text(xml, "name").unwrap_or_else(|| "unnamed".into());
    let description = child_text(xml, "description").unwrap_or_default();
    let created_unix = child_text(xml, "creationTime")
        .and_then(|value| value.parse().ok())
        .unwrap_or(0);
    let state = SnapshotGuestState::from_label(&child_text(xml, "state").unwrap_or_default());
    let memory_block = first_element(xml, "memory").unwrap_or("");
    let memory_kind = attr_of(memory_block, "snapshot").unwrap_or_else(|| {
        if memory_block.is_empty() {
            "no".into()
        } else {
            "internal".into()
        }
    });
    let memory = match memory_kind.as_str() {
        "internal" => SnapshotMemory::Internal,
        "external" => SnapshotMemory::External,
        _ => SnapshotMemory::None,
    };
    let memory_file = attr_of(memory_block, "file")
        .or_else(|| child_text(memory_block, "file"))
        .unwrap_or_default();
    let disks = parse_disks(xml);
    let kind = if disks
        .iter()
        .any(|disk| disk.snapshot.eq_ignore_ascii_case("external"))
        || matches!(memory, SnapshotMemory::External)
    {
        SnapshotKind::External
    } else {
        SnapshotKind::Internal
    };
    SnapshotSummary {
        name,
        description,
        created_unix,
        created_label: format_unix_time(created_unix),
        state,
        kind,
        memory,
        parent: parent.or_else(|| parent_name(xml)),
        current,
        depth: 0,
        child_count: 0,
        disks,
        memory_file,
        memory_bytes: 0,
    }
}

pub fn render_snapshot_xml(
    name: &str,
    description: &str,
    kind: SnapshotKind,
    include_memory: bool,
    disks: &[(String, String)],
) -> String {
    let mut xml = String::from("<domainsnapshot>\n");
    xml.push_str(&format!("  <name>{}</name>\n", escape(name.trim())));
    if !description.trim().is_empty() {
        xml.push_str(&format!(
            "  <description>{}</description>\n",
            escape(description.trim())
        ));
    }
    if include_memory {
        xml.push_str("  <memory snapshot='internal'/>\n");
    } else {
        xml.push_str("  <memory snapshot='no'/>\n");
    }
    if matches!(kind, SnapshotKind::External) || !disks.is_empty() {
        xml.push_str("  <disks>\n");
        for (target, snapshot) in disks {
            xml.push_str(&format!(
                "    <disk name='{}' snapshot='{}'/>\n",
                escape(target),
                escape(snapshot)
            ));
        }
        xml.push_str("  </disks>\n");
    }
    xml.push_str("</domainsnapshot>\n");
    xml
}

pub fn rewrite_snapshot_name(xml: &str, new_name: &str) -> String {
    replace_child_text(xml, "name", new_name)
}

pub fn rewrite_snapshot_parent(xml: &str, new_parent: &str) -> String {
    if let Some(parent) = first_element(xml, "parent") {
        let updated_parent = replace_child_text(parent, "name", new_parent);
        xml.replacen(parent, &updated_parent, 1)
    } else {
        xml.to_string()
    }
}

fn parse_disks(xml: &str) -> Vec<SnapshotDiskInfo> {
    let disks_block = first_element(xml, "disks").unwrap_or("");
    elements(disks_block, "disk")
        .into_iter()
        .map(|disk| {
            let source = first_element(disk, "source")
                .and_then(|block| attr_of(block, "file").or_else(|| attr_of(block, "dev")))
                .unwrap_or_default();
            SnapshotDiskInfo {
                name: attr_of(disk, "name").unwrap_or_default(),
                snapshot: attr_of(disk, "snapshot").unwrap_or_else(|| "internal".into()),
                source,
                capacity_bytes: 0,
                allocation_bytes: 0,
            }
        })
        .collect()
}

fn parent_name(xml: &str) -> Option<String> {
    first_element(xml, "parent").and_then(|parent| child_text(parent, "name"))
}

pub fn memory_summary(snapshot: &SnapshotSummary) -> String {
    if !snapshot.memory.included() {
        return "No memory state stored.".into();
    }
    if snapshot.memory_file.is_empty() {
        format!("{} ({})", snapshot.memory.label(), snapshot.state.label())
    } else if snapshot.memory_bytes > 0 {
        format!(
            "{} · {} · {}",
            snapshot.memory.label(),
            snapshot.memory_file,
            format_bytes(snapshot.memory_bytes)
        )
    } else {
        format!("{} · {}", snapshot.memory.label(), snapshot.memory_file)
    }
}

fn child_text(xml: &str, tag: &str) -> Option<String> {
    first_element(xml, tag).and_then(inner_of)
}

fn inner_of(block: &str) -> Option<String> {
    let start = block.find('>')? + 1;
    let end = block.rfind("</")?;
    if end < start {
        return Some(String::new());
    }
    Some(unescape(block[start..end].trim()))
}

fn replace_child_text(xml: &str, tag: &str, value: &str) -> String {
    let Some(block) = first_element(xml, tag) else {
        return xml.to_string();
    };
    let replacement = format!("<{tag}>{}</{tag}>", escape(value));
    xml.replacen(block, &replacement, 1)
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
    let open_end = block.find('>').unwrap_or(block.len());
    let open = &block[..open_end];
    for quote in ['"', '\''] {
        let key = format!("{attr}={quote}");
        if let Some(start) = open.find(&key) {
            let rest = &open[start + key.len()..];
            if let Some(end) = rest.find(quote) {
                return Some(unescape(&rest[..end]));
            }
        }
    }
    None
}

fn unescape(value: &str) -> String {
    value
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

#[cfg(test)]
mod tests {
    use super::*;

    const INTERNAL: &str = r#"
<domainsnapshot>
  <name>before-upgrade</name>
  <description>clean install</description>
  <state>shutoff</state>
  <creationTime>1704067200</creationTime>
  <memory snapshot='no'/>
  <disks>
    <disk name='vda' snapshot='internal'/>
  </disks>
</domainsnapshot>
"#;

    const EXTERNAL: &str = r#"
<domainsnapshot>
  <name>overlay</name>
  <state>running</state>
  <creationTime>1704067200</creationTime>
  <parent>
    <name>before-upgrade</name>
  </parent>
  <memory snapshot='internal'/>
  <disks>
    <disk name='vda' snapshot='external'>
      <source file='/var/lib/libvirt/images/guest.overlay'/>
    </disk>
  </disks>
</domainsnapshot>
"#;

    #[test]
    fn internal_snapshot_xml_is_parsed() {
        let parsed = parse_snapshot_xml(INTERNAL, true, None);
        assert_eq!(parsed.name, "before-upgrade");
        assert_eq!(parsed.description, "clean install");
        assert_eq!(parsed.kind, SnapshotKind::Internal);
        assert_eq!(parsed.memory, SnapshotMemory::None);
        assert_eq!(parsed.state, SnapshotGuestState::ShutOff);
        assert!(parsed.current);
        assert_eq!(parsed.disks[0].name, "vda");
        assert_eq!(parsed.created_label, "2024-01-01 00:00:00 UTC");
    }

    #[test]
    fn external_snapshot_xml_keeps_parent_and_disk_source() {
        let parsed = parse_snapshot_xml(EXTERNAL, false, None);
        assert_eq!(parsed.kind, SnapshotKind::External);
        assert_eq!(parsed.parent.as_deref(), Some("before-upgrade"));
        assert_eq!(parsed.memory, SnapshotMemory::Internal);
        assert_eq!(
            parsed.disks[0].source,
            "/var/lib/libvirt/images/guest.overlay"
        );
        assert!(!parsed.rename_supported(), "the overlay is named after it");
        let plain = parse_snapshot_xml(
            &EXTERNAL
                .replace("guest.overlay", "guest.0001")
                .replace("memory snapshot='internal'", "memory snapshot='no'"),
            false,
            None,
        );
        assert!(plain.rename_supported());
        assert!(!parse_snapshot_xml(INTERNAL, true, None).rename_supported());
    }

    #[test]
    fn snapshot_xml_can_be_renamed_without_losing_parent() {
        let renamed = rewrite_snapshot_name(EXTERNAL, "renamed");
        assert!(renamed.contains("<name>renamed</name>"));
        let child = rewrite_snapshot_parent(&renamed, "root");
        assert!(child.contains("<name>root</name>"));
    }
}
