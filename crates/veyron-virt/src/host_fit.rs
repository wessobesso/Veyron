//! Make a definition from another computer work on this one.
//!
//! A libvirt definition names many things of the computer it was written on:
//! programs, firmware, machine versions, networks, folders, devices. Whatever
//! is missing here gets a safe replacement or is removed, and every change is
//! reported. Nothing is changed that exists here as well.

use std::path::Path;

use veyron_core::storage::format_bytes;
use virt::connect::Connect;

use crate::settings_xml::{attr_of, elements, first_element};

/// What this computer offers. Read once, so that the rules can be tested.
pub(crate) struct Host {
    /// Machine types, such as `pc-q35-10.1`. Empty if unknown.
    pub(crate) machines: Vec<String>,
    /// Virtual networks, and whether each is active.
    pub(crate) networks: Vec<(String, bool)>,
    pub(crate) cpus: u32,
    pub(crate) memory_bytes: u64,
    pub(crate) swtpm: bool,
    pub(crate) exists: Box<dyn Fn(&str) -> bool>,
}

impl Host {
    pub(crate) fn read(conn: &Connect) -> Self {
        let networks = conn
            .list_all_networks(0)
            .unwrap_or_default()
            .iter()
            .filter_map(|network| Some((network.name().ok()?, network.is_active().ok()?)))
            .collect();
        let machines = conn
            .capabilities()
            .map(|xml| {
                elements(&xml, "machine")
                    .into_iter()
                    .filter_map(|block| Some(text_of(block)?.to_string()))
                    .collect()
            })
            .unwrap_or_default();
        let memory = std::fs::read_to_string("/proc/meminfo")
            .ok()
            .and_then(|text| {
                let line = text.lines().find(|line| line.starts_with("MemTotal:"))?;
                line.split_whitespace().nth(1)?.parse::<u64>().ok()
            })
            .unwrap_or(0);
        Self {
            machines,
            networks,
            cpus: std::thread::available_parallelism().map_or(0, |count| count.get() as u32),
            memory_bytes: memory * 1024,
            swtpm: Path::new("/usr/bin/swtpm").is_file(),
            exists: Box::new(|path| Path::new(path).exists()),
        }
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Fit {
    pub(crate) xml: String,
    /// What was replaced or removed.
    pub(crate) changes: Vec<String>,
    pub(crate) warnings: Vec<String>,
    /// What keeps the machine from working here.
    pub(crate) problems: Vec<String>,
    /// Networks that have to be started before the machine can start.
    pub(crate) start_networks: Vec<String>,
}

pub(crate) fn fit(xml: &str, host: &Host) -> Fit {
    let mut fit = Fit {
        xml: xml.to_string(),
        ..Fit::default()
    };
    fit.programs(host);
    fit.networks(host);
    fit.folders(host);
    fit.devices(host);
    fit.arguments(host);
    fit.resources(host);
    fit
}

impl Fit {
    fn replace(&mut self, old: &str, new: &str) {
        self.xml = self.xml.replacen(old, new, 1);
    }

    fn programs(&mut self, host: &Host) {
        if let Some(block) = first_element(&self.xml, "emulator").map(str::to_string) {
            if text_of(&block).is_some_and(|path| !(host.exists)(path)) {
                // libvirt fills in the QEMU program of this computer.
                self.replace(&block, "");
                self.changes.push(format!(
                    "The QEMU program {} is not installed here. The one of this computer is used.",
                    text_of(&block).unwrap_or_default()
                ));
            }
        }
        let machine = first_element(&self.xml, "os")
            .and_then(|os| first_element(os, "type"))
            .and_then(|kind| attr_of(kind, "machine"));
        if let Some(machine) = machine {
            if !host.machines.is_empty() && !host.machines.contains(&machine) {
                let general = if machine.contains("q35") { "q35" } else { "pc" };
                if host.machines.iter().any(|known| known == general) {
                    for quote in ['\'', '"'] {
                        let old = format!("machine={quote}{machine}{quote}");
                        self.replace(&old, &format!("machine={quote}{general}{quote}"));
                    }
                    self.changes.push(format!(
                        "Machine type {machine} is not known to QEMU here. The current {general} type is used."
                    ));
                } else {
                    self.problems.push(format!(
                        "QEMU on this computer has no machine type {machine}. Install the QEMU package for this architecture."
                    ));
                }
            }
        }
        for block in owned(&self.xml, "seclabel") {
            // Labels name users and policies of the original computer.
            if attr_of(&block, "type").as_deref() == Some("static") {
                self.replace(&block, "");
                self.changes
                    .push("A fixed security label of the original computer was removed.".into());
            }
        }
    }

    fn networks(&mut self, host: &Host) {
        let default = host.networks.iter().any(|(name, _)| name == "default");
        for block in owned(&self.xml, "interface") {
            let source = first_element(&block, "source")
                .unwrap_or_default()
                .to_string();
            let missing = match attr_of(&block, "type").as_deref() {
                Some("network") => {
                    let name = attr_of(&source, "network").unwrap_or_default();
                    match host.networks.iter().find(|(known, _)| *known == name) {
                        Some((_, true)) => None,
                        Some((_, false)) => {
                            if !self.start_networks.contains(&name) {
                                self.changes.push(format!(
                                    "The virtual network {name} is not running. The import starts it."
                                ));
                                self.start_networks.push(name);
                            }
                            None
                        }
                        None => Some(format!("The virtual network {name} does not exist here.")),
                    }
                }
                Some("bridge") => interface(&source, "bridge", "bridge", host),
                Some("direct") => interface(&source, "dev", "network adapter", host),
                Some("hostdev") => {
                    self.replace(&block, "");
                    self.changes.push(
                        "A network adapter of the original computer was assigned to the machine. It was removed; add a network interface in the settings if the machine needs one."
                            .into(),
                    );
                    None
                }
                _ => None,
            };
            let Some(missing) = missing else { continue };
            let (kind, new_source, text) = if default {
                (
                    "network",
                    "<source network='default'/>",
                    "The network \"default\" (NAT) is used",
                )
            } else {
                ("user", "", "User-mode networking is used")
            };
            let mut changed = block.clone();
            let open_end = changed.find('>').map_or(0, |end| end + 1);
            let old = attr_of(&changed, "type").unwrap_or_default();
            let open = changed[..open_end]
                .replace(&format!("type='{old}'"), &format!("type='{kind}'"))
                .replace(&format!("type=\"{old}\""), &format!("type=\"{kind}\""));
            changed.replace_range(..open_end, &open);
            for tag in ["target", "virtualport", "backend"] {
                for inner in owned(&changed, tag) {
                    changed = changed.replacen(&inner, "", 1);
                }
            }
            if !source.is_empty() {
                changed = changed.replacen(&source, new_source, 1);
            }
            self.replace(&block, &changed);
            self.changes.push(format!(
                "{missing} {text}, so the machine has a connection."
            ));
            if default
                && host.networks.contains(&("default".into(), false))
                && !self.start_networks.iter().any(|name| name == "default")
            {
                self.start_networks.push("default".into());
                self.changes.push(
                    "The virtual network default is not running. The import starts it.".into(),
                );
            }
        }
    }

    fn folders(&mut self, host: &Host) {
        for block in owned(&self.xml, "filesystem") {
            let folder = first_element(&block, "source")
                .and_then(|source| attr_of(source, "dir").or_else(|| attr_of(source, "file")));
            if let Some(folder) = folder.filter(|folder| !(host.exists)(folder)) {
                self.replace(&block, "");
                self.changes.push(format!(
                    "The shared folder {folder} does not exist here and was removed. Add a shared folder in the settings if you need one."
                ));
            }
        }
        for tag in ["kernel", "initrd", "dtb"] {
            if let Some(path) = first_element(&self.xml, "os")
                .and_then(|os| first_element(os, tag))
                .and_then(text_of)
                .filter(|path| !(host.exists)(path))
            {
                self.problems.push(format!(
                    "The machine starts from {path}, which is not on this computer. Copy the file there first."
                ));
            }
        }
    }

    fn devices(&mut self, host: &Host) {
        for block in owned(&self.xml, "hostdev") {
            match attr_of(&block, "type").as_deref() {
                Some("usb") => {
                    let source = first_element(&block, "source")
                        .unwrap_or_default()
                        .to_string();
                    if attr_of(&source, "startupPolicy").is_none() {
                        let changed =
                            source.replacen("<source", "<source startupPolicy='optional'", 1);
                        let updated = block.replacen(&source, &changed, 1);
                        self.replace(&block, &updated);
                    }
                    self.changes.push(
                        "A USB device of the original computer is attached when it is plugged in at the start. Without it the machine starts as well."
                            .into(),
                    );
                }
                // PCI devices were taken out before, with a separate report.
                Some("pci") => {}
                kind => {
                    self.replace(&block, "");
                    self.changes.push(format!(
                        "An assigned device of the original computer ({}) was removed.",
                        kind.unwrap_or("unknown")
                    ));
                }
            }
        }
        for block in owned(&self.xml, "input") {
            let device = first_element(&block, "source")
                .and_then(|source| attr_of(source, "evdev").or_else(|| attr_of(source, "dev")));
            if let Some(device) = device.filter(|device| !(host.exists)(device)) {
                self.replace(&block, "");
                self.changes.push(format!(
                    "The input device {device} does not exist here and was removed."
                ));
            }
        }
        for block in owned(&self.xml, "gl") {
            if let Some(node) = attr_of(&block, "rendernode").filter(|node| !(host.exists)(node)) {
                let changed = block
                    .replace(&format!(" rendernode='{node}'"), "")
                    .replace(&format!(" rendernode=\"{node}\""), "");
                self.replace(&block, &changed);
                self.changes.push(format!(
                    "3D acceleration used {node}, which does not exist here. QEMU chooses the device."
                ));
            }
        }
        if let Some(block) = first_element(&self.xml, "tpm").map(str::to_string) {
            let backend = first_element(&block, "backend")
                .unwrap_or_default()
                .to_string();
            if attr_of(&backend, "type").as_deref() == Some("passthrough") {
                let changed =
                    block.replacen(&backend, "<backend type='emulator' version='2.0'/>", 1);
                self.replace(&block, &changed);
                self.changes.push(
                    "The machine used the TPM chip of the original computer. An emulated TPM 2.0 replaces it."
                        .into(),
                );
            }
            if !host.swtpm {
                self.problems.push(
                    "The machine has a TPM, which needs the package swtpm. Install it, then check again."
                        .into(),
                );
            }
        }
    }

    /// Extra QEMU options that name files which are not here would keep the
    /// machine from starting. Somebody added them for a reason, though, so
    /// leaving them out is a warning that says how to keep them.
    fn arguments(&mut self, host: &Host) {
        let blocks = owned(&self.xml, "qemu:arg");
        let mut options: Vec<Vec<(String, String)>> = Vec::new();
        for block in blocks {
            let value = unescape(&attr_of(&block, "value").unwrap_or_default());
            if value.starts_with('-') || options.is_empty() {
                options.push(Vec::new());
            }
            if let Some(option) = options.last_mut() {
                option.push((block, value));
            }
        }
        let missing = |option: &[(String, String)]| {
            option
                .iter()
                .flat_map(|(_, value)| option_files(value))
                .find(|path| !(host.exists)(path))
        };
        let mut gone_ids = Vec::new();
        let mut removed = Vec::new();
        for option in &options {
            if let Some(path) = missing(option) {
                gone_ids.extend(option.iter().filter_map(|(_, value)| field(value, "id")));
                let acpi = option.iter().any(|(_, value)| value == "-acpitable");
                let reason = if option
                    .iter()
                    .any(|(_, value)| client_socket(value).is_some())
                {
                    format!("it connects to {path}. A program creates that socket while it runs, and none does here. If the machine needs it, set that program up first and check again")
                } else if acpi {
                    format!("the ACPI table {path} is neither in the package nor on this computer. The guest then misses what the table describes: for example, Windows can stop an NVIDIA laptop GPU with Code 43 when its battery table is missing. To keep it, copy the file from the original computer to that path and check again")
                } else {
                    format!("{path} is neither in the package nor on this computer. To keep it, copy the file from the original computer to that path and check again")
                };
                removed.push((option, reason));
            }
        }
        for option in &options {
            let user = option
                .iter()
                .filter_map(|(_, value)| field(value, "chardev"))
                .find(|id| gone_ids.contains(id));
            if user.is_some()
                && !removed
                    .iter()
                    .any(|(other, _)| std::ptr::eq(*other, option))
            {
                removed.push((option, "it needs an option that was removed".into()));
            }
        }
        // The order matters, and names such as -acpitable repeat, so each
        // argument is taken out at its own place.
        let mut kept = String::with_capacity(self.xml.len());
        let mut rest = self.xml.as_str();
        for option in &options {
            let gone = removed
                .iter()
                .any(|(other, _)| std::ptr::eq(*other, option));
            for (block, _) in option {
                let end = rest.find(block.as_str()).map_or(0, |at| at + block.len());
                let part = &rest[..end];
                kept.push_str(if gone {
                    part.strip_suffix(block.as_str()).unwrap_or(part)
                } else {
                    part
                });
                rest = &rest[end..];
            }
        }
        kept.push_str(rest);
        self.xml = kept;
        for (option, reason) in removed {
            let text = option
                .iter()
                .map(|(_, value)| value.as_str())
                .collect::<Vec<_>>()
                .join(" ");
            self.warnings.push(format!(
                "The extra QEMU option \"{text}\" is left out, because {reason}."
            ));
        }
        if let Some(block) = first_element(&self.xml, "qemu:commandline").map(str::to_string) {
            if !block.contains("<qemu:arg") && !block.contains("<qemu:env") {
                self.replace(&block, "");
            }
        }
    }

    fn resources(&mut self, host: &Host) {
        let vcpus = first_element(&self.xml, "vcpu")
            .and_then(text_of)
            .and_then(|text| text.parse::<u32>().ok())
            .unwrap_or(0);
        if host.cpus > 0 {
            let too_high = |set: Option<String>| {
                set.is_some_and(|set| highest_cpu(&set).is_some_and(|cpu| cpu >= host.cpus))
            };
            if let Some(block) = first_element(&self.xml, "cputune").map(str::to_string) {
                let pins = ["vcpupin", "emulatorpin", "iothreadpin"];
                if pins
                    .iter()
                    .flat_map(|tag| elements(&block, tag))
                    .any(|pin| too_high(attr_of(pin, "cpuset")))
                {
                    self.replace(&block, "");
                    self.changes.push(format!(
                        "The CPU pinning used processors that this computer does not have (it has {}). It was removed.",
                        host.cpus
                    ));
                }
            }
            if let Some(block) = first_element(&self.xml, "vcpu").map(str::to_string) {
                if let Some(set) =
                    attr_of(&block, "cpuset").filter(|set| too_high(Some(set.clone())))
                {
                    let changed = block
                        .replace(&format!(" cpuset='{set}'"), "")
                        .replace(&format!(" cpuset=\"{set}\""), "");
                    self.replace(&block, &changed);
                }
            }
            if vcpus > host.cpus {
                self.warnings.push(format!(
                    "The machine has {vcpus} processors, more than the {} of this computer. It works, but slowly; reduce them in the settings.",
                    host.cpus
                ));
            }
        }
        if let Some(block) = first_element(&self.xml, "numatune").map(str::to_string) {
            self.replace(&block, "");
            self.changes
                .push("The NUMA memory placement of the original computer was removed.".into());
        }
        let memory = u64::from(crate::xml::parse_memory_mib(&self.xml).unwrap_or(0)) << 20;
        if host.memory_bytes > 0 && memory > host.memory_bytes / 10 * 9 {
            self.warnings.push(format!(
                "The machine wants {} of memory and this computer has {}. Reduce it in the settings before starting the machine.",
                format_bytes(memory),
                format_bytes(host.memory_bytes)
            ));
        }
        if self.xml.contains("<hugepages") {
            self.warnings.push(
                "The machine uses huge pages, which this computer must reserve before the start."
                    .into(),
            );
        }
    }
}

fn interface(source: &str, attr: &str, what: &str, host: &Host) -> Option<String> {
    let name = attr_of(source, attr).unwrap_or_default();
    (!(host.exists)(&format!("/sys/class/net/{name}")))
        .then(|| format!("The {what} {name} does not exist here."))
}

fn owned(xml: &str, tag: &str) -> Vec<String> {
    elements(xml, tag).into_iter().map(str::to_string).collect()
}

fn text_of(block: &str) -> Option<&str> {
    let inner = &block[block.find('>')? + 1..];
    Some(inner[..inner.rfind("</")?].trim()).filter(|text| !text.is_empty())
}

pub(crate) fn unescape(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&apos;", "'")
        .replace("&quot;", "\"")
        .replace("&amp;", "&")
}

fn field(value: &str, name: &str) -> Option<String> {
    value
        .split(',')
        .find_map(|part| part.strip_prefix(name)?.strip_prefix('='))
        .map(str::to_string)
}

/// Files that a QEMU option value reads. A socket that QEMU itself creates is
/// not one of them.
pub(crate) fn option_files(value: &str) -> Vec<String> {
    let creates = value
        .split(',')
        .any(|part| matches!(part, "server" | "server=on" | "server=yes"));
    ["file", "data", "path", "romfile", "filename"]
        .iter()
        .filter(|key| !(creates && **key == "path"))
        .filter_map(|key| field(value, key))
        .filter(|path| path.starts_with('/'))
        .collect()
}

/// The socket of another program that a QEMU option value connects to.
pub(crate) fn client_socket(value: &str) -> Option<String> {
    let path = option_files(value).into_iter().next();
    path.filter(|_| value.starts_with("socket,"))
}

/// The highest number in a list such as `0-3,8,^2`.
fn highest_cpu(set: &str) -> Option<u32> {
    set.split([',', '-'])
        .filter_map(|part| part.trim_start_matches('^').trim().parse().ok())
        .max()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn host() -> Host {
        Host {
            machines: vec!["pc-q35-10.1".into(), "q35".into(), "pc".into()],
            networks: vec![("default".into(), false)],
            cpus: 8,
            memory_bytes: 16 << 30,
            swtpm: true,
            exists: Box::new(|path| {
                matches!(
                    path,
                    "/usr/bin/qemu-system-x86_64" | "/here/table.aml" | "/sys/class/net/br0"
                )
            }),
        }
    }

    const FITTING: &str = "<domain type='kvm'><name>vm</name><memory unit='MiB'>4096</memory>\
        <vcpu>4</vcpu><os><type arch='x86_64' machine='pc-q35-10.1'>hvm</type></os><devices>\
        <emulator>/usr/bin/qemu-system-x86_64</emulator>\
        <interface type='bridge'><source bridge='br0'/></interface>\
        <tpm model='tpm-crb'><backend type='emulator' version='2.0'/></tpm></devices></domain>";

    #[test]
    fn a_definition_that_already_fits_is_not_changed() {
        let fit = fit(FITTING, &host());
        assert_eq!(fit.xml, FITTING);
        assert_eq!(
            (fit.changes.len(), fit.warnings.len(), fit.problems.len()),
            (0, 0, 0)
        );
    }

    #[test]
    fn missing_programs_networks_and_machine_types_are_replaced() {
        let xml = FITTING
            .replace("/usr/bin/qemu-system-x86_64", "/opt/qemu/bin/qemu")
            .replace("pc-q35-10.1", "pc-q35-99.0")
            .replace("br0", "br7");
        let fit = fit(&xml, &host());
        assert!(!fit.xml.contains("/opt/qemu"), "{}", fit.xml);
        assert!(fit.xml.contains("machine='q35'"), "{}", fit.xml);
        assert!(
            fit.xml
                .contains("<interface type='network'><source network='default'/>"),
            "{}",
            fit.xml
        );
        assert_eq!(fit.start_networks, ["default"]);
        assert_eq!(fit.changes.len(), 4, "{:?}", fit.changes);

        let alone = Host {
            networks: Vec::new(),
            ..host()
        };
        let fit = super::fit(&xml, &alone);
        assert!(fit.xml.contains("<interface type='user'>"), "{}", fit.xml);
    }

    #[test]
    fn devices_of_the_original_computer_do_not_block_the_start() {
        let xml = FITTING.replace(
            "<tpm model='tpm-crb'><backend type='emulator' version='2.0'/></tpm>",
            "<hostdev mode='subsystem' type='usb'><source><vendor id='0x1'/></source></hostdev>\
             <hostdev mode='subsystem' type='mdev'><source/></hostdev>\
             <filesystem type='mount'><source dir='/home/other/share'/><target dir='s'/></filesystem>\
             <graphics type='spice'><gl enable='yes' rendernode='/dev/dri/renderD200'/></graphics>\
             <tpm model='tpm-tis'><backend type='passthrough'><device path='/dev/tpm0'/></backend></tpm>",
        );
        let changed = fit(&xml, &host());
        assert!(changed.xml.contains("startupPolicy='optional'"));
        for gone in [
            "mdev",
            "<filesystem",
            "renderD200",
            "passthrough",
            "/dev/tpm0",
        ] {
            assert!(!changed.xml.contains(gone), "{gone}: {}", changed.xml);
        }
        assert!(
            changed.xml.contains("<gl enable='yes'/>"),
            "{}",
            changed.xml
        );
        assert_eq!(changed.changes.len(), 5, "{:?}", changed.changes);
        let without = Host {
            swtpm: false,
            ..host()
        };
        assert!(fit(&xml, &without).problems[0].contains("swtpm"));
    }

    #[test]
    fn options_for_missing_files_are_removed_as_a_whole() {
        let xml = "<domain><qemu:commandline>\
            <qemu:arg value='-acpitable'/><qemu:arg value='file=/here/table.aml'/>\
            <qemu:arg value='-acpitable'/><qemu:arg value='file=/gone/table.aml'/>\
            <qemu:arg value='-chardev'/><qemu:arg value='socket,id=ec,path=/run/gone.sock'/>\
            <qemu:arg value='-device'/><qemu:arg value='isa-thing,chardev=ec'/>\
            <qemu:arg value='-chardev'/><qemu:arg value='socket,id=mon,path=/run/new.sock,server=on'/>\
            </qemu:commandline></domain>";
        let fit = fit(xml, &host());
        assert!(fit.xml.contains("/here/table.aml") && fit.xml.contains("/run/new.sock"));
        assert!(
            !fit.xml.contains("gone") && !fit.xml.contains("isa-thing"),
            "{}",
            fit.xml
        );
        assert_eq!(
            fit.xml,
            "<domain><qemu:commandline>\
            <qemu:arg value='-acpitable'/><qemu:arg value='file=/here/table.aml'/>\
            <qemu:arg value='-chardev'/><qemu:arg value='socket,id=mon,path=/run/new.sock,server=on'/>\
            </qemu:commandline></domain>"
        );
        // Leaving something out is never reported as a routine change.
        assert!(fit.changes.is_empty(), "{:?}", fit.changes);
        assert_eq!(fit.warnings.len(), 3, "{:?}", fit.warnings);
        assert!(fit.warnings[0].contains("-acpitable file=/gone/table.aml"));
        assert!(fit.warnings[0].contains("copy the file from the original computer"));
        assert!(fit.warnings[1].contains("connects to /run/gone.sock"));
        assert!(fit.warnings[2].contains("needs an option that was removed"));
    }

    /// The options of a real machine whose export had none of these files.
    #[test]
    fn a_lost_battery_table_and_a_stopped_service_are_explained() {
        let xml = "<domain><qemu:commandline>\
            <qemu:arg value='-acpitable'/><qemu:arg value='file=/vm/acpi/SSDT1.dat'/>\
            <qemu:arg value='-acpitable'/><qemu:arg value='file=/vm/acpi/MAILBOX.aml'/>\
            <qemu:arg value='-chardev'/>\
            <qemu:arg value='socket,id=nvpcf,path=/run/dynamicgpu/nvpcf.sock,server=off'/>\
            <qemu:arg value='-device'/>\
            <qemu:arg value='isa-serial,chardev=nvpcf,iobase=0x5e0,index=1,irq=3'/>\
            </qemu:commandline></domain>";
        let nothing = fit(xml, &host());
        assert!(!nothing.xml.contains("qemu:arg"), "{}", nothing.xml);
        assert_eq!(nothing.warnings.len(), 4, "{:?}", nothing.warnings);
        assert!(nothing.warnings[0].contains("SSDT1.dat"));
        assert!(nothing.warnings[0].contains("Code 43"));
        assert!(nothing.warnings[2].contains("A program creates that socket"));

        // With the tables in the package, only the connection is left out.
        let tables = Host {
            exists: Box::new(|path| path.starts_with("/vm/acpi/")),
            ..host()
        };
        let fitted = fit(xml, &tables);
        assert_eq!(fitted.xml.matches("-acpitable").count(), 2);
        assert!(!fitted.xml.contains("nvpcf"), "{}", fitted.xml);
        assert_eq!(fitted.warnings.len(), 2, "{:?}", fitted.warnings);

        // With the service running as well, nothing changes.
        let all = Host {
            exists: Box::new(|_| true),
            ..host()
        };
        let fitted = fit(xml, &all);
        assert_eq!((fitted.xml.as_str(), fitted.warnings.len()), (xml, 0));
    }

    #[test]
    fn pinning_and_sizes_follow_the_processor_count() {
        let xml = FITTING.replace(
            "<vcpu>4</vcpu>",
            "<vcpu cpuset='0-15'>12</vcpu><cputune><vcpupin vcpu='0' cpuset='14'/></cputune>",
        );
        let small = fit(&xml, &host());
        assert!(small.xml.contains("<vcpu>12</vcpu>"), "{}", small.xml);
        assert!(!small.xml.contains("cputune"));
        assert!(small.warnings[0].contains("12 processors"));
        let large = Host { cpus: 32, ..host() };
        assert_eq!(fit(&xml, &large).xml, xml);
        let poor = Host {
            memory_bytes: 4 << 30,
            ..host()
        };
        assert!(fit(FITTING, &poor).warnings[0].contains("memory"));
    }
}
