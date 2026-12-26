use std::fs;
use std::path::Path;

use veyron_core::error::{Error, Result};
use veyron_core::ids::VmId;
use veyron_core::network::{
    ConnectedGuest, CreateNetworkRequest, DeleteNetworkRequest, HostBridge, StartNetworkRequest,
    StopNetworkRequest, UpdateNetworkRequest, VirtualNetworkSummary, VmNicInventory,
};
use virt::connect::Connect;
use virt::network::Network;
use virt::sys;

use crate::error::map_virt_error;
use crate::network_xml::{render_from_request, ParsedNetwork};
use crate::nic_xml::parse_nics;
use crate::report::if_absent;
use crate::state::map_domain_state;

const LIST_FLAGS: sys::virConnectListAllNetworksFlags =
    sys::VIR_CONNECT_LIST_NETWORKS_ACTIVE | sys::VIR_CONNECT_LIST_NETWORKS_INACTIVE;
const DOMAIN_FLAGS: sys::virConnectListAllDomainsFlags =
    sys::VIR_CONNECT_LIST_DOMAINS_ACTIVE | sys::VIR_CONNECT_LIST_DOMAINS_INACTIVE;

/// Discover existing host bridges from sysfs. Host configuration is not changed.
pub fn list_host_bridges() -> Result<Vec<HostBridge>> {
    let dir = Path::new("/sys/class/net");
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut bridges = Vec::new();
    let entries = fs::read_dir(dir).map_err(|err| {
        Error::Hypervisor(format!("could not inspect host network interfaces: {err}"))
    })?;
    for entry in entries {
        let entry = entry.map_err(|err| {
            Error::Hypervisor(format!("could not inspect host network interfaces: {err}"))
        })?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == "." || name == ".." {
            continue;
        }
        if entry.path().join("bridge").is_dir() {
            bridges.push(HostBridge { name });
        }
    }
    bridges.sort_by(|left, right| left.name.cmp(&right.name));
    Ok(bridges)
}

pub fn list_networks(conn: &Connect) -> Result<Vec<VirtualNetworkSummary>> {
    let networks = conn
        .list_all_networks(LIST_FLAGS)
        .map_err(|err| map_virt_error(err, "list virtual networks"))?;
    let guests = domain_attachments(conn)?;
    let mut rows = Vec::new();
    for network in networks {
        rows.push(summary_from_network(conn, &network, &guests)?);
    }
    rows.sort_by(|left, right| left.name.cmp(&right.name));
    Ok(rows)
}

pub fn get_network(conn: &Connect, name: &str) -> Result<VirtualNetworkSummary> {
    let network = lookup(conn, name)?;
    let guests = domain_attachments(conn)?;
    summary_from_network(conn, &network, &guests)
}

pub fn create_network(
    conn: &Connect,
    request: &CreateNetworkRequest,
) -> Result<VirtualNetworkSummary> {
    request.validate()?;
    if if_absent(|| conn.lookup_network_by_name(request.name.trim())).is_ok() {
        return Err(Error::AlreadyExists(format!(
            "virtual network {} already exists",
            request.name.trim()
        )));
    }
    let xml = render_from_request(
        request.name.trim(),
        None,
        request.mode,
        &request.subnet,
        request.prefix,
        &request.ipv4_address,
        &request.netmask,
        request.dhcp_enabled,
        &request.dhcp_start,
        &request.dhcp_end,
        &request.reservations,
        &request.dns_forwarders,
        &request.dns_hosts,
        &request.bridge,
        &[],
    )?;
    conn.define_network_xml(&xml)
        .map_err(|err| map_virt_error(err, "define virtual network"))?;
    get_network(conn, request.name.trim())
}

