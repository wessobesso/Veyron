use crate::error::{Error, Result};
use crate::ids::VmId;
use crate::vm::config::{NetworkAttachment, NetworkModel};
use crate::vm::settings::validate_mac;
use crate::vm::state::VmPowerState;

/// Forwarding mode of a libvirt virtual network.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VirtualNetworkMode {
    Nat,
    Isolated,
    Bridged,
    Other,
}

impl VirtualNetworkMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Nat => "NAT",
            Self::Isolated => "isolated",
            Self::Bridged => "bridged",
            Self::Other => "other",
        }
    }
}

/// Activity of a libvirt virtual network.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VirtualNetworkState {
    Active,
    Inactive,
}

impl VirtualNetworkState {
    pub fn label(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Inactive => "inactive",
        }
    }
}

/// IPv4 DHCP lease range.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DhcpRange {
    pub start: String,
    pub end: String,
}

/// Static DHCP reservation keyed by guest MAC address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DhcpReservation {
    pub mac: String,
    pub ip: String,
    pub name: String,
}

/// DNS entries that libvirt can publish for a virtual network.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DnsConfig {
    pub forwarders: Vec<String>,
    pub hosts: Vec<DnsHost>,
}

impl DnsConfig {
    pub fn is_empty(&self) -> bool {
        self.forwarders.is_empty() && self.hosts.is_empty()
    }
}

/// Static DNS hostname mapping.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DnsHost {
    pub ip: String,
    pub hostname: String,
}

/// Guest currently attached to a virtual network.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectedGuest {
    pub id: VmId,
    pub name: String,
    pub running: bool,
}

/// Host bridge discovered without modifying host networking.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostBridge {
    pub name: String,
}

/// Whether guests of a network can get an address and reach the internet.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct NetworkHealth {
    /// What stops them, with the way out.
    pub problems: Vec<String>,
    /// What may be normal, but helps to find a problem in the guest.
    pub notes: Vec<String>,
    /// The commands that let the guests through the firewall of the host.
    /// Veyron can run exactly these after an administrator agreed.
    pub missing_rules: Vec<String>,
}

impl NetworkHealth {
    pub fn is_good(&self) -> bool {
        self.problems.is_empty()
    }

    pub fn summary(&self) -> String {
        let mut parts = self.problems.clone();
        if !self.missing_rules.is_empty() {
            parts.push(format!(
                "These rules are missing:\n{}",
                self.missing_rules.join("\n")
            ));
        }
        parts.extend(self.notes.iter().cloned());
        if parts.is_empty() {
            "No problem found".into()
        } else {
            parts.join("\n\n")
        }
    }
}

/// What the user should know about the networks that a machine uses.
pub fn guest_network_warning(
    networks: &[VirtualNetworkSummary],
    interfaces: &[VmNicInfo],
) -> Option<String> {
    let affected = networks
        .iter()
        .filter(|network| !network.health.is_good())
        .find(|network| {
            interfaces.iter().any(|nic| {
                nic.source == network.name
                    && matches!(
                        nic.attachment,
                        NetworkAttachment::Nat | NetworkAttachment::HostOnly
                    )
            })
        })?;
    Some(format!(
        "The guest will have no working network. {} Open Networks to repair it.",
        affected.health.problems.join(" ")
    ))
}

/// Inventory row and details for a libvirt virtual network.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VirtualNetworkSummary {
    pub name: String,
    pub uuid: String,
    pub state: VirtualNetworkState,
    pub active: bool,
    pub persistent: bool,
    pub autostart: bool,
    pub mode: VirtualNetworkMode,
    pub forwarding: String,
    pub bridge: String,
    pub ipv4_address: String,
    pub netmask: String,
    pub prefix: u8,
    pub subnet: String,
    pub dhcp_enabled: bool,
    pub dhcp_ranges: Vec<DhcpRange>,
    pub reservations: Vec<DhcpReservation>,
    pub dns: DnsConfig,
    pub connected_guests: Vec<ConnectedGuest>,
    pub health: NetworkHealth,
}

impl VirtualNetworkSummary {
    pub fn ipv4_summary(&self) -> String {
        if self.ipv4_address.is_empty() {
            "no IPv4 address".into()
        } else if self.subnet.is_empty() {
            self.ipv4_address.clone()
        } else {
            format!("{} · {}", self.ipv4_address, self.subnet)
        }
    }

