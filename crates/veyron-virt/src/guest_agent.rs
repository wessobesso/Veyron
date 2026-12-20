use std::fs;
use std::io::Read;
use std::thread;
use std::time::Duration;

use veyron_core::error::{Error, Result};
use veyron_core::guest::{
    json_string_field, parse_guest_agent_info, parse_guest_osinfo, AgentHealth, GuestAgentStatus,
    GuestFileTransferRequest, GuestFilesystemInfo, GuestInformation, GuestIntegrationSettings,
    GuestIpAddress, GuestOsInfo, SpiceAgentStatus,
};
use veyron_core::ids::VmId;
use veyron_core::vm::state::VmPowerState;
use virt::domain::Domain;
use virt::sys;

use crate::error::map_virt_error;
use crate::guest_xml::parse_guest_integration;

const AGENT_TIMEOUT: i32 = 5;
const FILE_CHUNK: usize = 48 * 1024;

const ALLOWED_COMMANDS: &[&str] = &[
    "guest-ping",
    "guest-info",
    "guest-network-get-interfaces",
    "guest-get-osinfo",
    "guest-get-host-name",
    "guest-get-fsinfo",
    "guest-get-time",
    "guest-set-time",
    "guest-fsfreeze-freeze",
    "guest-fsfreeze-thaw",
    "guest-fsfreeze-status",
    "guest-shutdown",
    "guest-file-open",
    "guest-file-write",
    "guest-file-close",
];

pub fn guest_information(
    domain: &Domain,
    id: &VmId,
    state: VmPowerState,
    xml: &str,
) -> GuestInformation {
    let integration = parse_guest_integration(xml);
    if !matches!(state, VmPowerState::Running | VmPowerState::Paused) {
        return GuestInformation::powered_off(id.clone(), integration);
    }
    let guest_agent = probe_guest_agent(domain, integration.guest_agent_channel);
    let spice_agent = probe_spice_agent(domain, xml, &integration);
    let mut os = GuestOsInfo::default();
    let mut hostname = String::new();
    let addresses = guest_addresses(domain).unwrap_or_default();
    let mut filesystems = Vec::new();
    if guest_agent.health == AgentHealth::Connected {
        if let Ok(json) = agent_command(domain, "guest-get-osinfo", None) {
            os = parse_guest_osinfo(&json);
        }
        if let Ok(json) = agent_command(domain, "guest-get-host-name", None) {
            hostname = json_string_field(&json, "host-name").unwrap_or_default();
        }
        filesystems = guest_filesystems(domain).unwrap_or_default();
    }
    GuestInformation {
        vm_id: id.clone(),
        state,
        requirements: veyron_core::guest::guest_requirements(&integration),
        guest_agent,
        spice_agent,
        os,
        hostname,
        addresses,
        filesystems,
        applications: Vec::new(),
        integration,
    }
}

pub fn probe_guest_agent(domain: &Domain, configured: bool) -> GuestAgentStatus {
    if !configured {
        return GuestAgentStatus::unavailable(
            false,
            "the QEMU guest agent channel is not configured on this virtual machine",
        );
    }
    match agent_command(domain, "guest-ping", None) {
        Ok(_) => match agent_command(domain, "guest-info", None) {
            Ok(json) => {
                let (version, supported_commands) = parse_guest_agent_info(&json);
                GuestAgentStatus {
                    configured: true,
                    health: AgentHealth::Connected,
                    version,
                    supported_commands,
                    message: "QEMU Guest Agent is connected".into(),
                }
            }
            Err(error) => GuestAgentStatus {
                configured: true,
                health: AgentHealth::Unresponsive,
                version: String::new(),
                supported_commands: Vec::new(),
                message: format!("guest agent ping succeeded but guest-info failed: {error}"),
            },
        },
        Err(error) => GuestAgentStatus {
            configured: true,
            health: classify_agent_error(&error),
            version: String::new(),
            supported_commands: Vec::new(),
            message: format!(
                "QEMU Guest Agent is not responding. Install and start qemu-guest-agent in the guest. {error}"
            ),
        },
    }
}

