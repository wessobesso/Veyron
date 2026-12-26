use veyron_core::error::{Error, Result};
use veyron_core::network::{
    default_dhcp_range, default_gateway, parse_subnet, prefix_to_netmask, DhcpRange,
    DhcpReservation, DnsConfig, DnsHost, VirtualNetworkMode, VirtualNetworkState,
    VirtualNetworkSummary,
};

use crate::domain_xml::escape;

/// Parsed libvirt network definition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedNetwork {
    pub name: String,
    pub uuid: String,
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
    pub extras: Vec<String>,
}

impl ParsedNetwork {
    pub fn parse(xml: &str) -> Result<Self> {
        if !xml.contains("<network") {
            return Err(Error::InvalidConfig("network XML is incomplete".into()));
        }
        let name = child_text(xml, "name").unwrap_or_default();
        let uuid = child_text(xml, "uuid").unwrap_or_default();
        let forwarding = first_element(xml, "forward")
            .and_then(|block| attr_of(block, "mode"))
            .unwrap_or_default();
        let mode = match forwarding.as_str() {
            "nat" | "route" => VirtualNetworkMode::Nat,
            "bridge" => VirtualNetworkMode::Bridged,
            "" => VirtualNetworkMode::Isolated,
            _ => VirtualNetworkMode::Other,
        };
        let bridge = first_element(xml, "bridge")
            .and_then(|block| attr_of(block, "name"))
            .unwrap_or_default();
        let ip_block = first_element(xml, "ip").unwrap_or("");
        let ipv4_address = attr_of(ip_block, "address").unwrap_or_default();
        let netmask = attr_of(ip_block, "netmask").unwrap_or_default();
        let prefix_attr = attr_of(ip_block, "prefix")
            .and_then(|value| value.parse::<u8>().ok())
            .unwrap_or(0);
        let prefix = if prefix_attr != 0 {
            prefix_attr
        } else if !netmask.is_empty() {
            veyron_core::network::netmask_to_prefix(&netmask).unwrap_or(24)
        } else {
            24
        };
        let subnet = subnet_from_address(&ipv4_address, prefix);
        let dhcp_block = first_element(ip_block, "dhcp").unwrap_or("");
        let dhcp_enabled = !dhcp_block.is_empty();
        let dhcp_ranges = elements(dhcp_block, "range")
            .into_iter()
            .map(|block| DhcpRange {
                start: attr_of(block, "start").unwrap_or_default(),
                end: attr_of(block, "end").unwrap_or_default(),
            })
            .filter(|range| !range.start.is_empty() && !range.end.is_empty())
            .collect();
        let reservations = elements(dhcp_block, "host")
            .into_iter()
            .map(|block| DhcpReservation {
                mac: attr_of(block, "mac").unwrap_or_default(),
                ip: attr_of(block, "ip").unwrap_or_default(),
                name: attr_of(block, "name").unwrap_or_default(),
            })
            .filter(|item| !item.mac.is_empty() && !item.ip.is_empty())
            .collect();
        let dns_block = first_element(xml, "dns").unwrap_or("");
        let dns = DnsConfig {
            forwarders: elements(dns_block, "forwarder")
                .into_iter()
                .filter_map(|block| attr_of(block, "addr"))
                .collect(),
            hosts: elements(dns_block, "host")
                .into_iter()
                .filter_map(|block| {
                    let ip = attr_of(block, "ip")?;
                    let hostname = child_text(block, "hostname").unwrap_or_default();
                    if hostname.is_empty() {
                        None
                    } else {
                        Some(DnsHost { ip, hostname })
                    }
                })
                .collect(),
        };
        Ok(Self {
            name,
            uuid,
            mode,
            forwarding: if forwarding.is_empty() {
                "none".into()
            } else {
                forwarding
            },
            bridge,
            ipv4_address: ipv4_address.clone(),
            netmask: if netmask.is_empty() && prefix != 0 && !ipv4_address.is_empty() {
                prefix_to_netmask(prefix).unwrap_or_default()
            } else {
                netmask
            },
            prefix,
            subnet,
            dhcp_enabled,
            dhcp_ranges,
            reservations,
            dns,
            extras: preserved_extras(xml),
        })
    }