pub fn update_network(
    conn: &Connect,
    request: &UpdateNetworkRequest,
) -> Result<VirtualNetworkSummary> {
    request.validate()?;
    let network = lookup(conn, request.name.trim())?;
    let active = network
        .is_active()
        .map_err(|err| map_virt_error(err, "read network state"))?;
    veyron_core::network::require_inactive_network(active)?;
    let xml = network
        .xml_desc(sys::VIR_NETWORK_XML_INACTIVE)
        .or_else(|_| network.xml_desc(0))
        .map_err(|err| map_virt_error(err, "read network XML"))?;
    let parsed = ParsedNetwork::parse(&xml)?;
    let updated = render_from_request(
        request.name.trim(),
        Some(parsed.uuid.as_str()),
        request.mode,
        &request.subnet,
        request.prefix,
        &request.ipv4_address,
        &request.netmask,
        request.dhcp_enabled,
        &request.dhcp_start,
        &request.dhcp_end,
        &request.reservations,
        &request.dns_forwarders,
        &request.dns_hosts,
        &request.bridge,
        &parsed.extras,
    )?;
    conn.define_network_xml(&updated)
        .map_err(|err| map_virt_error(err, "update virtual network"))?;
    get_network(conn, request.name.trim())
}

pub fn start_network(
    conn: &Connect,
    request: &StartNetworkRequest,
) -> Result<VirtualNetworkSummary> {
    request.validate()?;
    let network = lookup(conn, request.name.trim())?;
    if network
        .is_active()
        .map_err(|err| map_virt_error(err, "read network state"))?
    {
        return Err(Error::InvalidState(format!(
            "virtual network {} is already active",
            request.name
        )));
    }
    network.create().map_err(|err| {
        let session = conn.uri().is_ok_and(|uri| uri.contains("session"));
        match map_virt_error(err, "start virtual network") {
            Error::PermissionDenied(_) if session => Error::PermissionDenied(
                "qemu:///session cannot start virtual networks, because creating the bridge \
                     needs administrator rights. Use a user-mode interface, or a network of \
                     qemu:///system"
                    .into(),
            ),
            other => other,
        }
    })?;
    get_network(conn, request.name.trim())
}

pub fn stop_network(conn: &Connect, request: &StopNetworkRequest) -> Result<VirtualNetworkSummary> {
    request.validate()?;
    let summary = get_network(conn, request.name.trim())?;
    veyron_core::network::refuse_stop_with_running_guests(&summary)?;
    let network = lookup(conn, request.name.trim())?;
    if !network
        .is_active()
        .map_err(|err| map_virt_error(err, "read network state"))?
    {
        return Err(Error::InvalidState(format!(
            "virtual network {} is already inactive",
            request.name
        )));
    }
    network
        .destroy()
        .map_err(|err| map_virt_error(err, "stop virtual network"))?;
    get_network(conn, request.name.trim())
}

pub fn delete_network(conn: &Connect, request: &DeleteNetworkRequest) -> Result<()> {
    request.validate()?;
    let summary = get_network(conn, request.name.trim())?;
    veyron_core::network::refuse_network_with_guests(&summary)?;
    let network = lookup(conn, request.name.trim())?;
    if network
        .is_active()
        .map_err(|err| map_virt_error(err, "read network state"))?
    {
        veyron_core::network::refuse_stop_with_running_guests(&summary)?;
        network
            .destroy()
            .map_err(|err| map_virt_error(err, "stop virtual network before delete"))?;
    }
    network
        .undefine()
        .map_err(|err| map_virt_error(err, "delete virtual network"))?;
    Ok(())
}

pub fn vm_nics(conn: &Connect, id: &VmId) -> Result<VmNicInventory> {
    let domain = if_absent(|| conn.lookup_domain_by_uuid_string(id.as_str()))
        .or_else(|_| conn.lookup_domain_by_name(id.as_str()))
        .map_err(|err| map_virt_error(err, &format!("lookup {}", id.as_str())))?;
    let xml = domain
        .xml_desc(sys::VIR_DOMAIN_XML_INACTIVE)
        .or_else(|_| domain.xml_desc(0))
        .map_err(|err| map_virt_error(err, "read domain XML"))?;
    Ok(VmNicInventory {
        id: id.clone(),
        interfaces: parse_nics(&xml),
    })
}

fn lookup(conn: &Connect, name: &str) -> Result<Network> {
    conn.lookup_network_by_name(name.trim())
        .map_err(|err| map_virt_error(err, &format!("lookup virtual network {}", name.trim())))
}

