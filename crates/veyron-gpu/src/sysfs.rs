//! Read-only GPU discovery through sysfs and procfs.
//!
//! Nothing in this module writes to the host.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use veyron_core::error::{Error, Result};
use veyron_core::gpu::device::{
    DeviceNode, DisplayOutput, FunctionKind, GpuDevice, GpuInventory, GpuProcess, IommuState,
    PciFunction, StartedProgram, VfioState, VFIO_DRIVER,
};
use veyron_core::gpu::GpuManager;
use veyron_core::ids::PciAddress;
use veyron_core::status::{BackendKind, BackendReadiness};

use crate::programs::{self, Seen};

/// GPU inventory of the running Linux host.
#[derive(Debug)]
pub struct SysfsGpuManager {
    root: PathBuf,
}

impl Default for SysfsGpuManager {
    fn default() -> Self {
        Self::new()
    }
}

impl SysfsGpuManager {
    /// Debug builds can read a copied or invented `/sys` tree instead, so that
    /// the interface can be tested with hardware that is not installed.
    pub fn new() -> Self {
        let simulated = if cfg!(debug_assertions) {
            std::env::var_os("VEYRON_GPU_TEST_ROOT")
        } else {
            None
        };
        Self::with_root(simulated.map_or_else(|| PathBuf::from("/"), PathBuf::from))
    }

    pub fn with_root(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    fn path(&self, relative: &str) -> PathBuf {
        self.root.join(relative)
    }
}

impl GpuManager for SysfsGpuManager {
    fn readiness(&self) -> BackendReadiness {
        if self.path("sys/bus/pci/devices").is_dir() {
            BackendReadiness::Ready
        } else {
            BackendReadiness::NotConnected {
                reason: "this system does not list its PCI devices in /sys".into(),
            }
        }
    }

    fn inventory(&self) -> Result<GpuInventory> {
        let directory = self.path("sys/bus/pci/devices");
        let entries = fs::read_dir(&directory).map_err(|err| Error::BackendNotReady {
            backend: BackendKind::Gpu,
            reason: format!("could not read {}: {err}", directory.display()),
        })?;
        let names = PciNames::load(&self.root);
        let modules = Modules::load(&self.root);
        // Sorted by address, so the list does not jump between refreshes.
        let mut devices: BTreeMap<String, PciFunction> = BTreeMap::new();
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if let Some(function) = read_function(&entry.path(), &name, &names, &modules) {
                devices.insert(name, function);
            }
        }
        let groups = fs::read_dir(self.path("sys/kernel/iommu_groups"))
            .map(|groups| groups.flatten().count() as u32)
            .unwrap_or(0);
        // In "no-IOMMU" mode VFIO invents groups that protect nothing.
        let isolated = devices
            .values()
            .any(|function| function.iommu_group.is_some());
        let (processes, hidden_processes) = read_processes(&self.root);
        let mut gpus = Vec::new();
        for (name, function) in &devices {
            if function.kind != FunctionKind::Display {
                continue;
            }
            // Some cards have a second display function. They are one GPU.
            let first_in_slot = devices.values().all(|other| {
                other.kind != FunctionKind::Display
                    || !same_slot(&other.address, &function.address)
                    || other.address.function >= function.address.function
            });
            if first_in_slot {
                gpus.push(self.read_gpu(&directory.join(name), function, &devices, &processes));
            }
        }
        for gpu in &mut gpus {
            let names = names.lookup(gpu.vendor_id, gpu.device_id);
            gpu.vendor = names.0;
            gpu.product = names.1;
        }
        Ok(GpuInventory {
            iommu: if isolated {
                IommuState::Active
            } else {
                IommuState::Inactive
            },
            iommu_groups: if isolated { groups } else { 0 },
            vfio: if self
                .path(&format!("sys/bus/pci/drivers/{VFIO_DRIVER}"))
                .is_dir()
            {
                VfioState::Loaded
            } else if modules.installed(VFIO_DRIVER) {
                VfioState::Installed
            } else {
                VfioState::Missing
            },
            gpus,
            hidden_processes,
            simulated: self.root != Path::new("/"),
        })
    }
}