pub fn probe_spice_agent(
    domain: &Domain,
    xml: &str,
    integration: &GuestIntegrationSettings,
) -> SpiceAgentStatus {
    if !integration.spice_agent_channel {
        return SpiceAgentStatus {
            configured: false,
            health: AgentHealth::NotConfigured,
            clipboard_configured: integration.clipboard_enabled,
            display_resize_supported: false,
            message: "the SPICE agent channel is not configured".into(),
        };
    }
    if !xml.contains("type='spice'") && !xml.contains("type=\"spice\"") {
        return SpiceAgentStatus {
            configured: true,
            health: AgentHealth::Unavailable,
            clipboard_configured: integration.clipboard_enabled,
            display_resize_supported: false,
            message: "SPICE agent requires a SPICE display".into(),
        };
    }
    let connected = domain
        .xml_desc(0)
        .ok()
        .map(|live| spice_agent_port_open(&live))
        .unwrap_or(false);
    SpiceAgentStatus {
        configured: true,
        health: if connected {
            AgentHealth::Connected
        } else {
            AgentHealth::Unavailable
        },
        clipboard_configured: integration.clipboard_enabled,
        display_resize_supported: connected,
        message: if connected {
            "The guest opened the SPICE agent channel. Clipboard and display resize also need spice-vdagent in the guest desktop session.".into()
        } else {
            "The SPICE agent channel is configured, but spice-vdagent is not running in the guest"
                .into()
        },
    }
}

pub fn guest_shutdown_via_agent(domain: &Domain) -> Result<()> {
    agent_command(domain, "guest-shutdown", Some("{\"mode\":\"powerdown\"}"))?;
    Ok(())
}

pub fn guest_reboot_via_agent(domain: &Domain) -> Result<()> {
    domain
        .reboot(sys::VIR_DOMAIN_REBOOT_GUEST_AGENT)
        .map_err(|err| map_virt_error(err, "reboot guest through the guest agent"))
}

pub fn freeze_guest_filesystems(domain: &Domain) -> Result<u32> {
    // SAFETY: `domain` is a live libvirt handle owned by `Domain`. A null
    // mount list asks libvirt to freeze every mounted filesystem. The call
    // does not take ownership of the domain pointer.
    match unsafe { sys::virDomainFSFreeze(domain.as_ptr(), std::ptr::null_mut(), 0, 0) } {
        value if value >= 0 => Ok(value as u32),
        _ => {
            agent_command(domain, "guest-fsfreeze-freeze", None)?;
            Ok(0)
        }
    }
}

pub fn thaw_guest_filesystems(domain: &Domain) -> Result<u32> {
    // SAFETY: `domain` is a live libvirt handle owned by `Domain`. A null
    // mount list asks libvirt to thaw every mounted filesystem. The call
    // does not take ownership of the domain pointer.
    match unsafe { sys::virDomainFSThaw(domain.as_ptr(), std::ptr::null_mut(), 0, 0) } {
        value if value >= 0 => Ok(value as u32),
        _ => {
            agent_command(domain, "guest-fsfreeze-thaw", None)?;
            Ok(0)
        }
    }
}

pub fn sync_guest_time(domain: &Domain) -> Result<()> {
    agent_command(domain, "guest-set-time", None)?;
    Ok(())
}

