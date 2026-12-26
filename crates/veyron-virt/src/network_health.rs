//! Whether guests of a virtual network get an address and reach the internet.
//!
//! libvirt starts dnsmasq for DHCP and DNS, and adds rules for NAT. A firewall
//! of the host can still drop the packets: with its nftables backend, libvirt
//! has a table of its own, and accepting a packet there does not overrule a
//! drop elsewhere. UFW drops by default, and drops DHCP without a log entry.
//!
//! Everything is read from files that every user can read. What cannot be read
//! is not judged. Only `repair` changes something: it adds the missing rules to
//! UFW after an administrator agreed.

use std::fs;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use veyron_core::error::{Error, Result};
use veyron_core::network::{NetworkHealth, VirtualNetworkMode, VirtualNetworkSummary};

/// The files of this computer. Tests use a folder with their own.
pub(crate) struct Host {
    root: PathBuf,
}

impl Default for Host {
    fn default() -> Self {
        Self { root: "/".into() }
    }
}

/// What guests need from the firewall.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Need {
    Dhcp,
    Dns,
    Internet,
}

impl Need {
    fn key(self) -> &'static str {
        match self {
            Self::Dhcp => "dhcp",
            Self::Dns => "dns",
            Self::Internet => "internet",
        }
    }

    fn describe(self) -> &'static str {
        match self {
            Self::Dhcp => "requests for an address (DHCP)",
            Self::Dns => "requests for names (DNS)",
            Self::Internet => "connections to the internet",
        }
    }
}

/// The addresses that the rules are limited to.
struct Place {
    bridge: String,
    gateway: Ipv4Addr,
    subnet: (u32, u32),
}

impl Place {
    fn of(network: &VirtualNetworkSummary) -> Option<Self> {
        let bridge = network.bridge.trim();
        let plain = |ch: char| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.');
        if bridge.is_empty()
            || bridge.len() > 15
            || bridge.starts_with('-')
            || !bridge.chars().all(plain)
            || !(1..=32).contains(&network.prefix)
        {
            return None;
        }
        let gateway: Ipv4Addr = network.ipv4_address.trim().parse().ok()?;
        let mask = u32::MAX << (32 - network.prefix);
        Some(Self {
            bridge: bridge.into(),
            gateway,
            subnet: (u32::from(gateway) & mask, mask),
        })
    }

    fn subnet(&self) -> String {
        format!(
            "{}/{}",
            Ipv4Addr::from(self.subnet.0),
            self.subnet.1.count_ones()
        )
    }

    fn command(&self, need: Need) -> String {
        let bridge = &self.bridge;
        match need {
            Need::Dhcp => format!("ufw allow in on {bridge} proto udp to 0.0.0.0/0 port 67"),
            Need::Dns => format!(
                "ufw allow in on {bridge} from {} to {} port 53",
                self.subnet(),
                self.gateway
            ),
            Need::Internet => format!("ufw route allow in on {bridge} from {}", self.subnet()),
        }
    }
}

impl Host {
    fn read(&self, path: &str) -> Option<String> {
        fs::read_to_string(self.root.join(path.trim_start_matches('/'))).ok()
    }

    fn has(&self, path: &str) -> bool {
        self.root.join(path.trim_start_matches('/')).exists()
    }

