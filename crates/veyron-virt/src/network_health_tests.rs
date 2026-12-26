use super::*;
use std::os::unix::fs::PermissionsExt;
use veyron_core::network::DhcpRange;

/// As on a computer where UFW is on, and nothing was allowed for guests.
const USER_RULES: &str = "\
*filter
### RULES ###

### tuple ### allow udp 1714:1764 0.0.0.0/0 any 0.0.0.0/0 KDE%20Connect - in
-A ufw-user-input -p udp -m multiport --dports 1714:1764 -j ACCEPT
### END RULES ###
";
const BEFORE_RULES: &str = "\
-A ufw-before-input -m conntrack --ctstate RELATED,ESTABLISHED -j ACCEPT
-A ufw-before-input -p udp --sport 67 --dport 68 -j ACCEPT
-A ufw-before-forward -p icmp --icmp-type echo-request -j ACCEPT
";

struct Computer {
    host: Host,
}

impl Computer {
    fn new(name: &str) -> Self {
        let root =
            std::env::temp_dir().join(format!("veyron-health-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let computer = Self {
            host: Host { root },
        };
        for (path, text) in [
            ("usr/bin/dnsmasq", ""),
            ("run/libvirt/network/default.pid", "1232\n"),
            ("proc/1232/comm", "dnsmasq\n"),
            (
                "proc/net/udp",
                "  sl  local_address rem_address\n 1: 00000000:0043 00000000:0000 07\n",
            ),
            ("proc/sys/net/ipv4/ip_forward", "1\n"),
            (
                "etc/libvirt/network.conf",
                "#firewall_backend = \"nftables\"\n",
            ),
            ("etc/ufw/ufw.conf", "# comment\nENABLED=yes\nLOGLEVEL=low\n"),
            (
                "etc/default/ufw",
                "DEFAULT_INPUT_POLICY=\"DROP\"\nDEFAULT_FORWARD_POLICY=\"DROP\"\n",
            ),
            ("etc/ufw/user.rules", USER_RULES),
            ("etc/ufw/before.rules", BEFORE_RULES),
            (
                "etc/ufw/after.rules",
                "-A ufw-after-input -p udp --dport 67 -j ufw-skip-to-policy-input\n",
            ),
        ] {
            computer.write(path, text);
        }
        computer
    }

    fn write(&self, path: &str, text: &str) {
        let path = self.host.root.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn remove(&self, path: &str) {
        fs::remove_file(self.host.root.join(path)).unwrap();
    }

    fn rules(&self, rules: &[&str]) {
        let tuples = rules
            .iter()
            .map(|rule| format!("### tuple ### {rule}\n"))
            .collect::<String>();
        self.write("etc/ufw/user.rules", &format!("{USER_RULES}{tuples}"));
    }

    fn check(&self) -> NetworkHealth {
        self.host.check(&network(), &[])
    }

    fn missing(&self) -> Vec<&'static str> {
        let missing = self.check().missing_rules;
        [(":67", "port 67"), (":53", "port 53"), ("route", "route")]
            .into_iter()
            .filter(|(_, part)| missing.iter().any(|rule| rule.contains(part)))
            .map(|(name, _)| name)
            .collect()
    }
}

impl Drop for Computer {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.host.root);
    }
}

/// No names or addresses of a usual computer, to notice fixed ones.
fn network() -> VirtualNetworkSummary {
    VirtualNetworkSummary {
        name: "default".into(),
        uuid: String::new(),
        state: veyron_core::network::VirtualNetworkState::Active,
        active: true,
        persistent: true,
        autostart: true,
        mode: VirtualNetworkMode::Nat,
        forwarding: "nat".into(),
        bridge: "virbr7".into(),
        ipv4_address: "10.20.4.1".into(),
        netmask: "255.255.252.0".into(),
        prefix: 22,
        subnet: "10.20.4.0/22".into(),
        dhcp_enabled: true,
        dhcp_ranges: vec![DhcpRange {
            start: "10.20.4.2".into(),
            end: "10.20.7.254".into(),
        }],
        reservations: Vec::new(),
        dns: Default::default(),
        connected_guests: Vec::new(),
        health: Default::default(),
    }
}