pub fn transfer_file(domain: &Domain, request: &GuestFileTransferRequest) -> Result<()> {
    request.validate()?;
    let host = veyron_core::guest::validate_host_file(&request.host_path)?;
    let mut file = fs::File::open(&host).map_err(|err| {
        Error::PermissionDenied(format!("could not read {}: {err}", host.display()))
    })?;
    let open = agent_command(
        domain,
        "guest-file-open",
        Some(&format!(
            "{{\"path\":{},\"mode\":\"w\"}}",
            json_escape(&request.guest_path)
        )),
    )?;
    let handle = json_return_number(&open).ok_or_else(|| {
        Error::Hypervisor("guest agent did not return a file handle for the transfer".into())
    })?;
    let mut buffer = vec![0u8; FILE_CHUNK];
    let transfer = (|| -> Result<()> {
        loop {
            let read = file.read(&mut buffer).map_err(|err| {
                Error::PermissionDenied(format!("could not read {}: {err}", host.display()))
            })?;
            if read == 0 {
                break;
            }
            let encoded = base64_encode(&buffer[..read]);
            agent_command(
                domain,
                "guest-file-write",
                Some(&format!(
                    "{{\"handle\":{handle},\"buf-b64\":\"{encoded}\"}}"
                )),
            )?;
        }
        Ok(())
    })();
    let close = agent_command(
        domain,
        "guest-file-close",
        Some(&format!("{{\"handle\":{handle}}}")),
    );
    transfer?;
    close?;
    Ok(())
}

pub fn agent_command(domain: &Domain, execute: &str, arguments: Option<&str>) -> Result<String> {
    if !ALLOWED_COMMANDS.contains(&execute) {
        return Err(Error::InvalidConfig(format!(
            "guest command {execute} is not allowed"
        )));
    }
    let payload = match arguments {
        Some(arguments) => format!("{{\"execute\":\"{execute}\",\"arguments\":{arguments}}}"),
        None => format!("{{\"execute\":\"{execute}\"}}"),
    };
    domain
        .qemu_agent_command(&payload, AGENT_TIMEOUT, 0)
        .map_err(|err| map_virt_error(err, execute))
}

fn guest_addresses(domain: &Domain) -> Result<Vec<GuestIpAddress>> {
    let interfaces = domain
        .interface_addresses(sys::VIR_DOMAIN_INTERFACE_ADDRESSES_SRC_AGENT, 0)
        .or_else(|_| domain.interface_addresses(sys::VIR_DOMAIN_INTERFACE_ADDRESSES_SRC_LEASE, 0))
        .map_err(|err| map_virt_error(err, "read guest interface addresses"))?;
    let mut addresses = Vec::new();
    for interface in interfaces {
        for addr in interface.addrs {
            addresses.push(GuestIpAddress {
                interface: interface.name.clone(),
                mac_address: interface.hwaddr.clone().unwrap_or_default(),
                address: addr.addr,
                prefix: addr.prefix as u32,
                family: if addr.typed == 1 { "ipv6" } else { "ipv4" }.into(),
            });
        }
    }
    Ok(addresses)
}

fn guest_filesystems(domain: &Domain) -> Result<Vec<GuestFilesystemInfo>> {
    let json = agent_command(domain, "guest-get-fsinfo", None)?;
    Ok(parse_guest_filesystems(&json))
}

fn parse_guest_filesystems(json: &str) -> Vec<GuestFilesystemInfo> {
    let Ok(reply) = serde_json::from_str::<serde_json::Value>(json) else {
        return Vec::new();
    };
    let text =
        |item: &serde_json::Value, key: &str| item[key].as_str().unwrap_or_default().to_string();
    reply["return"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|item| GuestFilesystemInfo {
            mountpoint: text(item, "mountpoint"),
            name: text(item, "name"),
            fstype: text(item, "type"),
            total_bytes: item["total-bytes"].as_u64().unwrap_or(0),
            used_bytes: item["used-bytes"].as_u64().unwrap_or(0),
        })
        .filter(|item| !item.mountpoint.is_empty())
        .collect()
}

/// True when the guest opened the SPICE agent port. A channel that is only
/// defined reports `state='disconnected'`.
fn spice_agent_port_open(live_xml: &str) -> bool {
    live_xml
        .split("<target ")
        .filter_map(|rest| rest.split('>').next())
        .any(|target| {
            target.contains("name='com.redhat.spice.0'") && target.contains("state='connected'")
        })
}