    pub fn dhcp_summary(&self) -> String {
        if !self.dhcp_enabled {
            return "DHCP disabled".into();
        }
        let ranges: Vec<String> = self
            .dhcp_ranges
            .iter()
            .map(|range| format!("{}-{}", range.start, range.end))
            .collect();
        let reservations = self.reservations.len();
        if ranges.is_empty() {
            format!("DHCP enabled · {reservations} reservation(s)")
        } else {
            format!("DHCP {} · {reservations} reservation(s)", ranges.join(", "))
        }
    }

    pub fn guests_summary(&self) -> String {
        if self.connected_guests.is_empty() {
            "no connected guests".into()
        } else {
            self.connected_guests
                .iter()
                .map(|guest| {
                    if guest.running {
                        format!("{} (running)", guest.name)
                    } else {
                        guest.name.clone()
                    }
                })
                .collect::<Vec<_>>()
                .join(", ")
        }
    }
}

/// One network interface attached to a virtual machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VmNicInfo {
    pub index: usize,
    pub mac_address: String,
    pub model: NetworkModel,
    pub attachment: NetworkAttachment,
    pub source: String,
}

impl VmNicInfo {
    pub fn source_label(&self) -> String {
        match self.attachment {
            NetworkAttachment::Isolated if self.source.is_empty() => "user-mode".into(),
            _ if self.source.is_empty() => "unspecified".into(),
            _ => self.source.clone(),
        }
    }
}

/// Network interfaces attached to one virtual machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VmNicInventory {
    pub id: VmId,
    pub interfaces: Vec<VmNicInfo>,
}

/// Reviewed change before applying interface edits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NicChangeReview {
    pub changes: Vec<(String, String)>,
}

/// Request to define a new inactive virtual network.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateNetworkRequest {
    pub name: String,
    pub mode: VirtualNetworkMode,
    pub subnet: String,
    pub prefix: u8,
    pub ipv4_address: String,
    pub netmask: String,
    pub dhcp_enabled: bool,
    pub dhcp_start: String,
    pub dhcp_end: String,
    pub reservations: Vec<DhcpReservation>,
    pub dns_forwarders: Vec<String>,
    pub dns_hosts: Vec<DnsHost>,
    pub bridge: String,
    pub available_bridges: Vec<String>,
    pub confirmed: bool,
}

/// Request to rewrite an inactive virtual network definition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateNetworkRequest {
    pub name: String,
    pub mode: VirtualNetworkMode,
    pub subnet: String,
    pub prefix: u8,
    pub ipv4_address: String,
    pub netmask: String,
    pub dhcp_enabled: bool,
    pub dhcp_start: String,
    pub dhcp_end: String,
    pub reservations: Vec<DhcpReservation>,
    pub dns_forwarders: Vec<String>,
    pub dns_hosts: Vec<DnsHost>,
    pub bridge: String,
    pub available_bridges: Vec<String>,
    pub confirmed: bool,
}

/// Request to delete a virtual network after confirmation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeleteNetworkRequest {
    pub name: String,
    pub confirmed: bool,
}

/// Request to start an inactive virtual network.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartNetworkRequest {
    pub name: String,
}

/// Request to stop an active virtual network.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StopNetworkRequest {
    pub name: String,
}

/// Request to attach an additional interface to a guest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachNicRequest {
    pub vm_id: VmId,
    pub attachment: NetworkAttachment,
    pub source: String,
    pub model: NetworkModel,
    pub mac_address: String,
    /// Request live and persistent attachment of a restricted isolated NIC.
    pub live: bool,
    /// Required for live attachment because it changes a running guest.
    pub confirmed: bool,
}

/// Request to detach an interface after confirmation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetachNicRequest {
    pub vm_id: VmId,
    pub index: usize,
    pub confirmed: bool,
}

/// Request to change one interface on a powered-off guest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateNicRequest {
    pub vm_id: VmId,
    pub index: usize,
    pub attachment: NetworkAttachment,
    pub source: String,
    pub model: NetworkModel,
    pub mac_address: String,
}

/// Request to apply a reviewed set of interface changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplyNicChangesRequest {
    pub vm_id: VmId,
    pub original: Vec<VmNicInfo>,
    pub edited: Vec<VmNicInfo>,
    pub confirmed: bool,
}