    /// Check an active or stopped network. `macs` are the interfaces of the
    /// machines that run now, with their names.
    pub(crate) fn check(
        &self,
        network: &VirtualNetworkSummary,
        macs: &[(String, String)],
    ) -> NetworkHealth {
        let mut health = NetworkHealth::default();
        if !matches!(
            network.mode,
            VirtualNetworkMode::Nat | VirtualNetworkMode::Isolated
        ) || network.ipv4_address.is_empty()
        {
            return health;
        }
        if !self.has("/usr/bin/dnsmasq") && !self.has("/usr/sbin/dnsmasq") {
            health.problems.push(
                "dnsmasq is not installed. libvirt needs it to give addresses to guests. On Arch Linux: sudo pacman -S dnsmasq. Then stop and start the network."
                    .into(),
            );
        }
        if !network.active {
            health.problems.push(format!(
                "The network {} is stopped. Start it before the machines that use it.",
                network.name
            ));
            return health;
        }
        if network.dhcp_enabled && health.problems.is_empty() {
            if let Some(problem) = self.dhcp_service(&network.name) {
                health.problems.push(problem);
            }
        }
        if network.mode == VirtualNetworkMode::Nat
            && self
                .read("/proc/sys/net/ipv4/ip_forward")
                .is_some_and(|value| value.trim() == "0")
        {
            health.problems.push(
                "This computer does not forward packets (net.ipv4.ip_forward is 0), so guests reach nothing outside. libvirt switches this on when a network starts; something switched it off again, such as a file in /etc/sysctl.d."
                    .into(),
            );
        }
        self.check_firewall(network, &mut health);
        if network.dhcp_enabled && health.problems.is_empty() {
            self.check_leases(network, macs, &mut health);
        }
        health
    }

    fn dhcp_service(&self, name: &str) -> Option<String> {
        let restart = "With the machines of this network powered off, stop and start the network.";
        let pid = match fs::read_to_string(
            self.root
                .join("run/libvirt/network")
                .join(format!("{name}.pid")),
        ) {
            Ok(pid) => pid,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(_) => return None,
        };
        let running = pid.trim().parse::<u32>().is_ok_and(|pid| {
            self.read(&format!("/proc/{pid}/comm"))
                .is_some_and(|comm| comm.trim() == "dnsmasq")
        });
        if !running {
            return Some(format!(
                "The DHCP service of the network does not run (dnsmasq), so guests get no address. {restart} The reason is in: journalctl -u libvirtd -u virtnetworkd"
            ));
        }
        // Port 67. The table lists every socket of this computer.
        let listens = self.read("/proc/net/udp").is_none_or(|table| {
            table.lines().skip(1).any(|line| {
                line.split_whitespace()
                    .nth(1)
                    .is_some_and(|address| address.ends_with(":0043"))
            })
        });
        (!listens).then(|| {
            format!(
                "The DHCP service of the network runs, but does not listen for requests. {restart}"
            )
        })
    }

    fn check_firewall(&self, network: &VirtualNetworkSummary, health: &mut NetworkHealth) {
        let (Some(ufw), Some(place)) = (Ufw::read(self), Place::of(network)) else {
            return;
        };
        let mut missing = Vec::new();
        let mut denied = Vec::new();
        for need in needs(network) {
            match ufw.verdict(need, &place) {
                Verdict::Allowed => {}
                Verdict::Dropped => missing.push(need),
                Verdict::Denied => denied.push(need),
            }
        }
        let list = |needs: &[Need]| {
            needs
                .iter()
                .map(|need| need.describe())
                .collect::<Vec<_>>()
                .join(", ")
        };
        if !missing.is_empty() {
            health.problems.push(format!(
                "The firewall UFW of this computer drops what guests on {} send: {}. The network and the machines are set up correctly.{}",
                place.bridge,
                list(&missing),
                if missing.contains(&Need::Dhcp) {
                    " Without DHCP, Windows gives itself an address that starts with 169.254 and reports no internet."
                } else {
                    ""
                }
            ));
            health.missing_rules = missing.iter().map(|need| place.command(*need)).collect();
        }
        if !denied.is_empty() {
            health.problems.push(format!(
                "A rule in UFW forbids for guests on {}: {}. Veyron does not overrule it. See: sudo ufw status numbered",
                place.bridge,
                list(&denied)
            ));
        }
    }

    fn check_leases(
        &self,
        network: &VirtualNetworkSummary,
        macs: &[(String, String)],
        health: &mut NetworkHealth,
    ) {
        let Some(leases) = self.read(&format!(
            "/var/lib/libvirt/dnsmasq/{}.status",
            network.bridge
        )) else {
            return;
        };
        let leases = leases.to_ascii_lowercase();
        let without = macs
            .iter()
            .filter(|(_, mac)| !leases.contains(&mac.to_ascii_lowercase()))
            .map(|(name, _)| name.as_str())
            .collect::<Vec<_>>();
        if !without.is_empty() {
            health.notes.push(format!(
                "No address was given out yet to: {}. That is normal while a machine starts, or if it has a fixed address. If it lasts, check the network driver in the guest, and other firewall rules of this computer (sudo nft list ruleset).",
                without.join(", ")
            ));
        }
    }
}