#[test]
fn ufw_that_drops_everything_from_guests_is_named_with_the_rules() {
    let computer = Computer::new("ufw");
    let health = computer.check();
    assert_eq!(health.problems.len(), 1, "{health:?}");
    assert!(health.problems[0].contains("UFW") && health.problems[0].contains("169.254"));
    assert_eq!(
        health.missing_rules,
        [
            "ufw allow in on virbr7 proto udp to 0.0.0.0/0 port 67",
            "ufw allow in on virbr7 from 10.20.4.0/22 to 10.20.4.1 port 53",
            "ufw route allow in on virbr7 from 10.20.4.0/22",
        ]
    );
    let mut isolated = network();
    isolated.mode = VirtualNetworkMode::Isolated;
    assert_eq!(computer.host.check(&isolated, &[]).missing_rules.len(), 2);
    isolated.dhcp_enabled = false;
    assert_eq!(computer.host.check(&isolated, &[]).missing_rules.len(), 1);
    // A bridge to the network of the host has no DHCP of libvirt.
    let mut bridged = network();
    bridged.mode = VirtualNetworkMode::Bridged;
    assert!(computer.host.check(&bridged, &[]).is_good());
}

#[test]
fn rules_that_exist_are_not_asked_for_again() {
    let computer = Computer::new("rules");
    // As UFW writes them after the repair.
    let dhcp = "allow udp 67 0.0.0.0/0 any 0.0.0.0/0 in_virbr7 comment=566579726f6e";
    let dns = "allow any 53 10.20.4.1 any 10.20.4.0/22 in_virbr7";
    let route = "route:allow any any 0.0.0.0/0 any 10.20.4.0/22 in_virbr7";
    computer.rules(&[dhcp]);
    assert_eq!(computer.missing(), [":53", "route"]);
    computer.rules(&[dhcp, dns]);
    assert_eq!(computer.missing(), ["route"]);
    computer.rules(&[dhcp, dns, route]);
    assert!(computer.check().is_good());
    // Wider ones, as in many guides.
    let all = "allow any any 0.0.0.0/0 any 0.0.0.0/0 in_virbr7";
    let out = "route:allow any any 0.0.0.0/0 any 0.0.0.0/0 in_virbr7!out_wlan0";
    computer.rules(&[all, out]);
    assert!(computer.check().is_good());

    // Rules for something else do not help.
    for other in [
        "allow udp 67 0.0.0.0/0 any 0.0.0.0/0 in_virbr0",
        "allow tcp 67 0.0.0.0/0 any 0.0.0.0/0 in",
        "allow udp 67 10.20.4.1 any 0.0.0.0/0 in",
        "allow udp 67 0.0.0.0/0 any 10.20.4.0/22 in",
        "allow udp 67 0.0.0.0/0 any 0.0.0.0/0 out",
        "route:allow udp 67 0.0.0.0/0 any 192.168.0.0/16 in_virbr7",
        "broken",
        "",
    ] {
        computer.rules(&[other]);
        assert_eq!(computer.missing(), [":67", ":53", "route"], "{other}");
    }

    // Written by hand into the files of UFW.
    let hand = "-A ufw-before-input -i virbr7 -p udp --dport 67 -j ACCEPT\n\
                -A ufw-before-input -i virbr7 -p udp -m multiport --dports 53,5353 -j ACCEPT\n\
                -A ufw-before-forward -i virbr7 -j ACCEPT\n";
    computer.rules(&[]);
    computer.write("etc/ufw/before.rules", &format!("{BEFORE_RULES}{hand}"));
    assert!(computer.check().is_good());
}