impl SysfsGpuManager {
    fn read_gpu(
        &self,
        path: &Path,
        gpu: &PciFunction,
        devices: &BTreeMap<String, PciFunction>,
        processes: &[OpenNodes],
    ) -> GpuDevice {
        let linked = linked_audio(path, devices);
        let mut functions = Vec::new();
        let mut group_neighbours = Vec::new();
        for device in devices.values() {
            let mut device = device.clone();
            device.linked_to_gpu = linked.contains(&device.address);
            if same_slot(&device.address, &gpu.address) || device.linked_to_gpu {
                functions.push(device);
            } else if device.iommu_group.is_some() && device.iommu_group == gpu.iommu_group {
                group_neighbours.push(device);
            }
        }
        let gpu_nodes = self.device_nodes(path, &gpu.address);
        let mut nodes = gpu_nodes.clone();
        for function in &functions {
            if function.kind == FunctionKind::Audio {
                nodes.extend(sound_nodes(
                    &path.with_file_name(function.address.to_string()),
                ));
            }
        }
        GpuDevice {
            pci_address: gpu.address.clone(),
            vendor: String::new(),
            product: String::new(),
            current_driver: gpu.driver.clone(),
            iommu_group: gpu.iommu_group,
            vendor_id: gpu.vendor_id,
            device_id: gpu.device_id,
            integrated: is_integrated(path, gpu),
            boot_display: read(&path.join("boot_vga")).as_deref() == Some("1"),
            functions,
            group_neighbours,
            outputs: outputs(path),
            started: processes
                .iter()
                .filter(|process| process.marks.contains(&gpu.address.to_string()))
                .map(|process| StartedProgram {
                    pid: process.pid,
                    name: process.name.clone(),
                })
                .collect(),
            device_nodes: gpu_nodes
                .iter()
                .map(|node| DeviceNode {
                    path: node.clone(),
                    present: self.root.join(node.trim_start_matches('/')).exists(),
                })
                .collect(),
            processes: processes
                .iter()
                .filter_map(|process| {
                    let device_nodes: Vec<String> = process
                        .nodes
                        .iter()
                        .filter(|node| nodes.contains(node))
                        .cloned()
                        .collect();
                    (!device_nodes.is_empty()).then(|| GpuProcess {
                        pid: process.pid,
                        name: process.name.clone(),
                        device_nodes,
                    })
                })
                .collect(),
            capabilities: capabilities(path, gpu),
        }
    }

    /// Files under `/dev` through which programs use this GPU.
    fn device_nodes(&self, path: &Path, address: &PciAddress) -> Vec<String> {
        let mut nodes: Vec<String> = names_in(&path.join("drm"))
            .into_iter()
            .filter(|name| name.starts_with("card") || name.starts_with("renderD"))
            .map(|name| format!("/dev/dri/{name}"))
            .collect();
        // Compute programs reach every AMD GPU through this one file, so its
        // users count against each GPU on amdgpu.
        if link_name(&path.join("driver")).as_deref() == Some("amdgpu") {
            nodes.push("/dev/kfd".into());
        }
        // The NVIDIA driver has its own device files.
        let information = self.path(&format!("proc/driver/nvidia/gpus/{address}/information"));
        if let Some(minor) = read(&information).and_then(|text| {
            text.lines()
                .find_map(|line| line.strip_prefix("Device Minor:"))
                .and_then(|value| value.trim().parse::<u32>().ok())
        }) {
            nodes.push(format!("/dev/nvidia{minor}"));
            // Shared by all NVIDIA GPUs. Who has them open can use this one.
            nodes.extend(
                [
                    "nvidiactl",
                    "nvidia-modeset",
                    "nvidia-uvm",
                    "nvidia-uvm-tools",
                ]
                .map(|name| format!("/dev/{name}")),
            );
        }
        nodes
    }
}

fn read_function(
    path: &Path,
    address: &str,
    names: &PciNames,
    modules: &Modules,
) -> Option<PciFunction> {
    let address = PciAddress::parse(address).ok()?;
    let vendor_id = read_hex(&path.join("vendor"))? as u16;
    let device_id = read_hex(&path.join("device"))? as u16;
    let kind = FunctionKind::from_class(read_hex(&path.join("class"))?);
    let interesting = kind != FunctionKind::Bridge && kind != FunctionKind::Other;
    let (_, name) = names.lookup(vendor_id, device_id);
    Some(PciFunction {
        address,
        vendor_id,
        device_id,
        kind,
        name,
        driver: link_name(&path.join("driver")),
        driver_override: read(&path.join("driver_override"))
            .filter(|value| !value.is_empty() && value != "(null)"),
        available_drivers: if interesting {
            read(&path.join("modalias"))
                .map(|alias| modules.matching(&alias))
                .unwrap_or_default()
        } else {
            Vec::new()
        },
        iommu_group: iommu_group(path),
        reset_methods: read(&path.join("reset_method"))
            .map(|value| value.split_whitespace().map(str::to_string).collect())
            .unwrap_or_default(),
        linked_to_gpu: false,
    })
}

fn iommu_group(path: &Path) -> Option<u32> {
    let link = path.join("iommu_group");
    if read(&link.join("name")).is_some_and(|name| name.contains("noiommu")) {
        return None;
    }
    link_name(&link)?.parse().ok()
}

/// Audio functions that the kernel ties to this GPU.
///
/// Integrated GPUs are also linked to the sound card of the mainboard, which
/// must stay with the host. Only devices behind the same root port count.
fn linked_audio(path: &Path, devices: &BTreeMap<String, PciFunction>) -> Vec<PciAddress> {
    let own_port = root_port(path);
    names_in(path)
        .iter()
        .filter_map(|name| name.strip_prefix("consumer:pci:"))
        .filter_map(|name| devices.get(name))
        .filter(|device| device.kind == FunctionKind::Audio)
        .filter(|device| {
            let address = device.address.to_string();
            PciAddress::parse(&address).is_ok_and(|other| {
                PciAddress::parse(&file_name(path)).is_ok_and(|own| same_slot(&own, &other))
            }) || (own_port.is_some() && root_port(&path.with_file_name(address)) == own_port)
        })
        .map(|device| device.address.clone())
        .collect()
}