    pub fn into_summary(
        self,
        active: bool,
        persistent: bool,
        autostart: bool,
        live_bridge: String,
    ) -> VirtualNetworkSummary {
        VirtualNetworkSummary {
            name: self.name,
            uuid: self.uuid,
            state: if active {
                VirtualNetworkState::Active
            } else {
                VirtualNetworkState::Inactive
            },
            active,
            persistent,
            autostart,
            mode: self.mode,
            forwarding: self.forwarding,
            bridge: if live_bridge.is_empty() {
                self.bridge
            } else {
                live_bridge
            },
            ipv4_address: self.ipv4_address,
            netmask: self.netmask,
            prefix: self.prefix,
            subnet: self.subnet,
            dhcp_enabled: self.dhcp_enabled,
            dhcp_ranges: self.dhcp_ranges,
            reservations: self.reservations,
            dns: self.dns,
            connected_guests: Vec::new(),
            health: Default::default(),
        }
    }
}

/// Render a new or edited libvirt network definition.
pub fn render_network_xml(
    name: &str,
    uuid: Option<&str>,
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
    extras: &[String],
) -> Result<String> {
    let mut xml = String::from("<network>\n");
    xml.push_str(&format!("  <name>{}</name>\n", escape(name.trim())));
    if let Some(uuid) = uuid {
        if !uuid.trim().is_empty() {
            xml.push_str(&format!("  <uuid>{}</uuid>\n", escape(uuid.trim())));
        }
    }
    match mode {
        VirtualNetworkMode::Nat => {
            xml.push_str("  <forward mode='nat'/>\n");
            xml.push_str("  <bridge stp='on' delay='0'/>\n");
        }
        VirtualNetworkMode::Isolated => {
            xml.push_str("  <bridge stp='on' delay='0'/>\n");
        }
        VirtualNetworkMode::Bridged => {
            xml.push_str("  <forward mode='bridge'/>\n");
            xml.push_str(&format!("  <bridge name='{}'/>\n", escape(bridge.trim())));
        }
        VirtualNetworkMode::Other => {
            return Err(Error::InvalidConfig(
                "this network mode cannot be generated from Veyron".into(),
            ));
        }
    }

    if matches!(mode, VirtualNetworkMode::Nat | VirtualNetworkMode::Isolated) {
        let (network, prefix, _) = parse_subnet(subnet, prefix)?;
        let netmask = if netmask.trim().is_empty() {
            prefix_to_netmask(prefix)?
        } else {
            netmask.trim().to_string()
        };
        let gateway = if ipv4_address.trim().is_empty() {
            default_gateway(&network, prefix)?
        } else {
            ipv4_address.trim().to_string()
        };
        xml.push_str(&format!(
            "  <ip address='{}' netmask='{}'>\n",
            escape(&gateway),
            escape(&netmask)
        ));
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
            xml.push_str("    <dhcp>\n");
            xml.push_str(&format!(
                "      <range start='{}' end='{}'/>\n",
                escape(&start),
                escape(&end)
            ));
            for reservation in reservations {
                xml.push_str("      <host");
                xml.push_str(&format!(" mac='{}'", escape(reservation.mac.trim())));
                if !reservation.name.trim().is_empty() {
                    xml.push_str(&format!(" name='{}'", escape(reservation.name.trim())));
                }
                xml.push_str(&format!(" ip='{}'/>\n", escape(reservation.ip.trim())));
            }
            xml.push_str("    </dhcp>\n");
        }
        xml.push_str("  </ip>\n");
        let forwarders: Vec<&str> = dns_forwarders
            .iter()
            .map(|item| item.trim())
            .filter(|item| !item.is_empty())
            .collect();
        if !forwarders.is_empty() || !dns_hosts.is_empty() {
            xml.push_str("  <dns>\n");
            for forwarder in forwarders {
                xml.push_str(&format!("    <forwarder addr='{}'/>\n", escape(forwarder)));
            }
            for host in dns_hosts {
                xml.push_str(&format!(
                    "    <host ip='{}'><hostname>{}</hostname></host>\n",
                    escape(host.ip.trim()),
                    escape(host.hostname.trim())
                ));
            }
            xml.push_str("  </dns>\n");
        }
    }

    for extra in extras {
        xml.push_str(extra);
        if !extra.ends_with('\n') {
            xml.push('\n');
        }
    }
    xml.push_str("</network>\n");
    Ok(xml)
}