#[test]
fn a_rule_against_guests_is_respected() {
    let computer = Computer::new("deny");
    let dhcp = "allow udp 67 0.0.0.0/0 any 0.0.0.0/0 in";
    computer.rules(&[
        dhcp,
        "allow any 53 0.0.0.0/0 any 0.0.0.0/0 in",
        "route:deny any any 0.0.0.0/0 any 0.0.0.0/0 in_virbr7",
        "route:allow any any 0.0.0.0/0 any 0.0.0.0/0 in_virbr7",
    ]);
    let health = computer.check();
    assert!(health.problems[0].contains("forbids"), "{health:?}");
    assert!(health.missing_rules.is_empty());
    assert!(repair_arguments(&computer.host, &network()).is_err());
    // One against part of the internet is no reason to complain.
    computer.rules(&[
        "allow any any 0.0.0.0/0 any 0.0.0.0/0 in_virbr7",
        "route:reject any any 192.168.1.0/24 any 0.0.0.0/0 in_virbr7",
        "route:allow any any 0.0.0.0/0 any 0.0.0.0/0 in_virbr7",
    ]);
    assert!(computer.check().is_good());
}

#[test]
fn other_firewalls_and_settings_are_left_alone() {
    let computer = Computer::new("quiet");
    for (path, text) in [
        ("etc/ufw/ufw.conf", "ENABLED=no\n"),
        // libvirt then puts its own rules first.
        (
            "etc/libvirt/network.conf",
            "firewall_backend = \"iptables\"\n",
        ),
        (
            "etc/default/ufw",
            "DEFAULT_INPUT_POLICY=\"ACCEPT\"\nDEFAULT_FORWARD_POLICY=\"ACCEPT\"\n",
        ),
    ] {
        let before = computer.host.read(path).unwrap();
        computer.write(path, text);
        assert!(computer.check().is_good(), "{path}");
        assert!(repair_arguments(&computer.host, &network()).is_err());
        computer.write(path, &before);
        assert!(!computer.check().is_good());
    }
    // Without UFW, or without the right to read its rules, nothing is said.
    computer.remove("etc/ufw/user.rules");
    assert!(computer.check().is_good());
    computer.remove("etc/ufw/ufw.conf");
    assert!(computer.check().is_good());
}

#[test]
fn a_dhcp_service_that_is_missing_or_failed_is_named() {
    let computer = Computer::new("service");
    computer.write("etc/ufw/ufw.conf", "ENABLED=no\n");
    let problem = || {
        let health = computer.check();
        assert_eq!(health.problems.len(), 1, "{health:?}");
        assert!(health.missing_rules.is_empty());
        health.problems[0].clone()
    };
    computer.write(
        "proc/net/udp",
        "header\n 1: 00000000:0035 00000000:0000 07\n",
    );
    assert!(problem().contains("does not listen"));
    // The number belongs to another program now.
    computer.write("proc/1232/comm", "firefox\n");
    assert!(problem().contains("does not run"));
    computer.remove("run/libvirt/network/default.pid");
    assert!(problem().contains("does not run"));
    computer.remove("usr/bin/dnsmasq");
    assert!(problem().contains("pacman -S dnsmasq"));

    // Without DHCP of its own the network needs none of it.
    computer.write("usr/bin/dnsmasq", "");
    let mut fixed = network();
    fixed.dhcp_enabled = false;
    assert!(computer.host.check(&fixed, &[]).is_good());
    let mut stopped = network();
    stopped.active = false;
    let health = computer.host.check(&stopped, &[]);
    assert!(health.problems[0].contains("is stopped"));
}

#[test]
fn missing_forwarding_and_missing_leases_are_shown() {
    let computer = Computer::new("nat");
    computer.write("etc/ufw/ufw.conf", "ENABLED=no\n");
    computer.write("proc/sys/net/ipv4/ip_forward", "0\n");
    assert!(computer.check().problems[0].contains("ip_forward"));
    let mut isolated = network();
    isolated.mode = VirtualNetworkMode::Isolated;
    assert!(computer.host.check(&isolated, &[]).is_good());

    computer.write("proc/sys/net/ipv4/ip_forward", "1\n");
    let guests = [("win11".to_string(), "52:54:00:AA:BB:CC".to_string())];
    let notes = || computer.host.check(&network(), &guests).notes;
    assert!(notes().is_empty(), "no list of leases can be read");
    computer.write("var/lib/libvirt/dnsmasq/virbr7.status", "");
    assert!(notes()[0].contains("win11"));
    computer.write(
        "var/lib/libvirt/dnsmasq/virbr7.status",
        r#"[{"ip-address":"10.20.4.9","mac-address":"52:54:00:aa:bb:cc"}]"#,
    );
    assert!(notes().is_empty());
}