fn summary_from_network(
    conn: &Connect,
    network: &Network,
    guests: &[GuestAttachment],
) -> Result<VirtualNetworkSummary> {
    let name = network
        .name()
        .map_err(|err| map_virt_error(err, "read network name"))?;
    let uuid = network
        .uuid_string()
        .map_err(|err| map_virt_error(err, "read network UUID"))?;
    let active = network
        .is_active()
        .map_err(|err| map_virt_error(err, "read network state"))?;
    let persistent = network.is_persistent().unwrap_or(true);
    let autostart = network.autostart().unwrap_or(false);
    let live_bridge = network.bridge_name().unwrap_or_default();
    let xml = if active {
        network
            .xml_desc(0)
            .or_else(|_| network.xml_desc(sys::VIR_NETWORK_XML_INACTIVE))
    } else {
        network
            .xml_desc(sys::VIR_NETWORK_XML_INACTIVE)
            .or_else(|_| network.xml_desc(0))
    }
    .map_err(|err| map_virt_error(err, "read network XML"))?;
    let mut parsed = ParsedNetwork::parse(&xml)?;
    if parsed.name.is_empty() {
        parsed.name = name.clone();
    }
    if parsed.uuid.is_empty() {
        parsed.uuid = uuid;
    }
    let mut summary = parsed.into_summary(active, persistent, autostart, live_bridge);
    summary.connected_guests = guests
        .iter()
        .filter(|guest| guest_uses_network(guest, &summary))
        .map(|guest| ConnectedGuest {
            id: guest.id.clone(),
            name: guest.name.clone(),
            running: guest.running,
        })
        .collect();
    // Only there does libvirt run its networks on this computer.
    if conn.uri().is_ok_and(|uri| uri == "qemu:///system") {
        let macs = guests
            .iter()
            .filter(|guest| guest.running)
            .flat_map(|guest| {
                let own = guest
                    .interfaces
                    .iter()
                    .filter(|(source, _)| *source == summary.name);
                own.map(|(_, mac)| (guest.name.clone(), mac.clone()))
            })
            .collect::<Vec<_>>();
        summary.health = crate::network_health::Host::default().check(&summary, &macs);
    }
    Ok(summary)
}

struct GuestAttachment {
    id: VmId,
    name: String,
    running: bool,
    networks: Vec<String>,
    bridges: Vec<String>,
    /// Network and MAC address of each interface.
    interfaces: Vec<(String, String)>,
}

fn domain_attachments(conn: &Connect) -> Result<Vec<GuestAttachment>> {
    let domains = conn
        .list_all_domains(DOMAIN_FLAGS)
        .map_err(|err| map_virt_error(err, "list domains for network attachments"))?;
    let mut guests = Vec::new();
    for domain in domains {
        let name = domain.name().unwrap_or_default();
        let uuid = domain.uuid_string().unwrap_or_default();
        let running = domain
            .state()
            .map(|(state, _)| map_domain_state(state, false).is_active())
            .unwrap_or(false);
        let xml = domain
            .xml_desc(sys::VIR_DOMAIN_XML_INACTIVE)
            .or_else(|_| domain.xml_desc(0))
            .unwrap_or_default();
        let mut networks = Vec::new();
        let mut bridges = Vec::new();
        let mut interfaces = Vec::new();
        for nic in parse_nics(&xml) {
            match nic.attachment {
                veyron_core::vm::config::NetworkAttachment::Bridged
                | veyron_core::vm::config::NetworkAttachment::Macvtap => {
                    if !nic.source.is_empty() {
                        bridges.push(nic.source);
                    }
                }
                _ => {
                    if !nic.source.is_empty() {
                        interfaces.push((nic.source.clone(), nic.mac_address));
                        networks.push(nic.source);
                    }
                }
            }
        }
        guests.push(GuestAttachment {
            id: VmId::new(uuid),
            name,
            running,
            networks,
            bridges,
            interfaces,
        });
    }
    Ok(guests)
}

fn guest_uses_network(guest: &GuestAttachment, network: &VirtualNetworkSummary) -> bool {
    guest.networks.iter().any(|name| name == &network.name)
        || (!network.bridge.is_empty()
            && guest.bridges.iter().any(|bridge| bridge == &network.bridge))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_bridge_discovery_is_read_only() {
        let bridges = list_host_bridges().expect("discover bridges");
        for bridge in &bridges {
            assert!(!bridge.name.is_empty());
            assert!(Path::new("/sys/class/net")
                .join(&bridge.name)
                .join("bridge")
                .is_dir());
        }
    }
}