pub fn render_from_request(
    request_name: &str,
    uuid: Option<&str>,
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
    extras: &[String],
) -> Result<String> {
    render_network_xml(
        request_name,
        uuid,
        mode,
        subnet,
        prefix,
        ipv4_address,
        netmask,
        dhcp_enabled,
        dhcp_start,
        dhcp_end,
        reservations,
        dns_forwarders,
        dns_hosts,
        bridge,
        extras,
    )
}

fn subnet_from_address(address: &str, prefix: u8) -> String {
    if address.is_empty() {
        return String::new();
    }
    let Ok(ip) = veyron_core::network::validate_ipv4(address) else {
        return String::new();
    };
    let Ok(mask) =
        prefix_to_netmask(prefix).and_then(|value| veyron_core::network::validate_ipv4(&value))
    else {
        return String::new();
    };
    format!(
        "{}/{}",
        veyron_core::network::format_ipv4(ip & mask),
        prefix
    )
}

fn preserved_extras(xml: &str) -> Vec<String> {
    let mut extras = Vec::new();
    for tag in [
        "metadata",
        "portgroup",
        "vlan",
        "virtualport",
        "mtu",
        "domain",
        "forwardplane",
    ] {
        extras.extend(
            elements(xml, tag)
                .into_iter()
                .map(|block| format!("  {block}\n")),
        );
    }
    extras
}