impl CreateNetworkRequest {
    pub fn validate(&self) -> Result<()> {
        if !self.confirmed {
            return Err(Error::ConfirmationRequired);
        }
        validate_network_definition(
            &self.name,
            self.mode,
            &self.subnet,
            self.prefix,
            &self.ipv4_address,
            &self.netmask,
            self.dhcp_enabled,
            &self.dhcp_start,
            &self.dhcp_end,
            &self.reservations,
            &self.dns_forwarders,
            &self.dns_hosts,
            &self.bridge,
            &self.available_bridges,
        )
    }
}

impl UpdateNetworkRequest {
    pub fn validate(&self) -> Result<()> {
        if !self.confirmed {
            return Err(Error::ConfirmationRequired);
        }
        validate_network_name(&self.name)?;
        validate_network_definition(
            &self.name,
            self.mode,
            &self.subnet,
            self.prefix,
            &self.ipv4_address,
            &self.netmask,
            self.dhcp_enabled,
            &self.dhcp_start,
            &self.dhcp_end,
            &self.reservations,
            &self.dns_forwarders,
            &self.dns_hosts,
            &self.bridge,
            &self.available_bridges,
        )
    }
}

impl DeleteNetworkRequest {
    pub fn validate(&self) -> Result<()> {
        validate_network_name(&self.name)?;
        if !self.confirmed {
            return Err(Error::NetworkDeleteConfirmationRequired);
        }
        Ok(())
    }
}

impl StartNetworkRequest {
    pub fn validate(&self) -> Result<()> {
        validate_network_name(&self.name)
    }
}

impl StopNetworkRequest {
    pub fn validate(&self) -> Result<()> {
        validate_network_name(&self.name)
    }
}

impl AttachNicRequest {
    pub fn validate(&self) -> Result<()> {
        validate_nic(self.attachment, &self.source, &self.mac_address)?;
        if self.live {
            if !self.confirmed {
                return Err(Error::ConfirmationRequired);
            }
            if self.attachment != NetworkAttachment::Isolated
                || !self.source.trim().is_empty()
                || self.model != NetworkModel::Virtio
            {
                return Err(Error::InvalidConfig(
                    "live NIC attachment currently supports only an isolated QEMU user-mode VirtIO interface".into(),
                ));
            }
        }
        Ok(())
    }
}

impl DetachNicRequest {
    pub fn validate(&self) -> Result<()> {
        if !self.confirmed {
            return Err(Error::NicDetachConfirmationRequired);
        }
        Ok(())
    }
}

impl UpdateNicRequest {
    pub fn validate(&self) -> Result<()> {
        validate_nic(self.attachment, &self.source, &self.mac_address)
    }
}

impl ApplyNicChangesRequest {
    pub fn validate(&self) -> Result<()> {
        if !self.confirmed {
            return Err(Error::ConfirmationRequired);
        }
        review_nic_changes(&self.original, &self.edited)?;
        for nic in &self.edited {
            validate_nic(nic.attachment, &nic.source, &nic.mac_address)?;
        }
        Ok(())
    }
}

pub fn require_offline_nics(state: VmPowerState) -> Result<()> {
    if matches!(state, VmPowerState::ShutOff) {
        Ok(())
    } else {
        Err(Error::InvalidState(
            "network interfaces can be changed only while the virtual machine is powered off"
                .into(),
        ))
    }
}

pub fn require_running_nic_attach(state: VmPowerState) -> Result<()> {
    if state == VmPowerState::Running {
        Ok(())
    } else {
        Err(Error::InvalidState(
            "live NIC attachment requires a running virtual machine".into(),
        ))
    }
}

pub fn require_inactive_network(active: bool) -> Result<()> {
    if active {
        Err(Error::InvalidState(
            "virtual network definitions can be edited only while the network is inactive".into(),
        ))
    } else {
        Ok(())
    }
}

pub fn refuse_network_with_guests(network: &VirtualNetworkSummary) -> Result<()> {
    if network.connected_guests.is_empty() {
        Ok(())
    } else {
        Err(Error::InvalidConfig(format!(
            "network {} still has connected guests: {}. Detach those interfaces before deleting the network.",
            network.name,
            network.guests_summary()
        )))
    }
}

