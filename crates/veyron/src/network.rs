use veyron_core::network::{
    attachment_label, model_label, VirtualNetworkSummary, VmNicInfo, VmNicInventory,
};
use veyron_core::vm::config::{NetworkAttachment, NetworkModel};

pub fn network_entries(networks: &[VirtualNetworkSummary]) -> Vec<(String, String)> {
    networks
        .iter()
        .map(|network| {
            (
                format!(
                    "{} · {} · {}",
                    network.name,
                    network.mode.label(),
                    network.state.label()
                ),
                format!(
                    "{}{} · {} · {}",
                    if network.health.is_good() {
                        ""
                    } else {
                        "Problem found · "
                    },
                    network.ipv4_summary(),
                    if network.bridge.is_empty() {
                        "no bridge".into()
                    } else {
                        format!("bridge {}", network.bridge)
                    },
                    network.guests_summary()
                ),
            )
        })
        .collect()
}

pub fn network_details(network: Option<&VirtualNetworkSummary>) -> Vec<(String, String)> {
    let Some(network) = network else {
        return vec![("Network".into(), "Select a virtual network.".into())];
    };
    let mut rows = vec![
        ("Name".into(), network.name.clone()),
        ("UUID".into(), network.uuid.clone()),
        ("State".into(), network.state.label().into()),
        ("Guest connectivity".into(), network.health.summary()),
        ("Mode".into(), network.mode.label().into()),
        (
            "Forwarding".into(),
            if network.forwarding.is_empty() {
                "none".into()
            } else {
                network.forwarding.clone()
            },
        ),
        (
            "Bridge".into(),
            if network.bridge.is_empty() {
                "unassigned".into()
            } else {
                network.bridge.clone()
            },
        ),
        (
            "IPv4".into(),
            if network.ipv4_address.is_empty() {
                "none".into()
            } else {
                network.ipv4_address.clone()
            },
        ),
        (
            "Subnet".into(),
            if network.subnet.is_empty() {
                "none".into()
            } else {
                network.subnet.clone()
            },
        ),
        ("DHCP".into(), network.dhcp_summary()),
        (
            "DNS".into(),
            if network.dns.is_empty() {
                "none".into()
            } else {
                let mut parts = network.dns.forwarders.clone();
                parts.extend(
                    network
                        .dns
                        .hosts
                        .iter()
                        .map(|host| format!("{}={}", host.hostname, host.ip)),
                );
                parts.join(", ")
            },
        ),
        ("Guests".into(), network.guests_summary()),
        (
            "Persistent".into(),
            if network.persistent { "yes" } else { "no" }.into(),
        ),
        (
            "Autostart".into(),
            if network.autostart { "yes" } else { "no" }.into(),
        ),
    ];
    for reservation in &network.reservations {
        rows.push((
            format!("Reservation {}", reservation.mac),
            if reservation.name.is_empty() {
                reservation.ip.clone()
            } else {
                format!("{} · {}", reservation.ip, reservation.name)
            },
        ));
    }
    rows
}

pub fn nic_entries(inventory: Option<&VmNicInventory>) -> Vec<(String, String)> {
    let Some(inventory) = inventory else {
        return Vec::new();
    };
    inventory
        .interfaces
        .iter()
        .map(|nic| {
            (
                format!(
                    "NIC {} · {} · {}",
                    nic.index,
                    attachment_label(nic.attachment),
                    model_label(nic.model)
                ),
                format!(
                    "{} · MAC {}",
                    nic.source_label(),
                    if nic.mac_address.is_empty() {
                        "auto".into()
                    } else {
                        nic.mac_address.clone()
                    }
                ),
            )
        })
        .collect()
}

pub fn mode_from_index(index: i32) -> veyron_core::network::VirtualNetworkMode {
    match index {
        1 => veyron_core::network::VirtualNetworkMode::Isolated,
        2 => veyron_core::network::VirtualNetworkMode::Bridged,
        _ => veyron_core::network::VirtualNetworkMode::Nat,
    }
}

pub fn mode_index(mode: veyron_core::network::VirtualNetworkMode) -> i32 {
    match mode {
        veyron_core::network::VirtualNetworkMode::Isolated => 1,
        veyron_core::network::VirtualNetworkMode::Bridged => 2,
        _ => 0,
    }
}

pub fn attachment_from_index(index: i32) -> NetworkAttachment {
    match index {
        1 => NetworkAttachment::Isolated,
        2 => NetworkAttachment::Bridged,
        3 => NetworkAttachment::HostOnly,
        _ => NetworkAttachment::Nat,
    }
}

pub fn attachment_index(attachment: NetworkAttachment) -> i32 {
    match attachment {
        NetworkAttachment::Isolated => 1,
        NetworkAttachment::Bridged | NetworkAttachment::Macvtap => 2,
        NetworkAttachment::HostOnly => 3,
        NetworkAttachment::Nat => 0,
    }
}

pub fn model_from_index(index: i32) -> NetworkModel {
    match index {
        1 => NetworkModel::E1000,
        2 => NetworkModel::Rtl8139,
        _ => NetworkModel::Virtio,
    }
}

pub fn model_index(model: NetworkModel) -> i32 {
    match model {
        NetworkModel::E1000 => 1,
        NetworkModel::Rtl8139 => 2,
        NetworkModel::Virtio => 0,
    }
}

pub fn nic_draft_from(nic: &VmNicInfo) -> (i32, i32, String, String) {
    (
        attachment_index(nic.attachment),
        model_index(nic.model),
        nic.source.clone(),
        nic.mac_address.clone(),
    )
}