fn child_text(xml: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}");
    let start = xml.find(&open)?;
    let after = &xml[start..];
    let gt = after.find('>')?;
    if after.as_bytes().get(gt.saturating_sub(1)) == Some(&b'/') {
        return Some(String::new());
    }
    let rest = &after[gt + 1..];
    let close = format!("</{tag}>");
    let end = rest.find(&close)?;
    Some(rest[..end].trim().to_string())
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
    for quote in ['\'', '"'] {
        let needle = format!("{attr}={quote}");
        if let Some(start) = block.find(&needle) {
            let rest = &block[start + needle.len()..];
            if let Some(end) = rest.find(quote) {
                return Some(rest[..end].to_string());
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const NAT: &str = r#"
<network>
  <name>default</name>
  <uuid>11111111-1111-1111-1111-111111111111</uuid>
  <forward mode='nat'/>
  <bridge name='virbr0' stp='on' delay='0'/>
  <mac address='52:54:00:12:34:56'/>
  <ip address='192.168.122.1' netmask='255.255.255.0'>
    <dhcp>
      <range start='192.168.122.2' end='192.168.122.254'/>
      <host mac='52:54:00:aa:bb:cc' name='guest' ip='192.168.122.20'/>
    </dhcp>
  </ip>
  <dns>
    <forwarder addr='1.1.1.1'/>
    <host ip='192.168.122.1'><hostname>gateway</hostname></host>
  </dns>
</network>
"#;

    #[test]
    fn parse_nat_network_keeps_dhcp_dns_and_uuid() {
        let parsed = ParsedNetwork::parse(NAT).unwrap();
        assert_eq!(parsed.name, "default");
        assert_eq!(parsed.uuid, "11111111-1111-1111-1111-111111111111");
        assert_eq!(parsed.mode, VirtualNetworkMode::Nat);
        assert_eq!(parsed.bridge, "virbr0");
        assert_eq!(parsed.ipv4_address, "192.168.122.1");
        assert_eq!(parsed.subnet, "192.168.122.0/24");
        assert!(parsed.dhcp_enabled);
        assert_eq!(parsed.dhcp_ranges[0].start, "192.168.122.2");
        assert_eq!(parsed.reservations[0].mac, "52:54:00:aa:bb:cc");
        assert_eq!(parsed.dns.forwarders, vec!["1.1.1.1".to_string()]);
        assert_eq!(parsed.dns.hosts[0].hostname, "gateway");
    }

    #[test]
    fn parse_isolated_and_bridged_networks() {
        let isolated = ParsedNetwork::parse(
            "<network><name>iso</name><bridge stp='on' delay='0'/><ip address='192.168.150.1' netmask='255.255.255.0'/></network>",
        )
        .unwrap();
        assert_eq!(isolated.mode, VirtualNetworkMode::Isolated);
        let bridged = ParsedNetwork::parse(
            "<network><name>br</name><forward mode='bridge'/><bridge name='br0'/></network>",
        )
        .unwrap();
        assert_eq!(bridged.mode, VirtualNetworkMode::Bridged);
        assert_eq!(bridged.bridge, "br0");
    }

    #[test]
    fn render_round_trip_preserves_uuid_and_reservations() {
        let xml = render_network_xml(
            "veyron-nat",
            Some("22222222-2222-2222-2222-222222222222"),
            VirtualNetworkMode::Nat,
            "192.168.140.0/24",
            24,
            "",
            "",
            true,
            "192.168.140.10",
            "192.168.140.200",
            &[DhcpReservation {
                mac: "52:54:00:aa:bb:cc".into(),
                ip: "192.168.140.20".into(),
                name: "guest".into(),
            }],
            &["9.9.9.9".into()],
            &[DnsHost {
                ip: "192.168.140.1".into(),
                hostname: "gw".into(),
            }],
            "",
            &[],
        )
        .unwrap();
        let parsed = ParsedNetwork::parse(&xml).unwrap();
        assert_eq!(parsed.uuid, "22222222-2222-2222-2222-222222222222");
        assert_eq!(parsed.mode, VirtualNetworkMode::Nat);
        assert_eq!(parsed.ipv4_address, "192.168.140.1");
        assert_eq!(parsed.reservations[0].ip, "192.168.140.20");
        assert_eq!(parsed.dns.forwarders[0], "9.9.9.9");
        assert!(xml.contains("<forward mode='nat'/>"));
    }

    #[test]
    fn render_bridged_uses_existing_host_bridge_only() {
        let xml = render_network_xml(
            "veyron-br",
            None,
            VirtualNetworkMode::Bridged,
            "",
            24,
            "",
            "",
            false,
            "",
            "",
            &[],
            &[],
            &[],
            "br0",
            &[],
        )
        .unwrap();
        assert!(xml.contains("<bridge name='br0'/>"));
        assert!(xml.contains("<forward mode='bridge'/>"));
        assert!(!xml.contains("<ip "));
    }

    #[test]
    fn render_isolated_omits_forwarding() {
        let xml = render_network_xml(
            "veyron-iso",
            None,
            VirtualNetworkMode::Isolated,
            "192.168.160.0/24",
            24,
            "192.168.160.1",
            "255.255.255.0",
            false,
            "",
            "",
            &[],
            &[],
            &[],
            "",
            &[],
        )
        .unwrap();
        let parsed = ParsedNetwork::parse(&xml).unwrap();
        assert_eq!(parsed.mode, VirtualNetworkMode::Isolated);
        assert!(!parsed.dhcp_enabled);
        assert!(!xml.contains("<forward"));
    }
}