fn classify_agent_error(error: &Error) -> AgentHealth {
    let text = error.to_string().to_ascii_lowercase();
    if text.contains("not responding")
        || text.contains("timeout")
        || text.contains("timed out")
        || text.contains("unresponsive")
    {
        AgentHealth::Unresponsive
    } else {
        AgentHealth::Unavailable
    }
}

fn json_return_number(json: &str) -> Option<i64> {
    let start = json.find("\"return\"")?;
    let rest = json[start + 8..]
        .trim_start()
        .strip_prefix(':')?
        .trim_start();
    let digits: String = rest
        .chars()
        .take_while(|ch| ch.is_ascii_digit() || *ch == '-')
        .collect();
    digits.parse().ok()
}

fn json_escape(value: &str) -> String {
    format!(
        "\"{}\"",
        value
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('\n', "\\n")
    )
}

fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in input.chunks(3) {
        let a = chunk[0] as u32;
        let b = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let c = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let triple = (a << 16) | (b << 8) | c;
        out.push(TABLE[((triple >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3F) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((triple >> 6) & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(triple & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

/// Brief wait used by tests that need the guest agent socket to appear.
pub fn wait_for_agent(domain: &Domain, attempts: u32) -> GuestAgentStatus {
    let mut status = probe_guest_agent(domain, true);
    for _ in 0..attempts {
        if status.health == AgentHealth::Connected {
            return status;
        }
        thread::sleep(Duration::from_millis(200));
        status = probe_guest_agent(domain, true);
    }
    status
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disallowed_guest_commands_are_rejected_before_libvirt() {
        assert!(!ALLOWED_COMMANDS.contains(&"guest-exec"));
        assert!(!ALLOWED_COMMANDS.contains(&"guest-exec-status"));
    }

    #[test]
    fn base64_encodes_short_payloads() {
        assert_eq!(base64_encode(b"veyron"), "dmV5cm9u");
        assert_eq!(base64_encode(b"ab"), "YWI=");
    }

    #[test]
    fn unavailable_agent_status_is_structured() {
        let status = GuestAgentStatus::unavailable(true, "not connected");
        assert_eq!(status.health, AgentHealth::Unavailable);
        let missing = GuestAgentStatus::unavailable(false, "no channel");
        assert_eq!(missing.health, AgentHealth::NotConfigured);
    }

    #[test]
    fn agent_replies_are_parsed_per_filesystem() {
        assert_eq!(json_return_number(r#"{"return": 7}"#), Some(7));
        let json = r#"{"return":[
            {"name":"vda3","total-bytes":2048,"mountpoint":"/","disk":[{"dev":"/dev/vda3"}],"used-bytes":12,"type":"ext4"},
            {"name":"vda1","mountpoint":"/boot","disk":[],"type":"vfat"}]}"#;
        let filesystems = parse_guest_filesystems(json);
        assert_eq!(filesystems.len(), 2);
        assert_eq!(filesystems[0].name, "vda3");
        assert_eq!(filesystems[0].fstype, "ext4");
        assert_eq!(filesystems[0].used_bytes, 12);
        assert_eq!(filesystems[1].mountpoint, "/boot");
        assert_eq!(filesystems[1].total_bytes, 0);
        assert!(parse_guest_filesystems("not json").is_empty());
    }

    #[test]
    fn a_defined_spice_channel_is_not_a_connected_agent() {
        let xml = |state: &str| {
            format!(
                "<channel type='unix'><target type='virtio' name='org.qemu.guest_agent.0' state='connected'/></channel><channel type='spicevmc'><target type='virtio' name='com.redhat.spice.0'{state}/></channel>"
            )
        };
        assert!(!spice_agent_port_open(&xml("")));
        assert!(!spice_agent_port_open(&xml(" state='disconnected'")));
        assert!(spice_agent_port_open(&xml(" state='connected'")));
    }
}