pub fn refuse_stop_with_running_guests(network: &VirtualNetworkSummary) -> Result<()> {
    let running: Vec<&str> = network
        .connected_guests
        .iter()
        .filter(|guest| guest.running)
        .map(|guest| guest.name.as_str())
        .collect();
    if running.is_empty() {
        Ok(())
    } else {
        Err(Error::InvalidState(format!(
            "network {} still has running guests: {}. Stop or disconnect those guests before stopping the network.",
            network.name,
            running.join(", ")
        )))
    }
}

pub fn validate_network_name(name: &str) -> Result<()> {
    let name = name.trim();
    if name.is_empty() {
        return Err(Error::InvalidConfig(
            "network name must not be empty".into(),
        ));
    }
    if name.len() > 64 {
        return Err(Error::InvalidConfig(
            "network name must be 64 characters or fewer".into(),
        ));
    }
    if !name
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
    {
        return Err(Error::InvalidConfig(
            "network name may contain only letters, digits, '.', '-' and '_'".into(),
        ));
    }
    Ok(())
}

pub fn validate_ipv4(value: &str) -> Result<u32> {
    let parts: Vec<&str> = value.trim().split('.').collect();
    if parts.len() != 4 {
        return Err(Error::InvalidConfig(format!(
            "IPv4 address '{value}' must use dotted decimal form"
        )));
    }
    let mut packed = 0u32;
    for part in parts {
        let octet = part.parse::<u8>().map_err(|_| {
            Error::InvalidConfig(format!("IPv4 address '{value}' contains an invalid octet"))
        })?;
        packed = (packed << 8) | u32::from(octet);
    }
    Ok(packed)
}

pub fn prefix_to_netmask(prefix: u8) -> Result<String> {
    if !(8..=30).contains(&prefix) {
        return Err(Error::InvalidConfig(
            "IPv4 prefix must be between /8 and /30".into(),
        ));
    }
    let mask = if prefix == 0 {
        0
    } else {
        u32::MAX << (32 - prefix)
    };
    Ok(format!(
        "{}.{}.{}.{}",
        (mask >> 24) & 0xff,
        (mask >> 16) & 0xff,
        (mask >> 8) & 0xff,
        mask & 0xff
    ))
}

pub fn netmask_to_prefix(netmask: &str) -> Result<u8> {
    let mask = validate_ipv4(netmask)?;
    let prefix = mask.leading_ones() as u8;
    let expected = if prefix == 0 {
        0
    } else {
        u32::MAX << (32 - prefix)
    };
    if mask != expected {
        return Err(Error::InvalidConfig(format!(
            "netmask '{netmask}' is not a contiguous IPv4 mask"
        )));
    }
    Ok(prefix)
}

pub fn parse_subnet(subnet: &str, prefix: u8) -> Result<(String, u8, String)> {
    let trimmed = subnet.trim();
    if trimmed.is_empty() {
        return Err(Error::InvalidConfig("a subnet is required".into()));
    }
    let (network, prefix) = if let Some((left, right)) = trimmed.split_once('/') {
        let parsed = right.parse::<u8>().map_err(|_| {
            Error::InvalidConfig(format!("subnet '{subnet}' has an invalid prefix"))
        })?;
        (left.trim().to_string(), parsed)
    } else {
        (trimmed.to_string(), prefix)
    };
    let prefix = if prefix == 0 { 24 } else { prefix };
    prefix_to_netmask(prefix)?;
    let network_ip = validate_ipv4(&network)?;
    let mask = validate_ipv4(&prefix_to_netmask(prefix)?)?;
    if network_ip & mask != network_ip {
        return Err(Error::InvalidConfig(format!(
            "subnet '{network}' is not aligned to /{prefix}"
        )));
    }
    Ok((network.clone(), prefix, format!("{network}/{prefix}")))
}

pub fn default_gateway(network: &str, prefix: u8) -> Result<String> {
    let network_ip = validate_ipv4(network)?;
    let _ = prefix_to_netmask(prefix)?;
    let gateway = network_ip.saturating_add(1);
    Ok(format_ipv4(gateway))
}

pub fn default_dhcp_range(network: &str, prefix: u8) -> Result<(String, String)> {
    let network_ip = validate_ipv4(network)?;
    let mask = validate_ipv4(&prefix_to_netmask(prefix)?)?;
    let broadcast = network_ip | !mask;
    if broadcast <= network_ip + 2 {
        return Err(Error::InvalidConfig(
            "subnet is too small for a DHCP range".into(),
        ));
    }
    Ok((format_ipv4(network_ip + 2), format_ipv4(broadcast - 1)))
}