#[test]
fn unusual_names_and_addresses_never_become_a_command() {
    let computer = Computer::new("names");
    for change in [
        |network: &mut VirtualNetworkSummary| network.bridge = "br0; reboot".into(),
        |network: &mut VirtualNetworkSummary| network.bridge = "--force".into(),
        |network: &mut VirtualNetworkSummary| network.bridge.clear(),
        |network: &mut VirtualNetworkSummary| network.ipv4_address = "$(id)".into(),
        |network: &mut VirtualNetworkSummary| network.prefix = 0,
        |network: &mut VirtualNetworkSummary| network.prefix = 200,
    ] {
        let mut network = network();
        change(&mut network);
        assert!(computer.host.check(&network, &[]).missing_rules.is_empty());
        assert!(repair_arguments(&computer.host, &network).is_err());
    }
}

/// The launcher with a program that writes down how it is called.
#[test]
fn the_repair_adds_all_rules_or_none() {
    let computer = Computer::new("launcher");
    let folder = computer.host.root.join("bin");
    fs::create_dir_all(&folder).unwrap();
    let log = computer.host.root.join("log");
    let program = |refused: &str| {
        let script = format!(
            "#!/bin/bash\necho \"$*\" >> '{}'\ncase \"$*\" in {refused}) echo 'ERROR: no'; exit 1;; esac\n",
            log.display()
        );
        let path = folder.join("ufw");
        fs::write(&path, script).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        let _ = fs::remove_file(&log);
    };
    let launcher = LAUNCHER.replace(
        "PATH=/usr/bin",
        &format!("PATH={}:/usr/bin", folder.display()),
    );
    let run = |arguments: &[String]| {
        let result = run_launcher(&mut Command::new("/usr/bin/bash"), &launcher, arguments);
        (result, fs::read_to_string(&log).unwrap_or_default())
    };
    let arguments = repair_arguments(&computer.host, &network()).unwrap();
    assert_eq!(arguments[3..], ["dhcp", "dns", "internet"]);

    program("nothing");
    let (result, calls) = run(&arguments);
    result.unwrap();
    let calls = calls
        .lines()
        .map(|call| {
            format!(
                "ufw {}",
                call.replace(" comment Veyron: guests of libvirt", "")
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        calls,
        computer.check().missing_rules,
        "exactly what was shown"
    );

    // The last one fails, so the others are taken back.
    program("'route allow'*");
    let (result, calls) = run(&arguments);
    let error = result.unwrap_err().to_string();
    assert!(
        error.contains("not changed") && error.contains("ERROR: no"),
        "{error}"
    );
    let undone = calls.lines().skip(3).collect::<Vec<_>>();
    assert_eq!(
        undone,
        [
            "delete allow in on virbr7 proto udp to 0.0.0.0/0 port 67",
            "delete allow in on virbr7 from 10.20.4.0/22 to 10.20.4.1 port 53",
        ]
    );

    // One of them exists meanwhile. It is not Veyron's to take back.
    program("*'port 67'*) echo 'Skipping adding existing rule' ;; 'route allow'*");
    let (result, calls) = run(&arguments);
    assert!(result.is_err());
    assert_eq!(calls.lines().skip(3).count(), 1);
    assert!(calls.ends_with("port 53\n"), "{calls}");

    program("nothing");
    for wrong in [
        &["virbr7", "10.0.0.0/8"][..],
        &["a b", "10.0.0.0/8", "10.0.0.1", "dhcp"],
        &["virbr7", "any", "10.0.0.1", "dhcp"],
        &["virbr7", "10.0.0.0/8", "10.0.0.1", "disable"],
    ] {
        let wrong = wrong.iter().map(ToString::to_string).collect::<Vec<_>>();
        let (result, calls) = run(&wrong);
        assert!(result.is_err() && calls.is_empty(), "{wrong:?}");
    }

    // The password dialog was closed.
    let cancelled = run_launcher(&mut Command::new("/usr/bin/bash"), "exit 126", &arguments);
    assert!(cancelled.unwrap_err().to_string().contains("cancelled"));
}