/// The bridge directly below the host bridge, if the device has one.
fn root_port(path: &Path) -> Option<String> {
    let real = fs::canonicalize(path).ok()?;
    let mut parts = real
        .components()
        .map(|part| part.as_os_str().to_string_lossy().into_owned())
        .skip_while(|part| !part.starts_with("pci"));
    parts.next()?;
    let first = parts.next()?;
    // Without a bridge, the next part is the device itself.
    parts.next().map(|_| first)
}

fn is_integrated(path: &Path, gpu: &PciFunction) -> bool {
    const INTEL: u16 = 0x8086;
    const AMD: u16 = 0x1002;
    const AMD_PROCESSOR: u16 = 0x1022;
    match gpu.vendor_id {
        INTEL => gpu.address.domain == 0 && gpu.address.bus == 0,
        // Processor graphics share their slot with encryption and USB devices,
        // and with functions that carry the processor's own vendor ID.
        AMD => names_in(path.parent().unwrap_or(path)).iter().any(|name| {
            let sibling = path.with_file_name(name);
            PciAddress::parse(name).is_ok_and(|other| {
                other != gpu.address
                    && same_slot(&other, &gpu.address)
                    && (read_hex(&sibling.join("class")).is_some_and(|class| class >> 16 == 0x10)
                        || read_hex(&sibling.join("vendor")) == Some(u32::from(AMD_PROCESSOR)))
            })
        }),
        _ => false,
    }
}

fn outputs(path: &Path) -> Vec<DisplayOutput> {
    let mut outputs = Vec::new();
    for card in names_in(&path.join("drm")) {
        if !card.starts_with("card") {
            continue;
        }
        let directory = path.join("drm").join(&card);
        for entry in names_in(&directory) {
            let Some(name) = entry.strip_prefix(&format!("{card}-")) else {
                continue;
            };
            if name.starts_with("Writeback") {
                continue;
            }
            let connector = directory.join(&entry);
            outputs.push(DisplayOutput {
                name: name.to_string(),
                connected: read(&connector.join("status")).as_deref() == Some("connected"),
                enabled: read(&connector.join("enabled")).as_deref() == Some("enabled"),
            });
        }
    }
    outputs
}

fn capabilities(path: &Path, gpu: &PciFunction) -> Vec<(String, String)> {
    let mut items = Vec::new();
    let text = |name: &str| read(&path.join(name));
    if let (Some(speed), Some(width)) = (text("max_link_speed"), text("max_link_width")) {
        if width != "0" && !speed.starts_with("Unknown") {
            items.push((
                "PCI Express link".to_string(),
                format!("up to {speed}, {width} lanes"),
            ));
        }
    }
    if let Some(total) = text("mem_info_vram_total").and_then(|value| value.parse::<u64>().ok()) {
        items.push(("Video memory".into(), size(total)));
    }
    if let Some(window) = text("resource").and_then(|table| largest_window(&table)) {
        items.push(("Largest memory window".into(), size(window)));
    }
    if let Some(state) = text("power/runtime_status") {
        items.push(("Power state".into(), state));
    }
    if let Some(count) = text("sriov_totalvfs").filter(|count| count != "0") {
        items.push((
            "Virtual functions".into(),
            format!("up to {count}, not used by Veyron"),
        ));
    }
    if path.join("physfn").exists() {
        items.push((
            "Virtual function".into(),
            "This is a share of another GPU".into(),
        ));
    }
    items.push((
        "Firmware image".into(),
        if path.join("rom").exists() {
            "The device offers one".into()
        } else {
            "Not offered by the device".into()
        },
    ));
    items.push((
        "Reset methods".into(),
        if gpu.reset_methods.is_empty() {
            "None listed by the kernel".into()
        } else {
            format!("{} (not tested)", gpu.reset_methods.join(", "))
        },
    ));
    items
}

/// Size of the largest memory range in a sysfs `resource` table.
fn largest_window(table: &str) -> Option<u64> {
    const MEMORY: u64 = 0x200;
    table
        .lines()
        // The first six lines are the device's own ranges.
        .take(6)
        .filter_map(|line| {
            let mut values = line
                .split_whitespace()
                .filter_map(|value| u64::from_str_radix(value.trim_start_matches("0x"), 16).ok());
            let (start, end, flags) = (values.next()?, values.next()?, values.next()?);
            (flags & MEMORY != 0 && end > start).then(|| end - start + 1)
        })
        .max()
}

fn size(bytes: u64) -> String {
    const MIB: u64 = 1 << 20;
    if bytes >= 1 << 30 {
        format!("{} GiB", bytes >> 30)
    } else {
        format!("{} MiB", bytes / MIB)
    }
}

/// One process that matters to the GPUs: it has a device file open, or it
/// was started on a GPU with `dynamicgpu run`.
struct OpenNodes {
    pid: u32,
    name: String,
    nodes: Vec<String>,
    /// The GPU addresses it was started on.
    marks: Vec<String>,
}