pub fn format_ipv4(value: u32) -> String {
    format!(
        "{}.{}.{}.{}",
        (value >> 24) & 0xff,
        (value >> 16) & 0xff,
        (value >> 8) & 0xff,
        value & 0xff
    )
}

pub fn ip_in_subnet(ip: &str, network: &str, prefix: u8) -> Result<bool> {
    let address = validate_ipv4(ip)?;
    let network_ip = validate_ipv4(network)?;
    let mask = validate_ipv4(&prefix_to_netmask(prefix)?)?;
    Ok(address & mask == network_ip)
}

pub fn review_nic_changes(original: &[VmNicInfo], edited: &[VmNicInfo]) -> Result<NicChangeReview> {
    let mut changes = Vec::new();
    let shared = original.len().min(edited.len());
    for index in 0..shared {
        let left = &original[index];
        let right = &edited[index];
        if left.attachment != right.attachment {
            changes.push((
                format!("Interface {index} attachment"),
                format!(
                    "{} → {}",
                    attachment_label(left.attachment),
                    attachment_label(right.attachment)
                ),
            ));
        }
        if left.source != right.source {
            changes.push((
                format!("Interface {index} source"),
                format!("{} → {}", left.source_label(), right.source_label()),
            ));
        }
        if left.model != right.model {
            changes.push((
                format!("Interface {index} model"),
                format!("{} → {}", model_label(left.model), model_label(right.model)),
            ));
        }
        if left.mac_address != right.mac_address {
            changes.push((
                format!("Interface {index} MAC"),
                format!(
                    "{} → {}",
                    display_mac(&left.mac_address),
                    display_mac(&right.mac_address)
                ),
            ));
        }
    }
    for extra in edited.iter().skip(original.len()) {
        changes.push((
            format!("Attach interface {}", extra.index),
            format!(
                "{} · {} · {}",
                attachment_label(extra.attachment),
                extra.source_label(),
                model_label(extra.model)
            ),
        ));
    }
    for removed in original.iter().skip(edited.len()) {
        changes.push((
            format!("Detach interface {}", removed.index),
            format!(
                "{} · {} · {}",
                attachment_label(removed.attachment),
                removed.source_label(),
                display_mac(&removed.mac_address)
            ),
        ));
    }
    if changes.is_empty() {
        return Err(Error::InvalidConfig(
            "no network interface changes are pending".into(),
        ));
    }
    Ok(NicChangeReview { changes })
}

pub fn attachment_label(attachment: NetworkAttachment) -> &'static str {
    match attachment {
        NetworkAttachment::Nat => "NAT",
        NetworkAttachment::Bridged => "bridged",
        NetworkAttachment::HostOnly => "host-only",
        NetworkAttachment::Isolated => "user-mode",
        NetworkAttachment::Macvtap => "macvtap",
    }
}

pub fn model_label(model: NetworkModel) -> &'static str {
    match model {
        NetworkModel::Virtio => "virtio",
        NetworkModel::E1000 => "e1000",
        NetworkModel::Rtl8139 => "rtl8139",
    }
}

fn display_mac(mac: &str) -> String {
    if mac.trim().is_empty() {
        "auto".into()
    } else {
        mac.to_string()
    }
}

fn validate_nic(attachment: NetworkAttachment, source: &str, mac: &str) -> Result<()> {
    if matches!(
        attachment,
        NetworkAttachment::Bridged | NetworkAttachment::Macvtap
    ) && source.trim().is_empty()
    {
        return Err(Error::InvalidConfig(
            "bridged and macvtap interfaces require a host source".into(),
        ));
    }
    if matches!(
        attachment,
        NetworkAttachment::Nat | NetworkAttachment::HostOnly
    ) && source.trim().is_empty()
    {
        return Err(Error::InvalidConfig(
            "NAT and host-only interfaces require a virtual network name".into(),
        ));
    }
    if !mac.trim().is_empty() {
        validate_mac(mac)?;
    }
    Ok(())
}