fn needs(network: &VirtualNetworkSummary) -> Vec<Need> {
    let mut needs = Vec::new();
    if network.dhcp_enabled {
        needs.push(Need::Dhcp);
    }
    needs.push(Need::Dns);
    if network.mode == VirtualNetworkMode::Nat {
        needs.push(Need::Internet);
    }
    needs
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Verdict {
    Allowed,
    /// No rule, and the policy drops.
    Dropped,
    /// Somebody made a rule against it.
    Denied,
}

/// UFW as its files describe it. They are what it loads.
struct Ufw {
    input_open: bool,
    forward_open: bool,
    rules: Vec<Rule>,
    /// Rules that were written by hand, in the format of iptables.
    raw: String,
}

/// A rule from `user.rules`, as in
/// `### tuple ### allow udp 67 0.0.0.0/0 any 0.0.0.0/0 in_virbr0`.
#[derive(Debug, PartialEq, Eq)]
struct Rule {
    forward: bool,
    allow: bool,
    protocol: String,
    port: String,
    to: String,
    from_port: String,
    from: String,
    interface: Option<String>,
    leaves: Option<String>,
}

impl Rule {
    fn parse(line: &str) -> Option<Self> {
        let mut fields = line
            .trim()
            .strip_prefix("### tuple ###")?
            .split_whitespace()
            .filter(|field| !field.starts_with("comment="))
            .collect::<Vec<_>>();
        let direction = fields.pop()?;
        let [action, protocol, port, to, from_port, from, ..] = fields[..] else {
            return None;
        };
        let (forward, action) = match action.strip_prefix("route:") {
            Some(action) => (true, action),
            None => (false, action),
        };
        let mut interface = None;
        let mut leaves = None;
        let mut incoming = forward;
        for part in direction.split('!') {
            if part == "in" {
                incoming = true;
            } else if let Some(name) = part.strip_prefix("in_") {
                incoming = true;
                interface = Some(name.to_string());
            } else if let Some(name) = part.strip_prefix("out_") {
                leaves = Some(name.to_string());
            }
        }
        // Outgoing packets of the host play no role.
        incoming.then(|| Self {
            forward,
            allow: action.starts_with("allow") || action.starts_with("limit"),
            protocol: protocol.into(),
            port: port.into(),
            to: to.into(),
            from_port: from_port.into(),
            from: from.into(),
            interface,
            leaves,
        })
    }

    fn matches(&self, need: Need, place: &Place) -> bool {
        let protocol = |wanted: &str| self.protocol == "any" || self.protocol == wanted;
        let host = |address: Ipv4Addr| (u32::from(address), u32::MAX);
        let here = self
            .interface
            .as_ref()
            .is_none_or(|name| *name == place.bridge);
        here && match need {
            Need::Dhcp => {
                !self.forward
                    && protocol("udp")
                    && has_port(&self.port, 67)
                    && has_port(&self.from_port, 68)
                    && covers(&self.to, host(Ipv4Addr::BROADCAST))
                    && covers(&self.from, host(Ipv4Addr::UNSPECIFIED))
            }
            Need::Dns => {
                !self.forward
                    && protocol("udp")
                    && has_port(&self.port, 53)
                    && self.from_port == "any"
                    && covers(&self.to, host(place.gateway))
                    && covers(&self.from, place.subnet)
            }
            // A rule for some destinations is a decision to allow only those.
            // One against some destinations leaves the others open.
            Need::Internet => {
                self.forward
                    && covers(&self.from, place.subnet)
                    && (self.allow
                        || self.leaves.is_none()
                            && self.protocol == "any"
                            && self.port == "any"
                            && self.from_port == "any"
                            && covers(&self.to, (0, 0)))
            }
        }
    }
}

fn has_port(ports: &str, wanted: u16) -> bool {
    ports == "any"
        || ports.split(',').any(|part| {
            let (first, last) = part.split_once(':').unwrap_or((part, part));
            matches!((first.parse::<u16>(), last.parse::<u16>()), (Ok(first), Ok(last))
                if (first..=last).contains(&wanted))
        })
}

/// Whether an address of a rule contains all addresses of a network.
fn covers(rule: &str, (address, mask): (u32, u32)) -> bool {
    if rule == "any" {
        return true;
    }
    let (base, length) = rule.split_once('/').unwrap_or((rule, "32"));
    let (Ok(base), Ok(length)) = (base.parse::<Ipv4Addr>(), length.parse::<u32>()) else {
        return false;
    };
    let rule = match length {
        0 => 0,
        1..=32 => u32::MAX << (32 - length),
        _ => return false,
    };
    rule & mask == rule && address & rule == u32::from(base) & rule
}

impl Ufw {
    /// `None` if it is off, cannot be read, or cannot do any harm.
    fn read(host: &Host) -> Option<Self> {
        if setting(&host.read("/etc/ufw/ufw.conf")?, "ENABLED")? != "yes" {
            return None;
        }
        // With the older backend, libvirt puts its rules before those of UFW.
        if host
            .read("/etc/libvirt/network.conf")
            .and_then(|text| setting(&text, "firewall_backend"))
            .is_some_and(|backend| backend == "iptables")
        {
            return None;
        }
        let defaults = host.read("/etc/default/ufw")?;
        let open = |key| setting(&defaults, key).is_some_and(|policy| policy == "accept");
        let mut raw = host.read("/etc/ufw/before.rules")?;
        raw.push('\n');
        raw.push_str(&host.read("/etc/ufw/after.rules").unwrap_or_default());
        Some(Self {
            input_open: open("DEFAULT_INPUT_POLICY"),
            forward_open: open("DEFAULT_FORWARD_POLICY"),
            rules: host
                .read("/etc/ufw/user.rules")?
                .lines()
                .filter_map(Rule::parse)
                .collect(),
            raw,
        })
    }

    fn verdict(&self, need: Need, place: &Place) -> Verdict {
        if self.allowed_by_hand(need, place) {
            return Verdict::Allowed;
        }
        // The first rule that matches decides.
        match self.rules.iter().find(|rule| rule.matches(need, place)) {
            Some(rule) if rule.allow => Verdict::Allowed,
            Some(_) => Verdict::Denied,
            None if need == Need::Internet && self.forward_open => Verdict::Allowed,
            None if need != Need::Internet && self.input_open => Verdict::Allowed,
            None => Verdict::Dropped,
        }
    }

    /// Rules for this bridge in the files of UFW, a common older workaround.
    fn allowed_by_hand(&self, need: Need, place: &Place) -> bool {
        self.raw.lines().any(|line| {
            let words = line.split_whitespace().collect::<Vec<_>>();
            let after = |option: &str| {
                let at = words.iter().position(|word| *word == option)?;
                words.get(at + 1).copied()
            };
            let port = match need {
                Need::Dhcp => 67,
                Need::Dns => 53,
                Need::Internet => 0,
            };
            words.first() == Some(&"-A")
                && after("-j") == Some("ACCEPT")
                && after("-i") == Some(place.bridge.as_str())
                && !words.contains(&"--ctstate")
                && after("-A")
                    .is_some_and(|chain| chain.ends_with("forward") == (need == Need::Internet))
                && match after("--dport").or_else(|| after("--dports")) {
                    Some(ports) => port != 0 && has_port(ports, port),
                    None => after("-p").is_none_or(|protocol| protocol == "all"),
                }
        })
    }
}

/// A value from a file with `KEY=value` lines, in lower case.
fn setting(text: &str, key: &str) -> Option<String> {
    text.lines().rev().find_map(|line| {
        let (name, value) = line.split_once('=')?;
        (name.trim() == key).then(|| value.trim().trim_matches(['"', '\'']).to_ascii_lowercase())
    })
}

/// Adds rules to UFW as root. All of them, or none.
///
/// Arguments: the bridge, the subnet, the gateway, and what to allow. The rules
/// themselves are written here, so nothing else can be asked for.
const LAUNCHER: &str = r#"
set -u
export PATH=/usr/bin LC_ALL=C
added=()
rule() {
    case $1 in
        dhcp) words=(allow in on "$bridge" proto udp to 0.0.0.0/0 port 67) ;;
        dns) words=(allow in on "$bridge" from "$subnet" to "$gateway" port 53) ;;
        internet) words=(route allow in on "$bridge" from "$subnet") ;;
        *) refuse "wrong arguments" ;;
    esac
}
refuse() {
    local need
    for need in "${added[@]}"; do
        rule "$need"
        if [ "${words[0]}" = route ]; then ufw route delete "${words[@]:1}"; else ufw delete "${words[@]}"; fi
    done >/dev/null 2>&1
    echo "VEYRON_REFUSED $1"
    exit 98
}
[ $# -gt 3 ] || refuse "wrong arguments"
bridge=$1 subnet=$2 gateway=$3
shift 3
[[ $bridge =~ ^[A-Za-z0-9_.][A-Za-z0-9_.-]{0,14}$ && $subnet =~ ^[0-9.]+/[0-9]+$ && $gateway =~ ^[0-9.]+$ ]] ||
    refuse "wrong arguments"
for need in "$@"; do
    rule "$need"
    reason=$(ufw "${words[@]}" comment 'Veyron: guests of libvirt' 2>&1) ||
        refuse "UFW did not accept a rule: $(tail -n 1 <<<"$reason")"
    # One that somebody added meanwhile is not taken back.
    [[ $reason == *Skipping* ]] || added+=("$need")
done
"#;

/// Add the rules that `check` named, after asking an administrator.
pub(crate) fn repair(host: &Host, network: &VirtualNetworkSummary) -> Result<()> {
    let arguments = repair_arguments(host, network)?;
    for program in ["/usr/bin/pkexec", "/usr/bin/ufw"] {
        if !Path::new(program).exists() {
            return Err(Error::InvalidState(format!("{program} is not installed")));
        }
    }
    run_launcher(
        Command::new("/usr/bin/pkexec").args(["--disable-internal-agent", "/usr/bin/bash"]),
        LAUNCHER,
        &arguments,
    )
}

fn repair_arguments(host: &Host, network: &VirtualNetworkSummary) -> Result<Vec<String>> {
    let nothing = || Error::InvalidState("the firewall needs no change for this network".into());
    let ufw = Ufw::read(host).ok_or_else(nothing)?;
    let place = Place::of(network).ok_or_else(nothing)?;
    let missing = needs(network)
        .into_iter()
        .filter(|need| ufw.verdict(*need, &place) == Verdict::Dropped)
        .map(|need| need.key().to_string())
        .collect::<Vec<_>>();
    if missing.is_empty() {
        return Err(nothing());
    }
    let mut arguments = vec![
        place.bridge.clone(),
        place.subnet(),
        place.gateway.to_string(),
    ];
    arguments.extend(missing);
    Ok(arguments)
}

fn run_launcher(command: &mut Command, launcher: &str, arguments: &[String]) -> Result<()> {
    let output = command
        .args(["-c", launcher, "veyron-network"])
        .args(arguments)
        .current_dir("/")
        .stdin(Stdio::null())
        .output()
        .map_err(|error| {
            Error::InvalidState(format!("the administrator could not be asked: {error}"))
        })?;
    if output.status.success() {
        return Ok(());
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let refused = text
        .lines()
        .find_map(|line| line.strip_prefix("VEYRON_REFUSED "));
    let reason = match (refused, output.status.code()) {
        (Some(reason), _) => reason.to_string(),
        (None, Some(126)) => "the authorization was cancelled".into(),
        (None, Some(127)) => "the authorization failed, or no password dialog is available".into(),
        (None, _) => format!("it ended with {}", output.status),
    };
    Err(Error::PermissionDenied(format!(
        "the firewall was not changed: {reason}"
    )))
}

#[cfg(test)]
#[path = "network_health_tests.rs"]
mod tests;