/// GPU and sound device files that processes have open, the programs started
/// on a GPU, and how many processes could not be read. Kernel threads are
/// skipped; they never open these files and carry no environment.
fn read_processes(root: &Path) -> (Vec<OpenNodes>, u32) {
    let mut found = Vec::new();
    let mut hidden = 0;
    for name in names_in(&root.join("proc")) {
        let Ok(pid) = name.parse::<u32>() else {
            continue;
        };
        let directory = root.join("proc").join(&name);
        let user_process = || read(&directory.join("cmdline")).is_some_and(|line| !line.is_empty());
        let (marks, environment_hidden) = match programs::inspect(&directory) {
            Seen::Marks(marks) => (marks, false),
            Seen::Gone => (Vec::new(), false),
            Seen::Unreadable => (Vec::new(), true),
        };
        let mut nodes: Vec<String> = match fs::read_dir(directory.join("fd")) {
            Ok(entries) => {
                if environment_hidden && user_process() {
                    hidden += 1;
                }
                entries
                    .flatten()
                    .filter_map(|entry| fs::read_link(entry.path()).ok())
                    .map(|target| target.to_string_lossy().into_owned())
                    .filter(|target| {
                        ["/dev/dri/", "/dev/nvidia", "/dev/snd/", "/dev/kfd"]
                            .iter()
                            .any(|prefix| target.starts_with(prefix))
                    })
                    .collect()
            }
            Err(_) => {
                if user_process() {
                    hidden += 1;
                }
                Vec::new()
            }
        };
        nodes.sort();
        nodes.dedup();
        if !nodes.is_empty() || !marks.is_empty() {
            found.push(OpenNodes {
                pid,
                name: read(&directory.join("comm")).unwrap_or_else(|| "unknown".into()),
                nodes,
                marks,
            });
        }
    }
    found.sort_by_key(|process| process.pid);
    (found, hidden)
}

fn sound_nodes(device: &Path) -> Vec<String> {
    let mut nodes = Vec::new();
    for card in names_in(&device.join("sound")) {
        for name in names_in(&device.join("sound").join(&card)) {
            if ["controlC", "pcmC", "hwC"]
                .iter()
                .any(|prefix| name.starts_with(prefix))
            {
                nodes.push(format!("/dev/snd/{name}"));
            }
        }
    }
    nodes
}

/// Vendor and device names from the `pci.ids` database, if it is installed.
struct PciNames(String);

impl PciNames {
    fn load(root: &Path) -> Self {
        let bytes = ["usr/share/hwdata/pci.ids", "usr/share/misc/pci.ids"]
            .iter()
            .find_map(|path| fs::read(root.join(path)).ok())
            .unwrap_or_default();
        Self(String::from_utf8_lossy(&bytes).into_owned())
    }

    fn lookup(&self, vendor: u16, device: u16) -> (String, String) {
        let vendor_prefix = format!("{vendor:04x}  ");
        let device_prefix = format!("\t{device:04x}  ");
        let mut lines = self
            .0
            .lines()
            .skip_while(|line| !line.starts_with(&vendor_prefix));
        let vendor_name = lines
            .next()
            .map(|line| line[vendor_prefix.len()..].trim().to_string())
            .unwrap_or_else(|| match vendor {
                0x10de => "NVIDIA Corporation".into(),
                0x1002 => "Advanced Micro Devices, Inc. [AMD/ATI]".into(),
                0x8086 => "Intel Corporation".into(),
                _ => format!("Vendor {vendor:04x}"),
            });
        let device_name = lines
            .take_while(|line| line.starts_with('\t') || line.starts_with('#') || line.is_empty())
            .find_map(|line| line.strip_prefix(&device_prefix))
            .map(|name| name.trim().to_string())
            .unwrap_or_else(|| format!("Device {device:04x}"));
        (vendor_name, device_name)
    }
}

/// Kernel modules of the running kernel.
struct Modules {
    /// Pattern and module name of every PCI alias.
    aliases: Vec<(String, String)>,
    index: String,
}

impl Modules {
    fn load(root: &Path) -> Self {
        let directory = read(&root.join("proc/sys/kernel/osrelease"))
            .map(|release| root.join("lib/modules").join(release));
        let text = |name: &str| {
            directory
                .as_ref()
                .and_then(|directory| fs::read_to_string(directory.join(name)).ok())
                .unwrap_or_default()
        };
        Self {
            aliases: text("modules.alias")
                .lines()
                .filter_map(|line| {
                    let mut words = line.strip_prefix("alias pci:")?.split_whitespace();
                    Some((words.next()?.to_string(), words.next()?.to_string()))
                })
                .collect(),
            index: text("modules.dep") + &text("modules.builtin"),
        }
    }

    fn matching(&self, modalias: &str) -> Vec<String> {
        let Some(device) = modalias.strip_prefix("pci:") else {
            return Vec::new();
        };
        let mut modules: Vec<String> = self
            .aliases
            .iter()
            .filter(|(pattern, _)| glob(pattern.as_bytes(), device.as_bytes()))
            .map(|(_, module)| module.clone())
            .collect();
        modules.sort();
        modules.dedup();
        modules
    }

    fn installed(&self, module: &str) -> bool {
        let names = [
            format!("/{module}.ko"),
            format!("/{}.ko", module.replace('-', "_")),
        ];
        self.index
            .lines()
            .filter_map(|line| line.split(':').next())
            .any(|path| names.iter().any(|name| path.contains(name)))
    }
}

/// Match a module alias, in which `*` stands for any text.
fn glob(pattern: &[u8], text: &[u8]) -> bool {
    match pattern.split_first() {
        None => text.is_empty(),
        Some((b'*', rest)) => {
            rest.is_empty() || (0..=text.len()).any(|start| glob(rest, &text[start..]))
        }
        Some((expected, rest)) => text
            .split_first()
            .is_some_and(|(actual, text)| actual == expected && glob(rest, text)),
    }
}