fn validate_network_definition(
    name: &str,
    mode: VirtualNetworkMode,
    subnet: &str,
    prefix: u8,
    ipv4_address: &str,
    netmask: &str,
    dhcp_enabled: bool,
    dhcp_start: &str,
    dhcp_end: &str,
    reservations: &[DhcpReservation],
    dns_forwarders: &[String],
    dns_hosts: &[DnsHost],
    bridge: &str,
    available_bridges: &[String],
) -> Result<()> {
    validate_network_name(name)?;
    match mode {
        VirtualNetworkMode::Other => {
            return Err(Error::InvalidConfig(
                "this network mode cannot be created or edited from Veyron".into(),
            ));
        }
        VirtualNetworkMode::Bridged => {
            let bridge = bridge.trim();
            if bridge.is_empty() {
                return Err(Error::InvalidConfig(
                    "a bridged network requires an existing host bridge".into(),
                ));
            }
            if available_bridges.is_empty() {
                return Err(Error::InvalidConfig(
                    "no host bridges are available for a bridged network".into(),
                ));
            }
            if !available_bridges.iter().any(|item| item == bridge) {
                return Err(Error::InvalidConfig(format!(
                    "host bridge '{bridge}' is not available"
                )));
            }
            return Ok(());
        }
        VirtualNetworkMode::Nat | VirtualNetworkMode::Isolated => {}
    }

    let (network, prefix, _) = parse_subnet(subnet, prefix)?;
    let netmask = if netmask.trim().is_empty() {
        prefix_to_netmask(prefix)?
    } else {
        netmask.trim().to_string()
    };
    if netmask_to_prefix(&netmask)? != prefix {
        return Err(Error::InvalidConfig(
            "netmask does not match the subnet prefix".into(),
        ));
    }
    let gateway = if ipv4_address.trim().is_empty() {
        default_gateway(&network, prefix)?
    } else {
        ipv4_address.trim().to_string()
    };
    if !ip_in_subnet(&gateway, &network, prefix)? {
        return Err(Error::InvalidConfig(
            "gateway address must belong to the configured subnet".into(),
        ));
    }

    if dhcp_enabled {
        let start = if dhcp_start.trim().is_empty() {
            default_dhcp_range(&network, prefix)?.0
        } else {
            dhcp_start.trim().to_string()
        };
        let end = if dhcp_end.trim().is_empty() {
            default_dhcp_range(&network, prefix)?.1
        } else {
            dhcp_end.trim().to_string()
        };
        let start_ip = validate_ipv4(&start)?;
        let end_ip = validate_ipv4(&end)?;
        if start_ip > end_ip {
            return Err(Error::InvalidConfig(
                "DHCP range start must not be after the end address".into(),
            ));
        }
        if !ip_in_subnet(&start, &network, prefix)? || !ip_in_subnet(&end, &network, prefix)? {
            return Err(Error::InvalidConfig(
                "DHCP range must stay inside the configured subnet".into(),
            ));
        }
        if start == gateway || end == gateway {
            return Err(Error::InvalidConfig(
                "DHCP range must not include the gateway address".into(),
            ));
        }
    }

    let mut seen_macs = Vec::new();
    let mut seen_ips = Vec::new();
    for reservation in reservations {
        validate_mac(&reservation.mac)?;
        validate_ipv4(&reservation.ip)?;
        if !ip_in_subnet(&reservation.ip, &network, prefix)? {
            return Err(Error::InvalidConfig(format!(
                "DHCP reservation {} is outside the subnet",
                reservation.ip
            )));
        }
        if reservation.ip == gateway {
            return Err(Error::InvalidConfig(
                "DHCP reservation cannot use the gateway address".into(),
            ));
        }
        if seen_macs.iter().any(|mac| mac == &reservation.mac) {
            return Err(Error::InvalidConfig(
                "DHCP reservations must use unique MAC addresses".into(),
            ));
        }
        if seen_ips.iter().any(|ip| ip == &reservation.ip) {
            return Err(Error::InvalidConfig(
                "DHCP reservations must use unique IP addresses".into(),
            ));
        }
        seen_macs.push(reservation.mac.clone());
        seen_ips.push(reservation.ip.clone());
    }

    for forwarder in dns_forwarders {
        if !forwarder.trim().is_empty() {
            validate_ipv4(forwarder)?;
        }
    }
    for host in dns_hosts {
        if host.hostname.trim().is_empty() {
            return Err(Error::InvalidConfig(
                "DNS hostnames must not be empty".into(),
            ));
        }
        validate_ipv4(&host.ip)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nat_request() -> CreateNetworkRequest {
        CreateNetworkRequest {
            name: "veyron-nat".into(),
            mode: VirtualNetworkMode::Nat,
            subnet: "192.168.140.0/24".into(),
            prefix: 24,
            ipv4_address: String::new(),
            netmask: String::new(),
            dhcp_enabled: true,
            dhcp_start: "192.168.140.10".into(),
            dhcp_end: "192.168.140.200".into(),
            reservations: vec![DhcpReservation {
                mac: "52:54:00:aa:bb:cc".into(),
                ip: "192.168.140.20".into(),
                name: "guest".into(),
            }],
            dns_forwarders: vec!["1.1.1.1".into()],
            dns_hosts: vec![DnsHost {
                ip: "192.168.140.1".into(),
                hostname: "gateway".into(),
            }],
            bridge: String::new(),
            available_bridges: vec!["virbr0".into()],
            confirmed: true,
        }
    }

    #[test]
    fn nat_isolated_and_bridged_configs_validate() {
        nat_request().validate().unwrap();
        let mut isolated = nat_request();
        isolated.mode = VirtualNetworkMode::Isolated;
        isolated.validate().unwrap();

        let mut bridged = nat_request();
        bridged.mode = VirtualNetworkMode::Bridged;
        bridged.bridge = "virbr0".into();
        bridged.validate().unwrap();
    }

    #[test]
    fn missing_bridges_and_unknown_bridges_are_refused() {
        let mut bridged = nat_request();
        bridged.mode = VirtualNetworkMode::Bridged;
        bridged.bridge = "br0".into();
        bridged.available_bridges = vec!["virbr0".into()];
        assert!(matches!(bridged.validate(), Err(Error::InvalidConfig(_))));

        bridged.available_bridges.clear();
        bridged.bridge = "br0".into();
        assert!(matches!(bridged.validate(), Err(Error::InvalidConfig(_))));
    }

    #[test]
    fn dhcp_range_and_reservations_must_stay_in_subnet() {
        let mut request = nat_request();
        request.dhcp_start = "10.0.0.2".into();
        assert!(matches!(request.validate(), Err(Error::InvalidConfig(_))));
        request = nat_request();
        request.reservations[0].ip = "192.168.141.20".into();
        assert!(matches!(request.validate(), Err(Error::InvalidConfig(_))));
        request = nat_request();
        request.reservations[0].mac = "bad".into();
        assert!(matches!(request.validate(), Err(Error::InvalidConfig(_))));
        request = nat_request();
        request.dhcp_start = "192.168.140.200".into();
        request.dhcp_end = "192.168.140.10".into();
        assert!(matches!(request.validate(), Err(Error::InvalidConfig(_))));
    }

    #[test]
    fn create_and_delete_require_confirmation() {
        let mut request = nat_request();
        request.confirmed = false;
        assert!(matches!(
            request.validate(),
            Err(Error::ConfirmationRequired)
        ));
        let delete = DeleteNetworkRequest {
            name: "veyron-nat".into(),
            confirmed: false,
        };
        assert!(matches!(
            delete.validate(),
            Err(Error::NetworkDeleteConfirmationRequired)
        ));
    }

    #[test]
    fn live_nic_attach_is_confirmed_and_restricted_to_user_mode_virtio() {
        let mut request = AttachNicRequest {
            vm_id: VmId::new("live-nic"),
            attachment: NetworkAttachment::Isolated,
            source: String::new(),
            model: NetworkModel::Virtio,
            mac_address: String::new(),
            live: true,
            confirmed: false,
        };
        assert!(matches!(
            request.validate(),
            Err(Error::ConfirmationRequired)
        ));
        request.confirmed = true;
        request.validate().unwrap();

        request.attachment = NetworkAttachment::Nat;
        assert!(matches!(request.validate(), Err(Error::InvalidConfig(_))));
        request.attachment = NetworkAttachment::Isolated;
        request.model = NetworkModel::E1000;
        assert!(matches!(request.validate(), Err(Error::InvalidConfig(_))));
        assert!(require_running_nic_attach(VmPowerState::Running).is_ok());
        assert!(require_running_nic_attach(VmPowerState::ShutOff).is_err());
        assert!(require_running_nic_attach(VmPowerState::Paused).is_err());
    }

    #[test]
    fn multiple_interfaces_are_reviewed_before_apply() {
        let original = vec![VmNicInfo {
            index: 0,
            mac_address: "52:54:00:11:22:33".into(),
            model: NetworkModel::Virtio,
            attachment: NetworkAttachment::Nat,
            source: "default".into(),
        }];
        let edited = vec![
            VmNicInfo {
                index: 0,
                mac_address: "52:54:00:11:22:33".into(),
                model: NetworkModel::E1000,
                attachment: NetworkAttachment::Nat,
                source: "default".into(),
            },
            VmNicInfo {
                index: 1,
                mac_address: String::new(),
                model: NetworkModel::Virtio,
                attachment: NetworkAttachment::Isolated,
                source: String::new(),
            },
        ];
        let review = review_nic_changes(&original, &edited).unwrap();
        assert_eq!(review.changes.len(), 2);
        let unconfirmed = ApplyNicChangesRequest {
            vm_id: VmId::new("vm"),
            original: original.clone(),
            edited: edited.clone(),
            confirmed: false,
        };
        assert!(matches!(
            unconfirmed.validate(),
            Err(Error::ConfirmationRequired)
        ));
        ApplyNicChangesRequest {
            vm_id: VmId::new("vm"),
            original,
            edited,
            confirmed: true,
        }
        .validate()
        .unwrap();
    }

    #[test]
    fn detach_and_offline_edits_require_confirmation_and_power_off() {
        assert!(matches!(
            DetachNicRequest {
                vm_id: VmId::new("vm"),
                index: 0,
                confirmed: false,
            }
            .validate(),
            Err(Error::NicDetachConfirmationRequired)
        ));
        assert!(require_offline_nics(VmPowerState::ShutOff).is_ok());
        assert!(require_offline_nics(VmPowerState::Running).is_err());
        assert!(require_inactive_network(false).is_ok());
        assert!(require_inactive_network(true).is_err());
    }

    fn summary() -> VirtualNetworkSummary {
        VirtualNetworkSummary {
            name: "veyron-nat".into(),
            uuid: "11111111-1111-1111-1111-111111111111".into(),
            state: VirtualNetworkState::Active,
            active: true,
            persistent: true,
            autostart: false,
            mode: VirtualNetworkMode::Nat,
            forwarding: "nat".into(),
            bridge: "virbr1".into(),
            ipv4_address: "192.168.140.1".into(),
            netmask: "255.255.255.0".into(),
            prefix: 24,
            subnet: "192.168.140.0/24".into(),
            dhcp_enabled: true,
            dhcp_ranges: vec![DhcpRange {
                start: "192.168.140.2".into(),
                end: "192.168.140.254".into(),
            }],
            reservations: Vec::new(),
            dns: DnsConfig::default(),
            connected_guests: vec![ConnectedGuest {
                id: VmId::new("guest"),
                name: "guest".into(),
                running: true,
            }],
            health: Default::default(),
        }
    }

    #[test]
    fn connected_guests_block_delete_and_running_guests_block_stop() {
        let mut network = summary();
        assert!(refuse_network_with_guests(&network).is_err());
        assert!(refuse_stop_with_running_guests(&network).is_err());
        network.connected_guests[0].running = false;
        assert!(refuse_network_with_guests(&network).is_err());
        assert!(refuse_stop_with_running_guests(&network).is_ok());
        network.connected_guests.clear();
        refuse_network_with_guests(&network).unwrap();
    }

    #[test]
    fn a_machine_is_warned_only_about_its_own_network() {
        let nic = |source: &str, attachment| VmNicInfo {
            index: 1,
            mac_address: "52:54:00:00:00:01".into(),
            model: NetworkModel::Virtio,
            attachment,
            source: source.into(),
        };
        let mut network = summary();
        let name = network.name.clone();
        let own = [nic(&name, NetworkAttachment::Nat)];
        assert_eq!(guest_network_warning(&[network.clone()], &own), None);
        network.health.notes = vec!["no address yet".into()];
        assert_eq!(guest_network_warning(&[network.clone()], &own), None);
        network.health.problems = vec!["The firewall drops DHCP.".into()];
        network.health.missing_rules = vec!["ufw allow x".into()];
        assert!(network.health.summary().contains("ufw allow x"));
        let networks = [network];
        let warning = guest_network_warning(&networks, &own).unwrap();
        assert!(warning.contains("firewall") && warning.contains("Open Networks"));
        for other in [
            nic("other", NetworkAttachment::Nat),
            nic("", NetworkAttachment::Isolated),
            nic(&name, NetworkAttachment::Bridged),
        ] {
            assert_eq!(guest_network_warning(&networks, &[other]), None);
        }
    }
}