fn same_slot(left: &PciAddress, right: &PciAddress) -> bool {
    (left.domain, left.bus, left.slot) == (right.domain, right.bus, right.slot)
}

fn read(path: &Path) -> Option<String> {
    fs::read(path)
        .ok()
        .map(|bytes| String::from_utf8_lossy(&bytes).trim().to_string())
}

fn read_hex(path: &Path) -> Option<u32> {
    u32::from_str_radix(read(path)?.trim_start_matches("0x"), 16).ok()
}

fn link_name(path: &Path) -> Option<String> {
    fs::read_link(path).ok().map(|target| file_name(&target))
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn names_in(path: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(path)
        .map(|entries| {
            entries
                .flatten()
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use std::sync::atomic::{AtomicU32, Ordering};
    use veyron_core::gpu::device::Vendor;
    use veyron_core::gpu::passthrough::{check_gpu, first_blocker, Departure, PciAssignments};

    /// An invented computer in a temporary folder.
    struct Host(PathBuf);

    impl Drop for Host {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    impl Host {
        fn new() -> Self {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let root = std::env::temp_dir().join(format!(
                "veyron-gpu-test-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let host = Self(root);
            fs::create_dir_all(host.0.join("sys/bus/pci/devices")).unwrap();
            host.write("proc/sys/kernel/osrelease", "6.0-test\n");
            host.write(
                "lib/modules/6.0-test/modules.alias",
                "alias pci:v000010DEd*sv*sd*bc03sc00i00* nouveau\n\
                 alias pci:v000010DEd*sv*sd*bc03sc00i00* nvidia\n\
                 alias pci:v00001002d*sv*sd*bc03sc*i* amdgpu\n\
                 alias usb:v1234p* other\n",
            );
            host.write(
                "lib/modules/6.0-test/modules.dep",
                "kernel/drivers/vfio/pci/vfio-pci.ko.zst: kernel/drivers/vfio/vfio.ko.zst\n",
            );
            host.write(
                "usr/share/hwdata/pci.ids",
                "# comment\n1002  AMD\n\t2d59  Wrong vendor\n10de  NVIDIA Corporation\n\t22eb  GB206 Audio\n\t2d59  GB206M [RTX 5060]\n\t\t17aa 3d73  Subsystem\n8086  Intel Corporation\n\t7d67  Arrow Lake\n",
            );
            host
        }

        fn write(&self, path: &str, text: &str) {
            let path = self.0.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }

        /// `location` is the path below `/sys/devices`.
        fn device(&self, location: &str, ids: (u16, u16), class: u32, group: u32, driver: &str) {
            let address = location.rsplit('/').next().unwrap();
            let real = format!("sys/devices/{location}");
            self.write(&format!("{real}/vendor"), &format!("0x{:04x}\n", ids.0));
            self.write(&format!("{real}/device"), &format!("0x{:04x}\n", ids.1));
            self.write(&format!("{real}/class"), &format!("0x{class:06x}\n"));
            self.write(
                &format!("{real}/modalias"),
                &format!(
                    "pci:v{:08X}d{:08X}sv000017AAsd00003D73bc{:02x}sc{:02x}i00\n",
                    ids.0,
                    ids.1,
                    class >> 16,
                    class >> 8 & 0xff
                ),
            );
            self.write(&format!("{real}/driver_override"), "(null)\n");
            let real = self.0.join(real);
            symlink(&real, self.0.join("sys/bus/pci/devices").join(address)).unwrap();
            let group = self.0.join(format!("sys/kernel/iommu_groups/{group}"));
            fs::create_dir_all(&group).unwrap();
            symlink(group, real.join("iommu_group")).unwrap();
            if !driver.is_empty() {
                let driver = self.0.join("sys/bus/pci/drivers").join(driver);
                fs::create_dir_all(&driver).unwrap();
                symlink(driver, real.join("driver")).unwrap();
            }
        }

        /// The layout of a laptop with an Intel and an NVIDIA GPU.
        fn laptop() -> Self {
            let host = Self::new();
            host.device("pci0000:00/0000:00:02.0", INTEL, 0x030000, 0, "i915");
            host.device(
                "pci0000:80/0000:80:1f.3",
                (0x8086, 0x7f50),
                0x040100,
                21,
                "snd",
            );
            let port = "pci0000:00/0000:00:06.0";
            host.device(port, (0x8086, 0xae4d), 0x060400, 4, "pcieport");
            host.device(
                &format!("{port}/0000:02:00.0"),
                NVIDIA,
                0x030000,
                12,
                "nvidia",
            );
            host.device(
                &format!("{port}/0000:02:00.1"),
                (0x10de, 0x22eb),
                0x040300,
                12,
                "snd",
            );
            let intel = "sys/devices/pci0000:00/0000:00:02.0";
            host.write(&format!("{intel}/boot_vga"), "1\n");
            host.write(&format!("{intel}/consumer:pci:0000:80:1f.3/x"), "");
            host.write(&format!("{intel}/drm/card1/card1-eDP-1/status"), CONNECTED);
            host.write(&format!("{intel}/drm/card1/card1-eDP-1/enabled"), "enabled");
            let nvidia = format!("sys/devices/{port}/0000:02:00.0");
            host.write(&format!("{nvidia}/boot_vga"), "0\n");
            host.write(&format!("{nvidia}/consumer:pci:0000:02:00.1/x"), "");
            host.write(
                &format!("{nvidia}/drm/card0/card0-HDMI-A-1/status"),
                "disconnected\n",
            );
            host.write(
                &format!("{nvidia}/drm/card0/card0-HDMI-A-1/enabled"),
                "disabled\n",
            );
            host.write(&format!("{nvidia}/drm/renderD129/dev"), "226:129");
            host.write(&format!("{nvidia}/reset_method"), "flr bus\n");
            host.write(
                "proc/driver/nvidia/gpus/0000:02:00.0/information",
                "Model: \t X\nDevice Minor: \t 0\n",
            );
            host
        }

        fn inventory(&self) -> GpuInventory {
            SysfsGpuManager::with_root(&self.0).inventory().unwrap()
        }
    }

    const CONNECTED: &str = "connected\n";
    const INTEL: (u16, u16) = (0x8086, 0x7d67);
    const NVIDIA: (u16, u16) = (0x10de, 0x2d59);

    #[test]
    fn a_laptop_with_two_gpus_is_described() {
        let host = Host::laptop();
        let found = host.inventory();
        assert!(found.simulated);
        assert_eq!(found.iommu, IommuState::Active);
        assert_eq!(found.iommu_groups, 4);
        assert_eq!(found.vfio, VfioState::Installed);
        assert_eq!(found.gpus.len(), 2);

        let intel = &found.gpus[0];
        assert!(intel.integrated && intel.boot_display);
        assert_eq!(intel.product, "Arrow Lake");
        assert!(intel.outputs[0].enabled);
        // The mainboard's sound card is linked but does not belong to the GPU.
        assert_eq!(intel.passthrough_addresses().len(), 1);

        let nvidia = &found.gpus[1];
        assert!(!nvidia.integrated && !nvidia.boot_display);
        assert_eq!(nvidia.vendor, "NVIDIA Corporation");
        assert_eq!(nvidia.product, "GB206M [RTX 5060]");
        assert_eq!(nvidia.current_driver.as_deref(), Some("nvidia"));
        assert_eq!(nvidia.functions[0].available_drivers, ["nouveau", "nvidia"]);
        assert_eq!(nvidia.functions[0].driver_override, None);
        assert_eq!(nvidia.functions[0].reset_methods, ["flr", "bus"]);
        assert_eq!(nvidia.functions[1].name, "GB206 Audio");
        assert!(nvidia.functions[1].linked_to_gpu);
        assert_eq!(nvidia.passthrough_addresses().len(), 2);
        assert!(nvidia.group_neighbours.is_empty());
    }

    #[test]
    fn programs_that_use_a_gpu_are_found() {
        let host = Host::laptop();
        for (pid, name, node) in [
            (10, "kwin_wayland", "/dev/dri/card1"),
            (11, "game", "/dev/nvidia0"),
            (12, "editor", "/dev/null"),
            (15, "compute", "/dev/nvidia-uvm"),
        ] {
            host.write(&format!("proc/{pid}/comm"), name);
            host.write(&format!("proc/{pid}/cmdline"), name);
            fs::create_dir_all(host.0.join(format!("proc/{pid}/fd"))).unwrap();
            symlink(node, host.0.join(format!("proc/{pid}/fd/3"))).unwrap();
        }
        // Unreadable, and a kernel thread.
        host.write("proc/13/cmdline", "root-service");
        host.write("proc/14/cmdline", "");
        let found = host.inventory();
        assert_eq!(found.hidden_processes, 1);
        assert_eq!(found.gpus[0].processes[0].name, "kwin_wayland");
        let users: Vec<u32> = found.gpus[1]
            .processes
            .iter()
            .map(|process| process.pid)
            .collect();
        assert_eq!(users, [11, 15]);
    }

    /// AMD processor graphics and an AMD card, both on amdgpu.
    #[test]
    fn programs_started_on_a_gpu_are_found_with_their_children() {
        let host = Host::laptop();
        let process = |pid: u32, name: &str, environment: &str| {
            host.write(&format!("proc/{pid}/comm"), name);
            host.write(&format!("proc/{pid}/cmdline"), name);
            host.write(&format!("proc/{pid}/environ"), environment);
            fs::create_dir_all(host.0.join(format!("proc/{pid}/fd"))).unwrap();
        };
        let marked = "LANG=C\0DYNAMICGPU_OFFLOAD=0000:02:00.0\0__NV_PRIME_RENDER_OFFLOAD=1\0";
        // A program and the helper it started; neither has opened the GPU yet.
        process(40, "GravityMark.x64", marked);
        process(41, "helper", marked);
        // The PRIME settings typed by hand, the mark inside another value,
        // and the mark for another GPU.
        process(42, "glxgears", "__NV_PRIME_RENDER_OFFLOAD=1\0");
        process(
            43,
            "sh",
            "NOTE=DYNAMICGPU_OFFLOAD=0000:02:00.0\0DYNAMICGPU_OFFLOAD=0000:02:00.0x\0",
        );
        process(44, "vkcube", "DYNAMICGPU_OFFLOAD=0000:09:00.0\0");
        let found = host.inventory();
        let names = |gpu: &GpuDevice| -> Vec<(u32, String)> {
            gpu.started
                .iter()
                .map(|program| (program.pid, program.name.clone()))
                .collect()
        };
        assert_eq!(
            names(&found.gpus[1]),
            [(40, "GravityMark.x64".into()), (41, "helper".into())]
        );
        assert!(found.gpus[0].started.is_empty());
        assert_eq!(found.hidden_processes, 0);

        // The program crashes; its child is still found.
        fs::remove_dir_all(host.0.join("proc/40")).unwrap();
        assert_eq!(names(&host.inventory().gpus[1]), [(41, "helper".into())]);
        fs::remove_dir_all(host.0.join("proc/41")).unwrap();
        assert!(host.inventory().gpus[1].started.is_empty());
    }

    #[test]
    fn device_files_are_listed_with_their_presence() {
        let host = Host::laptop();
        let nodes = |inventory: &GpuInventory| -> Vec<(String, bool)> {
            inventory.gpus[1]
                .device_nodes
                .iter()
                .map(|node| (node.path.clone(), node.present))
                .collect()
        };
        let before = nodes(&host.inventory());
        assert!(before.contains(&("/dev/dri/renderD129".into(), false)));
        assert!(before.contains(&("/dev/nvidia0".into(), false)));
        assert!(before.contains(&("/dev/nvidiactl".into(), false)));
        // Sound devices are not ways to render.
        assert!(!before.iter().any(|(path, _)| path.starts_with("/dev/snd")));
        for node in ["dev/dri/renderD129", "dev/nvidia0", "dev/nvidiactl"] {
            host.write(node, "");
        }
        let after = nodes(&host.inventory());
        assert!(after.contains(&("/dev/dri/renderD129".into(), true)));
        assert!(after.contains(&("/dev/nvidia0".into(), true)));
        assert!(after.contains(&("/dev/nvidia-uvm".into(), false)));
    }

    #[test]
    fn two_amd_gpus_are_told_apart() {
        let host = Host::new();
        let internal = "pci0000:00/0000:00:08.1";
        host.device(internal, (0x1022, 0x14eb), 0x060400, 3, "pcieport");
        host.device(
            &format!("{internal}/0000:c5:00.0"),
            (0x1002, 0x15bf),
            0x030000,
            20,
            "amdgpu",
        );
        // Not an encryption device: only the processor's vendor ID tells.
        host.device(
            &format!("{internal}/0000:c5:00.5"),
            (0x1022, 0x15e2),
            0x048000,
            21,
            "",
        );
        let card = "pci0000:00/0000:00:01.1/0000:01:00.0/0000:02:00.0";
        host.device(card, (0x1002, 0x744c), 0x030000, 14, "amdgpu");
        let compute = 30;
        host.write(&format!("proc/{compute}/comm"), "rocm-app");
        host.write(&format!("proc/{compute}/cmdline"), "rocm-app");
        fs::create_dir_all(host.0.join(format!("proc/{compute}/fd"))).unwrap();
        symlink("/dev/kfd", host.0.join(format!("proc/{compute}/fd/3"))).unwrap();

        let found = host.inventory();
        let (card, processor) = (&found.gpus[0], &found.gpus[1]);
        assert_eq!(card.pci_address.to_string(), "0000:02:00.0");
        assert!(!card.integrated);
        assert!(processor.integrated);
        assert_eq!(card.maker(), veyron_core::gpu::Vendor::Amd);
        // One compute file serves both GPUs, so both count as used.
        for gpu in [card, processor] {
            assert_eq!(gpu.processes[0].device_nodes, ["/dev/kfd"]);
        }
    }

    #[test]
    fn devices_in_the_same_group_are_reported() {
        let host = Host::laptop();
        host.device(
            "pci0000:00/0000:00:07.0/0000:03:00.0",
            (0x1234, 1),
            0x010802,
            12,
            "nvme",
        );
        let found = host.inventory();
        assert_eq!(found.gpus[1].group_neighbours.len(), 1);
        let checks = check_gpu(
            &found,
            &found.gpus[1],
            &PciAssignments::default(),
            Departure::AtBoot,
        );
        assert_eq!(first_blocker(&checks).unwrap().title, "IOMMU group");
    }

    #[test]
    fn audio_behind_the_switch_of_a_card_belongs_to_the_gpu() {
        let host = Host::new();
        let switch = "pci0000:00/0000:00:01.0/0000:01:00.0";
        let gpu = format!("{switch}/0000:02:01.0/0000:03:00.0");
        host.device(&gpu, (0x8086, 0x56a0), 0x030000, 14, "xe");
        host.device(
            &format!("{switch}/0000:02:04.0/0000:04:00.0"),
            (0x8086, 0x4f90),
            0x040300,
            15,
            "snd",
        );
        host.write(
            &format!("sys/devices/{gpu}/consumer:pci:0000:04:00.0/x"),
            "",
        );
        let found = host.inventory();
        assert!(!found.gpus[0].integrated);
        let addresses = found.gpus[0].passthrough_addresses();
        assert_eq!(addresses.len(), 2);
        assert_eq!(addresses[1].to_string(), "0000:04:00.0");
    }

    #[test]
    fn a_host_without_iommu_or_gpu_is_handled() {
        let host = Host::new();
        let empty = host.inventory();
        assert!(empty.gpus.is_empty());
        assert_eq!(empty.iommu, IommuState::Inactive);

        host.device("pci0000:00/0000:00:01.0", NVIDIA, 0x030200, 0, "");
        fs::remove_file(
            host.0
                .join("sys/devices/pci0000:00/0000:00:01.0/iommu_group"),
        )
        .unwrap();
        let found = host.inventory();
        assert_eq!(found.iommu, IommuState::Inactive);
        assert_eq!(found.gpus[0].iommu_group, None);
        assert_eq!(found.gpus[0].current_driver, None);

        let missing = SysfsGpuManager::with_root("/nonexistent-veyron");
        assert!(missing.inventory().is_err());
        assert!(!matches!(missing.readiness(), BackendReadiness::Ready));
    }

    #[test]
    fn no_iommu_mode_is_not_isolation() {
        let host = Host::new();
        host.device("pci0000:00/0000:00:01.0", NVIDIA, 0x030000, 0, "vfio-pci");
        host.write("sys/kernel/iommu_groups/0/name", "vfio-noiommu\n");
        let found = host.inventory();
        assert_eq!(found.iommu, IommuState::Inactive);
        assert_eq!(found.gpus[0].iommu_group, None);
        assert_eq!(found.vfio, VfioState::Loaded);
    }

    #[test]
    fn aliases_and_windows_are_parsed() {
        assert!(glob(b"v*d01*", b"v10d01sv3"));
        assert!(!glob(b"v*d01", b"v10d01sv3"));
        let table = "0x0000000080000000 0x0000000080ffffff 0x0000000000040200\n\
                     0x0000006000000000 0x00000061ffffffff 0x000000000014220c\n\
                     0x0000000000003000 0x000000000000307f 0x0000000000040101\n";
        assert_eq!(size(largest_window(table).unwrap()), "8 GiB");
    }

    /// Prints what this computer has. It only reads.
    #[test]
    fn this_computer_can_be_read() {
        let manager = SysfsGpuManager::with_root("/");
        if !matches!(manager.readiness(), BackendReadiness::Ready) {
            return;
        }
        let found = manager.inventory().unwrap();
        assert!(!found.simulated);
        println!("{found:#?}");
    }

    /// On real hardware, with the real DynamicGPU:
    /// `VEYRON_REAL_DYNAMICGPU=<DynamicGPU folder or program> cargo test -p veyron-gpu
    /// -- --ignored real_dynamicgpu`.
    #[test]
    #[ignore = "needs the real DynamicGPU and an NVIDIA primary GPU on the nvidia driver"]
    fn real_dynamicgpu_programs_are_listed_on_their_gpu() {
        let folder =
            std::env::var_os("VEYRON_REAL_DYNAMICGPU").expect("set VEYRON_REAL_DYNAMICGPU");
        // A DynamicGPU folder, or the program itself, such as /usr/bin/dynamicgpu.
        let place = Path::new(&folder);
        let program = if place.is_file() {
            place.to_path_buf()
        } else {
            place.join("target/release/dynamicgpu")
        };
        // A shell that starts a child, as launchers do.
        let mut child = std::process::Command::new(program)
            .args(["run", "--", "sh", "-c", "sleep 30 & wait"])
            .spawn()
            .unwrap();
        let shell = child.id();
        std::thread::sleep(std::time::Duration::from_millis(500));
        let inventory = SysfsGpuManager::new().inventory().unwrap();
        let _ = std::process::Command::new("pkill")
            .args(["-P", &shell.to_string()])
            .status();
        let _ = child.kill();
        let _ = child.wait();
        let nvidia = inventory
            .gpus
            .iter()
            .find(|gpu| gpu.maker() == Vendor::Nvidia)
            .expect("an NVIDIA GPU");
        let names: Vec<&str> = nvidia
            .started
            .iter()
            .map(|program| program.name.as_str())
            .collect();
        assert!(
            nvidia.started.iter().any(|program| program.pid == shell),
            "{:?}",
            nvidia.started
        );
        assert!(names.contains(&"sleep"), "the child counts too: {names:?}");
        for other in inventory
            .gpus
            .iter()
            .filter(|gpu| gpu.maker() != Vendor::Nvidia)
        {
            assert!(other.started.is_empty(), "{}", other.pci_address);
        }
        for node in &nvidia.device_nodes {
            assert!(node.present, "{}", node.path);
        }
        assert!(nvidia
            .device_nodes
            .iter()
            .any(|node| node.path.starts_with("/dev/dri/renderD")));
        assert!(
            nvidia
                .device_nodes
                .iter()
                .any(|node| node.path == "/dev/nvidiactl"),
            "{:?}",
            nvidia.device_nodes
        );
        // Ended: nothing is left.
        let after = SysfsGpuManager::new().inventory().unwrap();
        let nvidia = after
            .gpus
            .iter()
            .find(|gpu| gpu.maker() == Vendor::Nvidia)
            .unwrap();
        assert!(nvidia.started.is_empty(), "{:?}", nvidia.started);
    }
}
