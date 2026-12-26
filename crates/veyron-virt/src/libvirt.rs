use std::sync::Mutex;

use veyron_core::error::{Error, Result};
use veyron_core::gpu::{self, device::GpuRole};
use veyron_core::ids::VmId;
use veyron_core::network::{
    ApplyNicChangesRequest, AttachNicRequest, CreateNetworkRequest, DeleteNetworkRequest,
    DetachNicRequest, HostBridge, StartNetworkRequest, StopNetworkRequest, UpdateNetworkRequest,
    UpdateNicRequest, VirtualNetworkSummary, VmNicInventory,
};
use veyron_core::status::{BackendKind, BackendReadiness};
use veyron_core::storage::{
    AddCdromRequest, AttachDiskRequest, AttachIsoRequest, CreateVolumeRequest, DeleteVolumeRequest,
    DetachDiskRequest, DetachIsoRequest, RemoveCdromRequest, ResizeVolumeRequest,
    StoragePoolSummary, StorageVolumeSummary, VmDiskInfo, VmStorageInventory,
};
use veyron_core::vm::config::VmConfig;
use veyron_core::vm::console::ConsoleEndpoint;
use veyron_core::vm::create::{VmCreateOutcome, VmCreateRequest};
use veyron_core::vm::lifecycle::{require_transition, LifecycleOp};
use veyron_core::vm::settings::{VmSettings, VmSettingsUpdate};
use veyron_core::vm::state::{VmDetails, VmPowerState, VmSummary};
use veyron_core::vm::VmManager;
use virt::connect::Connect;
use virt::domain::Domain;
use virt::sys;

use crate::console::parse_console_endpoint;
use crate::domain_xml::render_domain_xml;
use crate::error::{map_virt_error, resume_error};
use crate::file_access::{wanted_files, Account, FileAccess, Wanted};
use crate::firmware::{host_hardware_capabilities, list_firmware_configs, resolve_firmware};
use crate::network::{
    create_network as define_network, delete_network as undefine_network, get_network,
    list_host_bridges, list_networks, start_network as activate_network,
    stop_network as deactivate_network, update_network as redefine_network, vm_nics as domain_nics,
};
use crate::nic_xml::{
    apply_nics, attach_nic as xml_attach_nic, detach_nic as xml_detach_nic,
    update_nic as xml_update_nic,
};
use crate::report::if_absent;
use crate::settings_xml::{apply_settings, parse_settings};
use crate::state::{map_domain_state, map_state_reason};
use crate::storage::{
    create_volume as create_pool_volume, delete_created_volume,
    delete_volume as delete_pool_volume, ensure_disk_volume, inspect_path, list_pools,
    list_volumes, require_path_exists, resize_volume, volume_domain_owners, volume_exists,
    volume_used_by_any_domain,
};
use crate::storage_xml::{
    add_cdrom as xml_add_cdrom, attach_disk as xml_attach_disk, attach_iso as xml_attach_iso,
    detach_disk as xml_detach_disk, detach_iso as xml_detach_iso, remove_cdrom as xml_remove_cdrom,
};
use crate::usb::{enrich_assigned_usb, validate_usb_conflicts};
use crate::xml::ParsedDomain;

const LIST_FLAGS: sys::virConnectListAllDomainsFlags =
    sys::VIR_CONNECT_LIST_DOMAINS_ACTIVE | sys::VIR_CONNECT_LIST_DOMAINS_INACTIVE;

fn device_fragment<'a>(xml: &'a str, tag: &str, identity: &str) -> Result<&'a str> {
    let open = format!("<{tag}");
    let close = format!("</{tag}>");
    let mut rest = xml;
    while let Some(start) = rest.find(&open) {
        let block = &rest[start..];
        let Some(end) = block.find(&close).map(|end| end + close.len()) else {
            return Err(Error::InvalidConfig(format!(
                "incomplete {tag} XML while preparing a live update"
            )));
        };
        let fragment = &block[..end];
        if fragment.contains(identity) {
            return Ok(fragment);
        }
        rest = &block[end..];
    }
    Err(Error::NotFound(format!(
        "could not find {tag} device {identity} in domain XML"
    )))
}

/// Best-effort compensation for a live disk attach that failed or did not
/// appear in both views. Each side is changed and verified independently so
/// the caller can report any remaining divergence accurately.
fn compensate_live_disk_attach(domain: &Domain, fragment: &str, target: &str) -> String {
    let mut results = Vec::new();
    for (label, flags) in [("live", 0), ("persistent", sys::VIR_DOMAIN_AFFECT_CONFIG)] {
        let xml = match domain.xml_desc(flags) {
            Ok(xml) => xml,
            Err(error) => {
                results.push(format!("could not inspect {label} state ({})", error));
                continue;
            }
        };
        if device_fragment(&xml, "disk", target).is_err() {
            results.push(format!("{label} device already absent"));
            continue;
        }
        match domain.detach_device_flags(fragment, flags) {
            Ok(()) => match domain.xml_desc(flags) {
                Ok(updated) if device_fragment(&updated, "disk", target).is_err() => {
                    results.push(format!("{label} device removed and verified"));
                }
                Ok(_) => results.push(format!("{label} device remains attached")),
                Err(error) => results.push(format!(
                    "{label} detach was accepted but verification failed ({error})"
                )),
            },
            Err(error) => results.push(format!("{label} detach failed ({error})")),
        }
    }
    results.join("; ")
}

/// Flags for reading a definition that will be defined again. Without
/// `SECURE`, libvirt omits console passwords and redefining would erase them.
/// XML read with these flags must not be logged or shown.
const REDEFINE_XML_FLAGS: sys::virDomainXMLFlags =
    sys::VIR_DOMAIN_XML_INACTIVE | sys::VIR_DOMAIN_XML_SECURE;

/// How long a guest gets to release a hot-added NIC during compensation.
const NIC_UNPLUG_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// Where a MAC address is currently present.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct NicPresence {
    live_xml: bool,
    qemu: bool,
    persistent_xml: bool,
}

impl NicPresence {
    const EVERYWHERE: Self = Self {
        live_xml: true,
        qemu: true,
        persistent_xml: true,
    };

    /// Read all three views. `mac` must be lower case, as libvirt stores it.
    /// QEMU is asked directly because libvirt's live XML alone does not prove
    /// that the device exists.
    fn read(domain: &Domain, mac: &str) -> Result<Self> {
        let has_mac = |xml: &str| {
            crate::nic_xml::parse_nics(xml)
                .iter()
                .any(|nic| nic.mac_address.eq_ignore_ascii_case(mac))
        };
        let live = domain
            .xml_desc(0)
            .map_err(|error| map_virt_error(error, "read live NIC configuration"))?;
        let config = domain
            .xml_desc(sys::VIR_DOMAIN_XML_INACTIVE)
            .map_err(|error| map_virt_error(error, "read persistent NIC configuration"))?;
        let devices = domain
            .qemu_monitor_command("info network", sys::VIR_DOMAIN_QEMU_MONITOR_COMMAND_HMP)
            .map_err(|error| map_virt_error(error, "read QEMU network devices"))?;
        Ok(Self {
            live_xml: has_mac(&live),
            qemu: devices.to_ascii_lowercase().contains(mac),
            persistent_xml: has_mac(&config),
        })
    }
}

impl std::fmt::Display for NicPresence {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let word = |present| if present { "present" } else { "absent" };
        write!(
            f,
            "live XML: {}, QEMU: {}, persistent XML: {}",
            word(self.live_xml),
            word(self.qemu),
            word(self.persistent_xml)
        )
    }
}

fn attach_live_isolated_nic(
    conn: &Connect,
    domain: &Domain,
    request: &AttachNicRequest,
    session: bool,
) -> Result<()> {
    let state = LibvirtHypervisor::domain_state(domain)?;
    veyron_core::network::require_running_nic_attach(state)?;
    if !domain
        .is_persistent()
        .map_err(|error| map_virt_error(error, "read domain persistence"))?
    {
        return Err(Error::InvalidState(
            "live NIC attachment requires a persistent virtual machine definition".into(),
        ));
    }
    let original_live = domain
        .xml_desc(0)
        .map_err(|error| map_virt_error(error, "read live NIC configuration"))?;
    let original_config = domain
        .xml_desc(REDEFINE_XML_FLAGS)
        .map_err(|error| map_virt_error(error, "read persistent NIC configuration"))?;
    if ParsedDomain::parse(&original_config).chipset != veyron_core::vm::config::Chipset::Q35 {
        return Err(Error::InvalidConfig(
            "live isolated VirtIO NIC attachment is verified only for Q35 guests".into(),
        ));
    }
    let macs = |xml: &str| {
        let mut macs: Vec<String> = crate::nic_xml::parse_nics(xml)
            .into_iter()
            .map(|nic| nic.mac_address.to_ascii_lowercase())
            .collect();
        macs.sort();
        macs
    };
    let existing = macs(&original_config);
    if macs(&original_live) != existing {
        return Err(Error::InvalidState(
            "live and persistent NIC inventories already differ; refusing another live change"
                .into(),
        ));
    }
    // libvirt stores MAC addresses in lower case.
    let mut mac_address = request.mac_address.trim().to_ascii_lowercase();
    if existing.contains(&mac_address) && !mac_address.is_empty() {
        return Err(Error::AlreadyExists(format!(
            "MAC address {mac_address} is already used by this virtual machine"
        )));
    }
    while mac_address.is_empty() || existing.contains(&mac_address) {
        let [a, b, c] = rand::random::<[u8; 3]>();
        mac_address = format!("52:54:00:{a:02x}:{b:02x}:{c:02x}");
    }
    if free_hotplug_ports(&original_live) == 0 {
        return Err(Error::InvalidState(
            "this virtual machine has no free PCIe hotplug port; power it off to add the network interface".into(),
        ));
    }
    hotplug_isolated_nic(conn, domain, &original_config, &mac_address, session)
}

/// Count PCIe root ports that no device occupies in live domain XML.
fn free_hotplug_ports(live_xml: &str) -> usize {
    let mut ports = Vec::new();
    let mut occupied = Vec::new();
    for tag in live_xml
        .split('<')
        .filter_map(|rest| rest.split('>').next())
    {
        if tag.starts_with("controller ") && tag.contains("model='pcie-root-port'") {
            ports.extend(tag_attribute(tag, "index").and_then(|value| value.parse::<u32>().ok()));
        } else if tag.starts_with("address ") && tag.contains("type='pci'") {
            occupied
                .extend(tag_attribute(tag, "bus").and_then(|value| {
                    u32::from_str_radix(value.trim_start_matches("0x"), 16).ok()
                }));
        }
    }
    ports.iter().filter(|port| !occupied.contains(port)).count()
}

fn tag_attribute<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    tag.split(&format!(" {name}='")).nth(1)?.split('\'').next()
}

/// Persist, hotplug, and verify one NIC, or restore `original_config`.
fn hotplug_isolated_nic(
    conn: &Connect,
    domain: &Domain,
    original_config: &str,
    mac_address: &str,
    session: bool,
) -> Result<()> {
    let updated = xml_attach_nic(
        original_config,
        veyron_core::vm::config::NetworkAttachment::Isolated,
        "",
        veyron_core::vm::config::NetworkModel::Virtio,
        mac_address,
        session,
    )?;
    let fragment = device_fragment(&updated, "interface", mac_address)?.to_string();

    // Persist first. If live hotplug or its verification fails, restore this
    // exact inactive definition and attempt to remove any live partial device.
    conn.define_domain_xml_flags(&updated, sys::VIR_DOMAIN_DEFINE_VALIDATE)
        .map_err(|error| map_virt_error(error, "save persistent isolated NIC"))?;
    let outcome = domain
        .attach_device_flags(&fragment, sys::VIR_DOMAIN_AFFECT_LIVE)
        .map_err(|error| map_virt_error(error, "attach isolated NIC live"))
        .and_then(|_| {
            for nic in crate::nic_xml::parse_nics(&updated) {
                let mac = nic.mac_address.to_ascii_lowercase();
                let presence = NicPresence::read(domain, &mac)?;
                if presence != NicPresence::EVERYWHERE {
                    return Err(Error::Hypervisor(format!(
                        "NIC {mac} did not verify ({presence})"
                    )));
                }
            }
            Ok(())
        });
    outcome.map_err(|error| {
        let compensation =
            compensate_live_nic_attach(conn, domain, original_config, &fragment, mac_address);
        Error::Hypervisor(format!(
            "live NIC attach failed: {error}; compensation: {compensation}"
        ))
    })
}

/// Undo a failed live attach and describe what was actually achieved.
///
/// The unplug request is asynchronous: libvirt accepts it before the guest has
/// released the device, and a guest without a running OS never does. Removal
/// is therefore claimed only after the device is gone from every view.
fn compensate_live_nic_attach(
    conn: &Connect,
    domain: &Domain,
    original_config: &str,
    fragment: &str,
    mac_address: &str,
) -> String {
    let config_result = conn
        .define_domain_xml_flags(original_config, sys::VIR_DOMAIN_DEFINE_VALIDATE)
        .err()
        .map(|error| format!("persistent restore failed ({error})"));
    let attached = |presence: &NicPresence| presence.live_xml || presence.qemu;
    let mut live_result = None;
    if !matches!(NicPresence::read(domain, mac_address), Ok(presence) if !attached(&presence)) {
        match domain.detach_device_flags(fragment, sys::VIR_DOMAIN_AFFECT_LIVE) {
            Ok(_) => {
                let deadline = std::time::Instant::now() + NIC_UNPLUG_WAIT;
                while std::time::Instant::now() < deadline
                    && !matches!(NicPresence::read(domain, mac_address), Ok(presence) if !attached(&presence))
                {
                    std::thread::sleep(std::time::Duration::from_millis(200));
                }
            }
            Err(error) => live_result = Some(format!("live detach failed ({error})")),
        }
    }
    let mut report: Vec<String> = live_result.into_iter().chain(config_result).collect();
    report.push(match NicPresence::read(domain, mac_address) {
        Ok(presence) if !attached(&presence) && !presence.persistent_xml => {
            "the NIC is absent from the running guest and the saved definition".into()
        }
        Ok(presence) => format!("the NIC was not fully removed ({presence})"),
        Err(error) => format!("the remaining state could not be verified ({error})"),
    });
    report.join("; ")
}

/// libvirt adapter for QEMU/KVM domains.
///
/// Connections are opened with [`Connect::open`] so creation and lifecycle
/// operations can run. GPU binding is not performed.
pub struct LibvirtHypervisor {
    inner: Mutex<Inner>,
    /// Held for the whole of an operation that changes something, so changes
    /// run one at a time. Reads do not wait for it.
    changes: Mutex<()>,
    /// Lets QEMU open the files that the user chose.
    access: FileAccess,
}

struct Inner {
    conn: Option<Connect>,
    uri: Option<String>,
    last_error: Option<ErrorSnapshot>,
}

#[derive(Clone)]
struct ErrorSnapshot {
    unavailable: bool,
    reason: String,
}

impl Default for LibvirtHypervisor {
    fn default() -> Self {
        Self::new()
    }
}

/// Whether libvirt still answers. `is_alive` alone does not notice a daemon
/// that was restarted, so this also asks a question.
fn works(conn: &Connect) -> bool {
    crate::report::quietly(|| conn.is_alive().unwrap_or(false) && conn.lib_version().is_ok())
}

impl LibvirtHypervisor {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(Inner {
                conn: None,
                uri: None,
                last_error: None,
            }),
            changes: Mutex::new(()),
            access: FileAccess::default(),
        }
    }

    /// The account that QEMU runs as, if it is not the user's own. Of the
    /// definition, only its own security label matters.
    fn qemu_account(&self, conn: &Connect, xml: &str) -> Result<Option<Account>> {
        #[cfg(test)]
        if let Some(account) = &self.access.pretend {
            return Ok(Some(account.clone()));
        }
        if conn.uri().ok().as_deref() != Some("qemu:///system") {
            return Ok(None);
        }
        let capabilities = conn
            .capabilities()
            .map_err(|err| map_virt_error(err, "read the account that QEMU runs as"))?;
        Ok(Account::of(&capabilities, xml))
    }

    /// The files of a machine and the account that opens them. Nothing for a
    /// machine that runs, because its files are open already.
    fn files_to_open(&self, id: &VmId) -> Result<Option<(Account, Vec<Wanted>)>> {
        self.read_conn(|conn| {
            let domain = Self::lookup(conn, id)?;
            if !matches!(
                Self::domain_state(&domain)?,
                VmPowerState::ShutOff | VmPowerState::Saved
            ) {
                return Ok(None);
            }
            let xml = plain_inactive_xml(&domain)?;
            Ok(self
                .qemu_account(conn, &xml)?
                .map(|account| (account, wanted_files(&xml))))
        })
    }

    /// Let QEMU open a file before a definition refers to it. If that fails,
    /// nothing is saved. No lock is held, because an administrator may be asked.
    fn prepare_new_files(&self, id: Option<&VmId>, files: &[Wanted]) -> Result<()> {
        if files.is_empty() {
            return Ok(());
        }
        let account = self.read_conn(|conn| {
            let xml = match id {
                Some(id) => plain_inactive_xml(&Self::lookup(conn, id)?)?,
                None => String::new(),
            };
            self.qemu_account(conn, &xml)
        })?;
        match account {
            Some(account) => self.access.prepare(&account, files).map(|_| ()),
            None => Ok(()),
        }
    }

    /// Withdraw access to files that no machine refers to any more. If any
    /// definition cannot be read, everything stays until the next time.
    fn withdraw_file_access(&self) {
        let needed = self.read_conn(|conn| {
            if self.qemu_account(conn, "")?.is_none() {
                return Ok(None);
            }
            let domains = conn
                .list_all_domains(LIST_FLAGS)
                .map_err(|err| map_virt_error(err, "list virtual machines"))?;
            let mut files = Vec::new();
            for domain in &domains {
                files.extend(wanted_files(&plain_inactive_xml(domain)?));
                // A machine that runs may still use what was removed.
                let running = domain
                    .xml_desc(0)
                    .map_err(|err| map_virt_error(err, "read domain XML"))?;
                files.extend(wanted_files(&running));
            }
            Ok(Some(files))
        });
        if let Ok(Some(files)) = needed {
            // What could not be withdrawn stays recorded.
            let _ = self.access.withdraw_unneeded(&files);
        }
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, Inner>> {
        self.inner
            .lock()
            .map_err(|_| Error::Hypervisor("libvirt adapter lock was poisoned".into()))
    }

    fn not_connected() -> Error {
        Error::BackendNotReady {
            backend: BackendKind::Virtualization,
            reason: "the hypervisor is not connected".into(),
        }
    }

    /// Run an operation that changes something. Changes run one at a time.
    fn with_conn<T>(&self, op: impl FnOnce(&Connect) -> Result<T>) -> Result<T> {
        let _changes = self
            .changes
            .lock()
            .map_err(|_| Error::Hypervisor("libvirt adapter lock was poisoned".into()))?;
        self.read_conn(op)
    }

    /// Run a read-only operation, also while a change such as a long disk copy
    /// is in progress. The connection lock is released before `op` runs.
    fn read_conn<T>(&self, op: impl FnOnce(&Connect) -> Result<T>) -> Result<T> {
        let (conn, uri) = {
            let inner = self.lock()?;
            (inner.conn.clone(), inner.uri.clone())
        };
        let (Some(conn), Some(uri)) = (conn, uri) else {
            return Err(Self::not_connected());
        };
        if works(&conn) {
            return op(&conn);
        }
        // libvirt was restarted, for example by an update.
        self.connect(&uri)?;
        let conn = self.lock()?.conn.clone();
        op(&conn.ok_or_else(Self::not_connected)?)
    }

    fn lookup<'a>(conn: &'a Connect, id: &VmId) -> Result<Domain> {
        if_absent(|| conn.lookup_domain_by_uuid_string(id.as_str()))
            .or_else(|_| conn.lookup_domain_by_name(id.as_str()))
            .map_err(|err| map_virt_error(err, &format!("lookup {}", id.as_str())))
    }

    fn domain_state(domain: &Domain) -> Result<VmPowerState> {
        let managed_save = domain.has_managed_save(0).unwrap_or(false);
        if let Ok((state, _)) = domain.state() {
            return Ok(map_domain_state(state, managed_save));
        }
        let info = domain
            .info()
            .map_err(|err| map_virt_error(err, "read domain state"))?;
        Ok(map_domain_state(info.state, managed_save))
    }

    fn summary_from_domain(domain: &Domain) -> Result<VmSummary> {
        let name = domain
            .name()
            .map_err(|err| map_virt_error(err, "read domain name"))?;
        let uuid = domain
            .uuid_string()
            .map_err(|err| map_virt_error(err, "read domain UUID"))?;
        let state = Self::domain_state(domain)?;
        Ok(VmSummary {
            id: VmId::new(uuid),
            name,
            state,
            reason: domain
                .state()
                .map(|(_, reason)| map_state_reason(&reason))
                .unwrap_or_default(),
        })
    }

    fn parsed_domain(domain: &Domain) -> Result<(VmSummary, ParsedDomain, String)> {
        let summary = Self::summary_from_domain(domain)?;
        let xml = domain
            .xml_desc(sys::VIR_DOMAIN_XML_INACTIVE)
            .or_else(|_| domain.xml_desc(0))
            .map_err(|err| map_virt_error(err, "read domain XML"))?;
        let mut parsed = ParsedDomain::parse(&xml);
        if parsed.uuid.is_empty() {
            parsed.uuid = summary.id.as_str().to_string();
        }
        if parsed.name.is_empty() {
            parsed.name = summary.name.clone();
        }
        if let Ok(info) = domain.info() {
            if parsed.memory_mib == 0 {
                parsed.memory_mib = (info.max_mem / 1024) as u32;
            }
            if parsed.vcpus == 0 {
                parsed.vcpus = info.nr_virt_cpu;
            }
        }
        if let Ok(os_type) = domain.os_type() {
            if parsed.os_type.is_empty() {
                parsed.os_type = os_type;
            }
        }
        Ok((summary, parsed, xml))
    }
}

impl VmManager for LibvirtHypervisor {
    fn readiness(&self) -> BackendReadiness {
        let (conn, last_error) = match self.lock() {
            Ok(inner) => (inner.conn.clone(), inner.last_error.clone()),
            Err(_) => {
                return BackendReadiness::Unavailable {
                    reason: "libvirt adapter lock was poisoned".into(),
                }
            }
        };
        if let Some(conn) = conn {
            match conn.is_alive() {
                Ok(true) => {
                    return BackendReadiness::Ready;
                }
                Ok(false) => {
                    return BackendReadiness::NotConnected {
                        reason: "the libvirt connection is no longer alive".into(),
                    };
                }
                Err(err) => {
                    return BackendReadiness::NotConnected {
                        reason: map_virt_error(err, "check connection").to_string(),
                    };
                }
            }
        }
        if let Some(error) = last_error.as_ref() {
            if error.unavailable {
                BackendReadiness::Unavailable {
                    reason: error.reason.clone(),
                }
            } else {
                BackendReadiness::NotConnected {
                    reason: error.reason.clone(),
                }
            }
        } else {
            BackendReadiness::NotConnected {
                reason: "the hypervisor is not connected".into(),
            }
        }
    }

    fn uri(&self) -> Option<String> {
        self.lock().ok().and_then(|inner| inner.uri.clone())
    }

    fn connect(&self, uri: &str) -> Result<()> {
        let uri = uri.trim();
        if uri.is_empty() {
            return Err(Error::ConnectionFailed("a libvirt URI is required".into()));
        }

        // Every operation connects first. Reusing a healthy connection keeps it
        // available to the operations that already use it.
        let current = {
            let inner = self.lock()?;
            (inner.uri.as_deref() == Some(uri))
                .then(|| inner.conn.clone())
                .flatten()
        };
        if current.is_some_and(|conn| works(&conn)) {
            return Ok(());
        }

        // Opening can wait for an authentication prompt, so nothing is locked.
        let opened = Connect::open(Some(uri));
        let mut inner = self.lock()?;
        inner.conn = None;
        inner.uri = None;
        match opened {
            Ok(conn) => {
                if let Err(err) = conn.is_alive() {
                    let mapped = map_virt_error(err, &format!("connect {uri}"));
                    inner.last_error = Some(snapshot(&mapped));
                    return Err(mapped);
                }
                inner.conn = Some(conn);
                inner.uri = Some(uri.to_string());
                inner.last_error = None;
                Ok(())
            }
            Err(err) => {
                let mapped = map_virt_error(err, &format!("connect {uri}"));
                inner.last_error = Some(snapshot(&mapped));
                Err(mapped)
            }
        }
    }

    fn disconnect(&self) {
        if let Ok(mut inner) = self.lock() {
            inner.conn = None;
            inner.uri = None;
            inner.last_error = None;
        }
    }

    fn list_vms(&self) -> Result<Vec<VmSummary>> {
        self.read_conn(|conn| {
            let domains = conn
                .list_all_domains(LIST_FLAGS)
                .map_err(|err| map_virt_error(err, "list domains"))?;
            let mut vms = Vec::with_capacity(domains.len());
            for domain in domains {
                vms.push(Self::summary_from_domain(&domain)?);
            }
            vms.sort_by(|left, right| left.name.to_lowercase().cmp(&right.name.to_lowercase()));
            Ok(vms)
        })
    }

    fn get_details(&self, id: &VmId) -> Result<VmDetails> {
        self.read_conn(|conn| {
            let domain = Self::lookup(conn, id)?;
            let (summary, parsed, _) = Self::parsed_domain(&domain)?;
            let mut details = parsed.details(summary.id, summary.state);
            details.reason = summary.reason;
            Ok(details)
        })
    }

    fn guest_information(&self, id: &VmId) -> Result<veyron_core::guest::GuestInformation> {
        self.read_conn(|conn| {
            let domain = Self::lookup(conn, id)?;
            let state = Self::domain_state(&domain)?;
            let xml = domain
                .xml_desc(0)
                .map_err(|err| map_virt_error(err, "read guest integration state"))?;
            Ok(crate::guest_agent::guest_information(
                &domain, id, state, &xml,
            ))
        })
    }

    fn get_config(&self, id: &VmId) -> Result<VmConfig> {
        self.read_conn(|conn| {
            let domain = Self::lookup(conn, id)?;
            let (summary, parsed, _) = Self::parsed_domain(&domain)?;
            Ok(parsed.config(summary.id))
        })
    }

    fn define_vm(&self, config: &VmConfig) -> Result<()> {
        let disk = config
            .disks
            .iter()
            .find(|disk| !disk.readonly)
            .ok_or_else(|| {
                Error::InvalidConfig("defining a VM requires an existing virtual disk path".into())
            })?;
        let iso = config
            .disks
            .iter()
            .find(|disk| disk.readonly)
            .map(|disk| disk.path.clone());
        let request = VmCreateRequest {
            config: config.clone(),
            disk: veyron_core::vm::DiskCreateSpec {
                size_gib: 1,
                format: disk.format,
            },
            iso_path: iso,
            driver_iso_path: None,
            accept_missing_drivers: true,
            confirmed: true,
        };
        self.with_conn(|conn| {
            self.define_existing_disk(conn, &request, &disk.path)?;
            Ok(())
        })
    }

    fn create_vm(&self, request: &VmCreateRequest) -> Result<VmCreateOutcome> {
        request.validate()?;
        let discs = [&request.iso_path, &request.driver_iso_path]
            .into_iter()
            .flatten()
            .map(|path| Wanted::iso(path))
            .collect::<Vec<_>>();
        self.prepare_new_files(None, &discs)?;
        let created = self.with_conn(|conn| {
            if request
                .config
                .disks
                .iter()
                .any(|disk| disk.controller == veyron_core::vm::config::StorageControllerKind::Nvme)
            {
                crate::nvme::require_emulated_nvme_support(conn)?;
            }
            let uri = conn
                .uri()
                .map_err(|err| map_virt_error(err, "read connection URI"))?;
            if if_absent(|| conn.lookup_domain_by_name(request.config.name.trim())).is_ok() {
                return Err(Error::AlreadyExists(format!(
                    "virtual machine {} already exists",
                    request.config.name
                )));
            }
            if if_absent(|| conn.lookup_domain_by_uuid_string(request.config.id.as_str())).is_ok() {
                return Err(Error::AlreadyExists(format!(
                    "virtual machine UUID {} already exists",
                    request.config.id
                )));
            }

            let volume_name = format!(
                "veyron-{}-{}",
                request.config.id,
                volume_name_for(&request.config.name, request.disk.format)
            );
            if volume_exists(conn, &uri, &volume_name)? {
                return Err(Error::AlreadyExists(format!(
                    "storage volume {volume_name} already exists"
                )));
            }

            let volume = ensure_disk_volume(
                conn,
                &uri,
                &volume_name,
                request.disk.format,
                request.disk.size_gib,
                request.config.id.as_str(),
            )?;
            match self.define_existing_disk(conn, request, &volume.path) {
                Ok(summary) => Ok(VmCreateOutcome {
                    summary,
                    disk_path: volume.path,
                }),
                Err(error) => {
                    let _ = delete_created_volume(conn, &uri, &volume_name);
                    Err(error)
                }
            }
        });
        if created.is_err() {
            self.withdraw_file_access();
        }
        created
    }

    fn vm_removal_preview(&self, id: &VmId) -> Result<veyron_core::vm::VmRemovalPreview> {
        self.read_conn(|conn| removal_preview(conn, id))
    }

    fn undefine_vm(&self, request: &veyron_core::vm::RemoveVmRequest) -> Result<()> {
        request.validate()?;
        let removed = self.with_conn(|conn| {
            let preview = removal_preview(conn, &request.vm_id)?;
            veyron_core::vm::removal::require_removable_state(preview.state)?;
            if preview.has_saved_state {
                return Err(Error::InvalidState(
                    "discard this virtual machine's saved state separately before removal".into(),
                ));
            }
            for path in &request.delete_storage_paths {
                if !preview
                    .storage
                    .iter()
                    .any(|entry| entry.path == *path && entry.deletable)
                {
                    return Err(Error::InvalidConfig(format!(
                        "storage path {path} is no longer verified as safe to delete"
                    )));
                }
            }

            let domain = Self::lookup(conn, &request.vm_id)?;
            let uuid = domain
                .uuid_string()
                .map_err(|err| map_virt_error(err, "read virtual machine UUID"))?;
            let snapshots = domain
                .list_all_snapshots(0)
                .map_err(|err| map_virt_error(err, "check virtual machine snapshots"))?;
            if !snapshots.is_empty() {
                return Err(Error::InvalidState(
                    "this virtual machine has snapshots; libvirt cannot unregister it while preserving snapshot metadata. Manage snapshots separately first".into(),
                ));
            }
            if domain
                .has_managed_save(0)
                .map_err(|err| map_virt_error(err, "check saved virtual machine state"))?
            {
                return Err(Error::InvalidState(
                    "discard this virtual machine's saved state separately before removal".into(),
                ));
            }
            domain
                .undefine_flags(
                    sys::VIR_DOMAIN_UNDEFINE_KEEP_NVRAM | sys::VIR_DOMAIN_UNDEFINE_KEEP_TPM,
                )
                .map_err(|err| map_virt_error(err, "unregister virtual machine"))?;

            delete_removal_storage_paths(
                &preview.name,
                &request.delete_storage_paths,
                |path| {
                    let volume = conn
                        .lookup_storage_vol_by_path(path)
                        .map_err(|err| map_virt_error(err, "lookup selected VM disk"))?;
                    if !crate::storage::volume_owned_by(&volume, &uuid) {
                        return Err(Error::InvalidConfig(
                            "Veyron ownership marker changed; volume was preserved".into(),
                        ));
                    }
                    let owners = volume_domain_owners(conn, path)?;
                    if !owners.is_empty() {
                        return Err(Error::InvalidConfig(format!(
                            "volume is now used by {}; it was preserved",
                            owners
                                .iter()
                                .map(|(name, _)| name.as_str())
                                .collect::<Vec<_>>()
                                .join(", ")
                        )));
                    }
                    volume
                        .delete(0)
                        .map_err(|err| map_virt_error(err, "delete selected VM disk"))
                },
            )
        });
        self.withdraw_file_access();
        removed
    }

    fn discard_saved_state(
        &self,
        request: &veyron_core::vm::DiscardSavedStateRequest,
    ) -> Result<()> {
        request.validate()?;
        self.with_conn(|conn| {
            let domain = Self::lookup(conn, &request.vm_id)?;
            let state = Self::domain_state(&domain)?;
            veyron_core::vm::removal::require_saved_state(state)?;
            if !domain
                .has_managed_save(0)
                .map_err(|err| map_virt_error(err, "verify saved virtual machine state"))?
            {
                return Err(Error::InvalidState(
                    "libvirt no longer reports saved state for this virtual machine".into(),
                ));
            }
            domain
                .managed_save_remove(0)
                .map_err(|err| map_virt_error(err, "discard virtual machine saved state"))?;
            if domain
                .has_managed_save(0)
                .map_err(|err| map_virt_error(err, "verify saved state discard"))?
            {
                return Err(Error::Hypervisor(
                    "libvirt reported success but the saved state is still present".into(),
                ));
            }
            if Self::domain_state(&domain)? != VmPowerState::ShutOff {
                return Err(Error::Hypervisor(
                    "saved state was removed, but the virtual machine did not return to powered off state".into(),
                ));
            }
            Ok(())
        })
    }

    fn power_state(&self, id: &VmId) -> Result<VmPowerState> {
        self.read_conn(|conn| {
            let domain = Self::lookup(conn, id)?;
            Self::domain_state(&domain)
        })
    }

    fn review_file_access(&self, id: &VmId) -> Result<veyron_core::vm::FileAccessReview> {
        Ok(self
            .files_to_open(id)?
            .map(|(account, files)| self.access.plan(&account, &files).review())
            .unwrap_or_default())
    }

    fn prepare_file_access(&self, id: &VmId) -> Result<bool> {
        match self.files_to_open(id)? {
            Some((account, files)) => self.access.prepare(&account, &files),
            None => Ok(false),
        }
    }

    fn start_vm(&self, id: &VmId) -> Result<()> {
        // Never start a machine that would make libvirt take a device from the
        // host. The runtime also checks the devices themselves.
        self.start_checked(id, gpu::passthrough::require_startable_definition)
    }

    fn start_vm_with_transferred_gpu(&self, id: &VmId) -> Result<()> {
        self.start_checked(id, gpu::passthrough::require_switchable)
    }

    fn shutdown_vm(&self, id: &VmId) -> Result<()> {
        self.run_active_op(id, LifecycleOp::Shutdown, |domain| {
            domain
                .shutdown()
                .map_err(|err| map_virt_error(err, "request guest shutdown"))
        })
    }

    fn force_stop_vm(&self, id: &VmId) -> Result<()> {
        self.run_active_op(id, LifecycleOp::ForceStop, |domain| {
            domain
                .destroy()
                .map_err(|err| map_virt_error(err, "force stop virtual machine"))
        })
    }

    fn pause_vm(&self, id: &VmId) -> Result<()> {
        self.run_active_op(id, LifecycleOp::Pause, |domain| {
            domain
                .suspend()
                .map_err(|err| map_virt_error(err, "pause virtual machine"))
        })
    }

    fn resume_vm(&self, id: &VmId) -> Result<()> {
        self.run_active_op(id, LifecycleOp::Resume, |domain| {
            // A guest that sleeps is not paused: libvirt refuses to resume it.
            if Self::domain_state(domain)? == VmPowerState::Asleep {
                return domain
                    .pm_wakeup(0)
                    .map_err(|err| map_virt_error(err, "wake virtual machine"));
            }
            domain.resume().map_err(resume_error)
        })
    }

    fn console_endpoint(&self, id: &VmId) -> Result<ConsoleEndpoint> {
        self.read_conn(|conn| {
            let domain = Self::lookup(conn, id)?;
            let state = Self::domain_state(&domain)?;
            ConsoleEndpoint::require_suitable_state(state)?;
            let xml = domain
                .xml_desc(0)
                .map_err(|err| map_virt_error(err, "read live domain XML"))?;
            parse_console_endpoint(&xml)
        })
    }

    fn get_settings(&self, id: &VmId) -> Result<VmSettings> {
        self.read_conn(|conn| {
            let domain = Self::lookup(conn, id)?;
            let xml = domain
                .xml_desc(sys::VIR_DOMAIN_XML_INACTIVE)
                .or_else(|_| domain.xml_desc(0))
                .map_err(|err| map_virt_error(err, "read domain XML"))?;
            let mut settings = parse_settings(&xml, id.clone())?;
            if settings.system.firmware != veyron_core::vm::config::FirmwareKind::Bios {
                settings.system.secure_boot_keys = crate::secure_boot::keys_of(conn, &xml);
            }
            if let Ok(host) = crate::usb::list_host_usb_devices(conn) {
                enrich_assigned_usb(&mut settings.usb.devices, &host);
            }
            Ok(settings)
        })
    }

    fn update_settings(&self, update: &VmSettingsUpdate) -> Result<()> {
        update.validate()?;
        let (before, after) = (&update.original.storage, &update.edited.storage);
        let changes = [
            (&before.iso_path, &after.iso_path),
            (&before.driver_iso_path, &after.driver_iso_path),
        ]
        .map(|(before, after)| (before.trim() != after.trim(), after.trim()));
        let changed = changes.iter().any(|(changed, _)| *changed);
        let discs = changes
            .into_iter()
            .filter(|(changed, path)| *changed && !path.is_empty())
            .map(|(_, path)| Wanted::iso(path))
            .collect::<Vec<_>>();
        self.prepare_new_files(Some(&update.edited.id), &discs)?;
        let saved = self.with_conn(|conn| {
            let domain = Self::lookup(conn, &update.edited.id)?;
            let state = Self::domain_state(&domain)?;
            VmSettings::require_offline(state)?;
            usb_require_offline(state)?;
            if update
                .edited
                .storage
                .disks
                .iter()
                .any(|disk| disk.bus == veyron_core::vm::config::StorageControllerKind::Nvme)
            {
                crate::nvme::require_emulated_nvme_support(conn)?;
            }
            if update.original.general.name != update.edited.general.name
                && if_absent(|| conn.lookup_domain_by_name(update.edited.general.name.trim()))
                    .is_ok()
            {
                return Err(Error::AlreadyExists(format!(
                    "virtual machine {} already exists",
                    update.edited.general.name
                )));
            }
            let capabilities = host_hardware_capabilities();
            if update
                .edited
                .guest_integration
                .enabled_virtiofs()
                .next()
                .is_some()
                && !veyron_core::guest::GuestIntegrationCapabilities::detect().virtiofs_available
            {
                return Err(Error::InvalidConfig(
                    "enabled VirtIO-FS folders require virtiofsd on the host".into(),
                ));
            }
            veyron_core::hardware::validate_firmware_choice(
                update.edited.system.chipset,
                update.edited.system.firmware,
                Some(&capabilities),
            )?;
            veyron_core::hardware::validate_cpu_pinning(
                &update.edited.system.cpu_pins,
                update.edited.system.vcpus,
                Some(&capabilities),
            )?;
            if update.edited.advanced.tpm.enabled
                && update.edited.advanced.tpm.backend == "emulator"
                && !update.original.advanced.tpm.enabled
                && !capabilities.tpm_emulator_supported
            {
                return Err(Error::InvalidConfig(
                    "emulator-backed TPM requires swtpm on this host".into(),
                ));
            }
            let newly_assigned_usb: Vec<_> = update
                .edited
                .usb
                .devices
                .iter()
                .filter(|device| {
                    !update
                        .original
                        .usb
                        .devices
                        .iter()
                        .any(|old| old.identity().matches(&device.identity()))
                })
                .collect();
            if !newly_assigned_usb.is_empty() {
                let host_devices = crate::usb::list_host_usb_devices(conn)?;
                for assigned in newly_assigned_usb {
                    let host = host_devices
                        .iter()
                        .find(|host| host.identity().matches(&assigned.identity()))
                        .ok_or_else(|| {
                            Error::InvalidState(format!(
                                "USB device {} is no longer connected; refresh the device list",
                                assigned.label()
                            ))
                        })?;
                    veyron_core::usb::require_usb_passthrough_safe(host)?;
                }
            }
            validate_usb_conflicts(conn, &update.edited.id, &update.edited.usb.devices)?;
            let xml = inactive_xml(&domain)?;
            let firmware = crate::secure_boot::prepare_change(
                conn,
                &xml,
                &update.original,
                &update.edited,
                update
                    .edited
                    .storage
                    .disks
                    .first()
                    .map(|disk| nvram_path_for(&disk.path)),
            )?;
            let uri = conn.uri().unwrap_or_default();
            let updated = apply_settings(
                &xml,
                &update.original,
                &update.edited,
                firmware.as_ref().map(|change| &change.files),
                firmware.as_ref().map(|change| change.nvram.as_str()),
                uri.contains("session"),
            )?;
            // Deleted again if anything after this fails.
            let variables = match &firmware {
                Some(crate::secure_boot::FirmwareChange {
                    nvram,
                    contents: Some(contents),
                    ..
                }) => Some(crate::secure_boot::place(conn, &updated, nvram, contents)?),
                _ => None,
            };
            let saved = conn
                .define_domain_xml_flags(&updated, sys::VIR_DOMAIN_DEFINE_VALIDATE)
                .map_err(|err| map_virt_error(err, "save virtual machine settings"))?;
            if let Some(change) = &firmware {
                let stored = inactive_xml(&saved).unwrap_or_default();
                if !crate::secure_boot::is_stored(&stored, change) {
                    conn.define_domain_xml(&xml)
                        .map_err(|err| map_virt_error(err, "restore the previous settings"))?;
                    return Err(Error::Hypervisor(
                        "libvirt did not store the firmware as requested. The previous settings are back in place".into(),
                    ));
                }
            }
            if let Some(variables) = variables {
                variables.keep();
            }
            Ok(())
        });
        if changed {
            self.withdraw_file_access();
        }
        saved
    }

    fn list_storage_pools(&self) -> Result<Vec<StoragePoolSummary>> {
        self.read_conn(list_pools)
    }

    fn list_storage_volumes(&self, pool: &str) -> Result<Vec<StorageVolumeSummary>> {
        self.read_conn(|conn| list_volumes(conn, pool))
    }

    fn vm_storage(&self, id: &VmId) -> Result<VmStorageInventory> {
        self.read_conn(|conn| Self::storage_inventory(conn, id))
    }

    fn create_volume(&self, request: &CreateVolumeRequest) -> Result<StorageVolumeSummary> {
        request.validate()?;
        let uri = self.uri().unwrap_or_default();
        self.with_conn(|conn| create_pool_volume(conn, &uri, request))
    }

    fn resize_volume(&self, request: &ResizeVolumeRequest) -> Result<StorageVolumeSummary> {
        request.validate_request()?;
        self.with_conn(|conn| {
            let volumes = list_volumes(conn, &request.pool)?;
            if let Some(volume) = volumes.iter().find(|item| item.name == request.name) {
                if let Some((name, active)) = volume_used_by_any_domain(conn, &volume.path)? {
                    if active {
                        return Err(Error::InvalidState(format!(
                            "volume {} is attached to running virtual machine {name}",
                            request.name
                        )));
                    }
                }
            }
            resize_volume(conn, request)
        })
    }

    fn delete_volume(&self, request: &DeleteVolumeRequest) -> Result<()> {
        request.validate()?;
        self.with_conn(|conn| {
            let volumes = list_volumes(conn, &request.pool)?;
            let volume = volumes
                .iter()
                .find(|item| item.name == request.name)
                .ok_or_else(|| {
                    Error::NotFound(format!(
                        "storage volume {} was not found in pool {}",
                        request.name, request.pool
                    ))
                })?;
            if let Some((name, _)) = volume_used_by_any_domain(conn, &volume.path)? {
                return Err(Error::InvalidConfig(format!(
                    "volume {} is still attached to virtual machine {name}. Detach it before deleting.",
                    request.name
                )));
            }
            delete_pool_volume(conn, request)
        })
    }

    fn attach_disk(&self, request: &AttachDiskRequest) -> Result<VmStorageInventory> {
        request.validate()?;
        let uri = self.uri().unwrap_or_default();
        if request.create.is_none() {
            let iso = request.format == veyron_core::vm::config::DiskFormat::Iso;
            let file = if iso { Wanted::iso } else { Wanted::given };
            self.prepare_new_files(Some(&request.vm_id), &[file(&request.path)])?;
        }
        self.with_conn(|conn| {
            let domain = Self::lookup(conn, &request.vm_id)?;
            let state = Self::domain_state(&domain)?;
            let live = state.is_active();
            if live && state != VmPowerState::Running {
                return Err(Error::InvalidState("live disk hotplug requires a running guest".into()));
            }
            if !live {
                veyron_core::storage::require_offline_storage(state)?;
            }
            if live && request.create.is_some() {
                return Err(Error::InvalidState("create the disk volume while powered off, then attach the existing file-backed volume live".into()));
            }
            if live && request.bus != veyron_core::vm::config::StorageControllerKind::Virtio {
                return Err(Error::InvalidConfig("live disk attachment is verified for VirtIO bus only on this Veyron/QEMU configuration".into()));
            }
            if live && request.format == veyron_core::vm::config::DiskFormat::Iso {
                return Err(Error::InvalidConfig("ISO media attachment remains powered-off-only".into()));
            }
            let xml = inactive_xml(&domain)?;
            if live && ParsedDomain::parse(&xml).chipset != veyron_core::vm::config::Chipset::I440fx {
                return Err(Error::InvalidConfig("live disk hotplug is enabled only for i440fx guests, the chipset verified with available PCI slots; Q35 PCIe hotplug capacity is not preflighted".into()));
            }
            if request.bus == veyron_core::vm::config::StorageControllerKind::Nvme {
                if ParsedDomain::parse(&xml).chipset != veyron_core::vm::config::Chipset::Q35 {
                    return Err(Error::InvalidConfig(
                        "virtual NVMe disks require a Q35 guest chipset".into(),
                    ));
                }
                crate::nvme::require_emulated_nvme_support(conn)?;
            }
            let mut created = None;
            let (path, format) = if let Some(create) = &request.create {
                let volume = crate::storage::create_volume_for_vm(
                    conn,
                    &uri,
                    create,
                    request.vm_id.as_str(),
                )?;
                created = Some((
                    create.pool.clone(),
                    volume.name.clone(),
                    volume.path.clone(),
                ));
                (volume.path, volume.format)
            } else {
                if live && !std::fs::metadata(&request.path).is_ok_and(|metadata| metadata.file_type().is_file()) {
                    return Err(Error::InvalidConfig("live disk hotplug accepts regular file-backed virtual disks only".into()));
                }
                if live {
                    if let Some((owner, _)) = volume_used_by_any_domain(conn, &request.path)? {
                        return Err(Error::InvalidConfig(format!("storage is already assigned to virtual machine {owner}")));
                    }
                }
                if request.bus == veyron_core::vm::config::StorageControllerKind::Nvme
                    && std::fs::metadata(&request.path)
                        .is_ok_and(|metadata| !metadata.file_type().is_file())
                {
                    return Err(Error::InvalidConfig(
                        "physical host NVMe devices cannot be attached; virtual NVMe accepts file-backed disks only".into(),
                    ));
                }
                require_path_exists(&request.path)?;
                (request.path.clone(), request.format)
            };
            if request.bus == veyron_core::vm::config::StorageControllerKind::Nvme
                && !std::fs::metadata(&path)
                    .map(|metadata| metadata.file_type().is_file())
                    .unwrap_or(false)
            {
                rollback_created(conn, created.as_ref());
                return Err(Error::InvalidConfig(
                    "virtual NVMe mode accepts file-backed virtual disks only; physical host NVMe passthrough is not supported".into(),
                ));
            }
            let updated = match xml_attach_disk(&xml, &path, format, request.bus) {
                Ok(updated) => updated,
                Err(error) => {
                    rollback_created(conn, created.as_ref());
                    return Err(error);
                }
            };
            let apply = if live {
                let old_targets: Vec<_> = ParsedDomain::parse(&xml).disks.into_iter().map(|disk| disk.target).collect();
                let target = ParsedDomain::parse(&updated).disks.into_iter().map(|disk| disk.target).find(|target| !old_targets.contains(target)).ok_or_else(|| Error::InvalidConfig("could not identify the newly attached disk".into()))?;
                let fragment = device_fragment(&updated, "disk", &target)?;
                if let Err(error) = domain.attach_device_flags(
                    &fragment,
                    sys::VIR_DOMAIN_AFFECT_LIVE | sys::VIR_DOMAIN_AFFECT_CONFIG,
                ) {
                    let compensation = compensate_live_disk_attach(&domain, &fragment, &target);
                    return Err(Error::Hypervisor(format!(
                        "attach disk live and persistently failed: {}; compensation: {compensation}",
                        map_virt_error(error, "attach disk live and persistently")
                    )));
                }
                let verified = domain
                    .xml_desc(0)
                    .ok()
                    .is_some_and(|xml| device_fragment(&xml, "disk", &target).is_ok())
                    && domain
                        .xml_desc(sys::VIR_DOMAIN_XML_INACTIVE)
                        .ok()
                        .is_some_and(|xml| device_fragment(&xml, "disk", &target).is_ok());
                if !verified {
                    let compensation = compensate_live_disk_attach(&domain, &fragment, &target);
                    return Err(Error::Hypervisor(format!(
                        "disk {target} did not verify in both live and persistent VM configurations; compensation: {compensation}"
                    )));
                }
                Ok(())
            } else {
                Self::define_storage_xml(conn, &request.vm_id, updated)
            };
            match apply {
                Ok(()) => Self::storage_inventory(conn, &request.vm_id),
                Err(error) => {
                    rollback_created(conn, created.as_ref());
                    Err(error)
                }
            }
        })
    }

    fn detach_disk(&self, request: &DetachDiskRequest) -> Result<VmStorageInventory> {
        request.validate()?;
        self.with_conn(|conn| {
            let domain = Self::lookup(conn, &request.vm_id)?;
            veyron_core::storage::require_offline_storage(Self::domain_state(&domain)?)?;
            Self::offline_xml_update(conn, &request.vm_id, |xml| {
                xml_detach_disk(xml, &request.target).map(|(updated, _path)| updated)
            })?;
            Self::storage_inventory(conn, &request.vm_id)
        })
        .inspect(|_| self.withdraw_file_access())
    }

    fn add_cdrom(&self, request: &AddCdromRequest) -> Result<VmStorageInventory> {
        request.validate()?;
        self.with_conn(|conn| {
            Self::offline_xml_update(conn, &request.vm_id, |xml| xml_add_cdrom(xml, request.bus))?;
            Self::storage_inventory(conn, &request.vm_id)
        })
    }

    fn remove_cdrom(&self, request: &RemoveCdromRequest) -> Result<VmStorageInventory> {
        request.validate()?;
        self.with_conn(|conn| {
            Self::offline_xml_update(conn, &request.vm_id, |xml| {
                xml_remove_cdrom(xml, &request.target)
            })?;
            Self::storage_inventory(conn, &request.vm_id)
        })
        .inspect(|_| self.withdraw_file_access())
    }

    fn attach_iso(&self, request: &AttachIsoRequest) -> Result<VmStorageInventory> {
        request.validate()?;
        self.prepare_new_files(Some(&request.vm_id), &[Wanted::iso(&request.iso_path)])?;
        let attached = self.with_conn(|conn| {
            Self::offline_xml_update(conn, &request.vm_id, |xml| {
                xml_attach_iso(xml, &request.target, &request.iso_path)
            })?;
            Self::storage_inventory(conn, &request.vm_id)
        });
        // The ISO that was replaced, or this one if it was not saved.
        self.withdraw_file_access();
        attached
    }

    fn detach_iso(&self, request: &DetachIsoRequest) -> Result<VmStorageInventory> {
        request.validate()?;
        self.with_conn(|conn| {
            Self::offline_xml_update(conn, &request.vm_id, |xml| {
                xml_detach_iso(xml, &request.target)
            })?;
            Self::storage_inventory(conn, &request.vm_id)
        })
        .inspect(|_| self.withdraw_file_access())
    }

    fn list_networks(&self) -> Result<Vec<VirtualNetworkSummary>> {
        self.read_conn(list_networks)
    }

    fn get_network(&self, name: &str) -> Result<VirtualNetworkSummary> {
        self.read_conn(|conn| get_network(conn, name))
    }

    fn repair_network(&self, name: &str) -> Result<VirtualNetworkSummary> {
        let network = self.get_network(name)?;
        crate::network_health::repair(&Default::default(), &network)?;
        self.get_network(name)
    }

    fn list_host_bridges(&self) -> Result<Vec<HostBridge>> {
        list_host_bridges()
    }

    fn create_network(&self, request: &CreateNetworkRequest) -> Result<VirtualNetworkSummary> {
        let mut request = request.clone();
        request.available_bridges = list_host_bridges()?
            .into_iter()
            .map(|bridge| bridge.name)
            .collect();
        request.validate()?;
        self.with_conn(|conn| define_network(conn, &request))
    }

    fn update_network(&self, request: &UpdateNetworkRequest) -> Result<VirtualNetworkSummary> {
        let mut request = request.clone();
        request.available_bridges = list_host_bridges()?
            .into_iter()
            .map(|bridge| bridge.name)
            .collect();
        request.validate()?;
        self.with_conn(|conn| redefine_network(conn, &request))
    }

    fn start_network(&self, request: &StartNetworkRequest) -> Result<VirtualNetworkSummary> {
        request.validate()?;
        self.with_conn(|conn| activate_network(conn, request))
    }

    fn stop_network(&self, request: &StopNetworkRequest) -> Result<VirtualNetworkSummary> {
        request.validate()?;
        self.with_conn(|conn| deactivate_network(conn, request))
    }

    fn delete_network(&self, request: &DeleteNetworkRequest) -> Result<()> {
        request.validate()?;
        self.with_conn(|conn| undefine_network(conn, request))
    }

    fn vm_nics(&self, id: &VmId) -> Result<VmNicInventory> {
        self.read_conn(|conn| domain_nics(conn, id))
    }

    fn attach_nic(&self, request: &AttachNicRequest) -> Result<VmNicInventory> {
        request.validate()?;
        let session = self.uri().unwrap_or_default().contains("session");
        self.with_conn(|conn| {
            let domain = Self::lookup(conn, &request.vm_id)?;
            if request.live {
                attach_live_isolated_nic(conn, &domain, request, session)?;
            } else {
                Self::offline_nic_update(conn, &request.vm_id, |xml| {
                    xml_attach_nic(
                        xml,
                        request.attachment,
                        &request.source,
                        request.model,
                        &request.mac_address,
                        session,
                    )
                })?;
            }
            domain_nics(conn, &request.vm_id)
        })
    }

    fn detach_nic(&self, request: &DetachNicRequest) -> Result<VmNicInventory> {
        request.validate()?;
        self.with_conn(|conn| {
            Self::offline_nic_update(conn, &request.vm_id, |xml| {
                xml_detach_nic(xml, request.index)
            })?;
            domain_nics(conn, &request.vm_id)
        })
    }

    fn update_nic(&self, request: &UpdateNicRequest) -> Result<VmNicInventory> {
        request.validate()?;
        let session = self.uri().unwrap_or_default().contains("session");
        self.with_conn(|conn| {
            Self::offline_nic_update(conn, &request.vm_id, |xml| {
                xml_update_nic(
                    xml,
                    request.index,
                    request.attachment,
                    &request.source,
                    request.model,
                    &request.mac_address,
                    session,
                )
            })?;
            domain_nics(conn, &request.vm_id)
        })
    }

    fn apply_nic_changes(&self, request: &ApplyNicChangesRequest) -> Result<VmNicInventory> {
        request.validate()?;
        let session = self.uri().unwrap_or_default().contains("session");
        self.with_conn(|conn| {
            Self::offline_nic_update(conn, &request.vm_id, |xml| {
                apply_nics(xml, &request.edited, session)
            })?;
            domain_nics(conn, &request.vm_id)
        })
    }

    fn list_snapshots(&self, id: &VmId) -> Result<veyron_core::snapshot::SnapshotInventory> {
        self.read_conn(|conn| {
            let domain = Self::lookup(conn, id)?;
            let state = Self::domain_state(&domain)?;
            crate::snapshot::list_snapshots(conn, id, state)
        })
    }

    fn create_snapshot(
        &self,
        request: &veyron_core::snapshot::CreateSnapshotRequest,
    ) -> Result<veyron_core::snapshot::SnapshotInventory> {
        self.with_conn(|conn| {
            let domain = Self::lookup(conn, &request.vm_id)?;
            let state = Self::domain_state(&domain)?;
            crate::snapshot::create_snapshot(conn, request, state)
        })
    }

    fn restore_snapshot(
        &self,
        request: &veyron_core::snapshot::RestoreSnapshotRequest,
    ) -> Result<veyron_core::snapshot::SnapshotInventory> {
        self.with_conn(|conn| crate::snapshot::restore_snapshot(conn, request))
    }

    fn rename_snapshot(
        &self,
        request: &veyron_core::snapshot::RenameSnapshotRequest,
    ) -> Result<veyron_core::snapshot::SnapshotInventory> {
        self.with_conn(|conn| crate::snapshot::rename_snapshot(conn, request))
    }

    fn delete_snapshot(
        &self,
        request: &veyron_core::snapshot::DeleteSnapshotRequest,
    ) -> Result<veyron_core::snapshot::SnapshotInventory> {
        self.with_conn(|conn| crate::snapshot::delete_snapshot(conn, request))
    }

    fn clone_vm(
        &self,
        request: &veyron_core::clone::CloneVmRequest,
        control: &dyn veyron_core::clone::CloneControl,
    ) -> Result<veyron_core::clone::CloneVmOutcome> {
        self.with_conn(|conn| crate::clone::clone_vm(conn, request, control))
    }

    fn inspect_import(
        &self,
        request: &veyron_core::portability::ImportInspectRequest,
    ) -> Result<veyron_core::portability::ImportReview> {
        self.read_conn(|conn| crate::import::inspect_import(conn, request))
    }

    fn import_vm(
        &self,
        request: &veyron_core::portability::ImportRequest,
        control: &dyn veyron_core::portability::OperationControl,
    ) -> Result<veyron_core::portability::ImportOutcome> {
        // Copying can take long. It has a connection of its own, so that other
        // machines can be used meanwhile and an old connection does not matter
        // when the machine is defined.
        let uri = self.lock()?.uri.clone().ok_or_else(Self::not_connected)?;
        let own = Connect::open(Some(&uri))
            .map_err(|err| map_virt_error(err, &format!("connect {uri}")))?;
        let prepared = crate::import::prepare(&own, request, control)?;
        self.with_conn(|conn| crate::import::finish(conn, prepared, control))
    }

    fn export_vm(
        &self,
        request: &veyron_core::portability::ExportRequest,
        control: &dyn veyron_core::portability::OperationControl,
    ) -> Result<veyron_core::portability::ExportOutcome> {
        self.with_conn(|conn| crate::package::export_vm(conn, request, control))
    }

    fn unpack_import(
        &self,
        archive: &str,
        control: &dyn veyron_core::portability::OperationControl,
    ) -> Result<String> {
        crate::package::unpack(archive, control)
    }

    fn discard_unfinished(&self, folder: &str) -> Result<()> {
        self.with_conn(|conn| crate::import::discard(conn, folder))
    }

    fn read_domain_xml(&self, id: &VmId) -> Result<String> {
        self.read_conn(|conn| crate::portability::read_domain_xml(conn, id))
    }

    fn storage_pool_path(&self, pool: &str) -> Result<String> {
        self.read_conn(|conn| crate::portability::storage_pool_path(conn, pool))
    }

    fn list_host_usb_devices(&self) -> Result<Vec<veyron_core::usb::HostUsbDevice>> {
        self.read_conn(crate::usb::list_host_usb_devices)
    }

    fn list_host_nvme_namespaces(&self) -> Result<Vec<veyron_core::storage::HostNvmeNamespace>> {
        crate::nvme::list_host_nvme_namespaces()
    }

    fn pci_assignments(&self) -> Result<veyron_core::gpu::passthrough::PciAssignments> {
        const LOCAL: [&str; 2] = ["qemu:///session", "qemu:///system"];
        self.read_conn(|conn| {
            let current = self.lock()?.uri.clone().unwrap_or_default();
            let mut machines = Self::pci_assignments_of(conn, &current)?;
            let mut unchecked = Vec::new();
            for other in LOCAL.into_iter().filter(|uri| *uri != current) {
                let found = Connect::open_read_only(Some(other))
                    .map_err(|err| map_virt_error(err, &format!("connect {other}")))
                    .and_then(|conn| Self::pci_assignments_of(&conn, other));
                match found {
                    Ok(found) => machines.extend(found),
                    Err(error) => unchecked.push(format!("{other}: {error}")),
                }
            }
            Ok(veyron_core::gpu::passthrough::PciAssignments {
                machines,
                unchecked,
            })
        })
    }

    fn preview_gpu_change(
        &self,
        change: &veyron_core::gpu::passthrough::GpuChange,
    ) -> Result<veyron_core::gpu::passthrough::GpuChangePreview> {
        self.read_conn(|conn| {
            let (_, xml) = Self::offline_gpu_domain(conn, change.vm_id())?;
            let edit = Self::edit_gpu(&xml, change)?;
            Ok(veyron_core::gpu::passthrough::GpuChangePreview {
                added: edit.added,
                removed: edit.removed,
                fingerprint: crate::gpu_xml::fingerprint(&xml),
            })
        })
    }

    fn apply_gpu_change(
        &self,
        change: &veyron_core::gpu::passthrough::GpuChange,
        fingerprint: u64,
    ) -> Result<()> {
        self.with_conn(|conn| {
            let (_, original) = Self::offline_gpu_domain(conn, change.vm_id())?;
            if crate::gpu_xml::fingerprint(&original) != fingerprint {
                return Err(Error::GpuRefused(
                    "the virtual machine was changed since the review; review the change again"
                        .into(),
                ));
            }
            let edit = Self::edit_gpu(&original, change)?;
            let expected = match change {
                veyron_core::gpu::passthrough::GpuChange::Assign { devices, .. } => {
                    devices.as_slice()
                }
                veyron_core::gpu::passthrough::GpuChange::Remove { .. } => &[],
            };
            Self::save_gpu_xml(conn, &original, &edit.xml, expected)
        })
    }

    fn list_firmware_configs(&self) -> Result<Vec<veyron_core::hardware::FirmwareConfig>> {
        Ok(list_firmware_configs())
    }

    fn host_hardware_capabilities(
        &self,
    ) -> Result<veyron_core::hardware::HostHardwareCapabilities> {
        Ok(host_hardware_capabilities())
    }
}

fn usb_require_offline(state: VmPowerState) -> Result<()> {
    veyron_core::usb::require_offline_usb(state)
}

fn rollback_created(conn: &Connect, created: Option<&(String, String, String)>) {
    let Some((pool, name, _)) = created else {
        return;
    };
    let pool_name = if pool.trim().is_empty() {
        "veyron"
    } else {
        pool.as_str()
    };
    let _ = crate::storage::delete_volume(
        conn,
        &DeleteVolumeRequest {
            pool: pool_name.to_string(),
            name: name.clone(),
            confirmed: true,
        },
    );
}

/// Read the saved definition for an edit that will define it again.
/// The saved definition, without console passwords. It is never saved again.
fn plain_inactive_xml(domain: &Domain) -> Result<String> {
    domain
        .xml_desc(sys::VIR_DOMAIN_XML_INACTIVE)
        .map_err(|err| map_virt_error(err, "read inactive domain XML"))
}

fn inactive_xml(domain: &Domain) -> Result<String> {
    domain
        .xml_desc(REDEFINE_XML_FLAGS)
        .or_else(|_| domain.xml_desc(sys::VIR_DOMAIN_XML_SECURE))
        .map_err(|err| map_virt_error(err, "read inactive domain XML"))
}

fn controller_from_bus(bus: &str) -> veyron_core::vm::config::StorageControllerKind {
    use veyron_core::vm::config::StorageControllerKind;
    match bus {
        "ide" => StorageControllerKind::Ide,
        "sata" => StorageControllerKind::Sata,
        "scsi" => StorageControllerKind::Scsi,
        "nvme" => StorageControllerKind::Nvme,
        _ => StorageControllerKind::Virtio,
    }
}

impl LibvirtHypervisor {
    fn storage_inventory(conn: &Connect, id: &VmId) -> Result<VmStorageInventory> {
        let domain = Self::lookup(conn, id)?;
        let xml = inactive_xml(&domain)?;
        let parsed = ParsedDomain::parse(&xml);
        let mut disks = Vec::new();
        let mut optical = Vec::new();
        for disk in parsed.disks {
            let (format, capacity_bytes, allocation_bytes) = inspect_path(conn, &disk.path);
            let info = VmDiskInfo {
                path: disk.path,
                device: disk.device.clone(),
                target: disk.target,
                bus: controller_from_bus(&disk.bus),
                format: if disk.device == "cdrom" {
                    veyron_core::vm::config::DiskFormat::Iso
                } else {
                    format
                },
                capacity_bytes,
                allocation_bytes,
                readonly: disk.readonly,
            };
            if disk.device == "cdrom" {
                optical.push(info);
            } else {
                disks.push(info);
            }
        }
        Ok(VmStorageInventory {
            id: id.clone(),
            disks,
            optical,
        })
    }

    fn offline_xml_update(
        conn: &Connect,
        id: &VmId,
        edit: impl FnOnce(&str) -> Result<String>,
    ) -> Result<()> {
        let domain = Self::lookup(conn, id)?;
        let state = Self::domain_state(&domain)?;
        veyron_core::storage::require_offline_storage(state)?;
        let xml = inactive_xml(&domain)?;
        let updated = edit(&xml)?;
        Self::define_storage_xml(conn, id, updated)
    }

    fn define_storage_xml(conn: &Connect, id: &VmId, xml: String) -> Result<()> {
        let _ = id;
        conn.define_domain_xml_flags(&xml, sys::VIR_DOMAIN_DEFINE_VALIDATE)
            .map_err(|err| map_virt_error(err, "save virtual machine storage"))?;
        Ok(())
    }

    fn offline_nic_update(
        conn: &Connect,
        id: &VmId,
        edit: impl FnOnce(&str) -> Result<String>,
    ) -> Result<()> {
        let domain = Self::lookup(conn, id)?;
        let state = Self::domain_state(&domain)?;
        veyron_core::network::require_offline_nics(state)?;
        let xml = inactive_xml(&domain)?;
        let updated = edit(&xml)?;
        conn.define_domain_xml_flags(&updated, sys::VIR_DOMAIN_DEFINE_VALIDATE)
            .map_err(|err| map_virt_error(err, "save virtual machine network interfaces"))?;
        Ok(())
    }

    fn run_active_op(
        &self,
        id: &VmId,
        op: LifecycleOp,
        action: impl FnOnce(&Domain) -> Result<()>,
    ) -> Result<()> {
        self.with_conn(|conn| {
            let domain = Self::lookup(conn, id)?;
            let state = Self::domain_state(&domain)?;
            require_transition(state, op)?;
            action(&domain)
        })
    }

    /// Start a powered off machine if `permitted` accepts its PCI devices.
    fn start_checked(
        &self,
        id: &VmId,
        permitted: fn(&gpu::passthrough::VmPciAssignment) -> Result<()>,
    ) -> Result<()> {
        // Permissions may have changed since the file was chosen.
        self.prepare_file_access(id)?;
        self.with_conn(|conn| {
            let domain = Self::lookup(conn, id)?;
            let state = Self::domain_state(&domain)?;
            require_transition(state, LifecycleOp::Start)?;
            permitted(&Self::pci_assignment(
                &domain,
                &conn.uri().unwrap_or_default(),
            )?)?;
            domain
                .create()
                .map_err(|err| map_virt_error(err, "start virtual machine"))?;
            let started = Self::domain_state(&domain)?;
            if started.is_active() {
                Ok(())
            } else {
                Err(Error::Hypervisor(format!(
                    "virtual machine did not become active after start (state: {started:?})"
                )))
            }
        })
    }

    fn pci_assignment(
        domain: &Domain,
        connection: &str,
    ) -> Result<veyron_core::gpu::passthrough::VmPciAssignment> {
        let summary = Self::summary_from_domain(domain)?;
        let xml = domain
            .xml_desc(sys::VIR_DOMAIN_XML_INACTIVE)
            .map_err(|err| map_virt_error(err, "read domain XML"))?;
        let mut devices = crate::gpu_xml::assigned_devices(&xml);
        // A running machine may still use a device that was removed on disk.
        if summary.state.is_active() {
            let live = domain
                .xml_desc(0)
                .map_err(|err| map_virt_error(err, "read live domain XML"))?;
            for device in crate::gpu_xml::assigned_devices(&live) {
                if !devices.iter().any(|known| known.address == device.address) {
                    devices.push(device);
                }
            }
        }
        Ok(veyron_core::gpu::passthrough::VmPciAssignment {
            vm_id: summary.id,
            vm_name: summary.name,
            connection: connection.to_string(),
            state: summary.state,
            role: crate::gpu_xml::role(&xml),
            saved_by_veyron: crate::gpu_xml::saved_by_veyron(&xml),
            devices,
        })
    }

    fn pci_assignments_of(
        conn: &Connect,
        connection: &str,
    ) -> Result<Vec<veyron_core::gpu::passthrough::VmPciAssignment>> {
        let domains = conn
            .list_all_domains(LIST_FLAGS)
            .map_err(|err| map_virt_error(err, "list virtual machines"))?;
        let mut machines = Vec::new();
        for domain in &domains {
            match Self::pci_assignment(domain, connection) {
                Ok(machine) if machine.devices.is_empty() && machine.role == GpuRole::Emulated => {}
                Ok(machine) => machines.push(machine),
                // Removed while the list was read.
                Err(Error::NotFound(_)) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(machines)
    }

    fn edit_gpu(
        xml: &str,
        change: &veyron_core::gpu::passthrough::GpuChange,
    ) -> Result<crate::gpu_xml::GpuEdit> {
        use veyron_core::gpu::passthrough::GpuChange;
        match change {
            GpuChange::Assign { devices, mode, .. } => crate::gpu_xml::assign(xml, devices, *mode),
            GpuChange::Remove { .. } => crate::gpu_xml::remove(xml),
        }
    }

    /// Save a definition and read it back. The original returns if libvirt
    /// stored something else.
    fn save_gpu_xml(
        conn: &Connect,
        original: &str,
        edited: &str,
        expected: &[veyron_core::ids::PciAddress],
    ) -> Result<()> {
        let domain = conn
            .define_domain_xml_flags(edited, sys::VIR_DOMAIN_DEFINE_VALIDATE)
            .map_err(|err| map_virt_error(err, "save the GPU assignment"))?;
        let Err(error) =
            inactive_xml(&domain).and_then(|xml| crate::gpu_xml::verify(&xml, expected))
        else {
            return Ok(());
        };
        Err(
            match conn.define_domain_xml_flags(original, sys::VIR_DOMAIN_DEFINE_VALIDATE) {
                Ok(_) => error,
                Err(undo) => Error::Hypervisor(format!(
                    "{error}; the previous definition could not be restored: {undo}"
                )),
            },
        )
    }

    fn offline_gpu_domain(conn: &Connect, id: &VmId) -> Result<(Domain, String)> {
        let domain = Self::lookup(conn, id)?;
        if Self::domain_state(&domain)? != VmPowerState::ShutOff {
            return Err(Error::InvalidState(
                "a GPU can be assigned or removed only while the virtual machine is powered off"
                    .into(),
            ));
        }
        let xml = inactive_xml(&domain)?;
        Ok((domain, xml))
    }

    fn define_existing_disk(
        &self,
        conn: &Connect,
        request: &VmCreateRequest,
        disk_path: &str,
    ) -> Result<VmSummary> {
        if request
            .config
            .disks
            .iter()
            .any(|disk| disk.controller == veyron_core::vm::config::StorageControllerKind::Nvme)
        {
            crate::nvme::require_emulated_nvme_support(conn)?;
        }
        if if_absent(|| conn.lookup_domain_by_name(request.config.name.trim())).is_ok() {
            return Err(Error::AlreadyExists(format!(
                "virtual machine {} already exists",
                request.config.name
            )));
        }

        if request.config.tpm && !host_hardware_capabilities().tpm_emulator_supported {
            return Err(Error::InvalidConfig(
                "a virtual TPM needs swtpm on this computer. Install the package swtpm".into(),
            ));
        }
        let firmware = resolve_firmware(request.config.firmware)?;
        let nvram_path = firmware.as_ref().map(|_| nvram_path_for(disk_path));
        if let Some(path) = nvram_path.as_deref() {
            if std::path::Path::new(path).exists() {
                return Err(Error::AlreadyExists(format!(
                    "firmware variable file {path} already exists"
                )));
            }
        }
        if let Some(iso) = request.iso_path.as_deref() {
            if !std::path::Path::new(iso).is_file() {
                return Err(Error::InvalidConfig(format!(
                    "installation media was not found: {iso}"
                )));
            }
        }

        let uri = conn.uri().unwrap_or_else(|_| "qemu:///session".into());
        let xml = render_domain_xml(
            &request.config,
            firmware.as_ref(),
            nvram_path.as_deref(),
            disk_path,
            request.disk.format,
            crate::domain_xml::OpticalMedia {
                installation: request.iso_path.as_deref(),
                drivers: request.driver_iso_path.as_deref(),
            },
            uri.contains("session"),
        );
        // Deleted again if the machine cannot be defined.
        let contents = firmware
            .as_ref()
            .map(crate::secure_boot::new_variables)
            .transpose()?
            .flatten();
        let variables = match (&contents, nvram_path.as_deref()) {
            (Some(contents), Some(path)) => {
                Some(crate::secure_boot::place(conn, &xml, path, contents)?)
            }
            _ => None,
        };
        let domain = conn
            .define_domain_xml_flags(&xml, sys::VIR_DOMAIN_DEFINE_VALIDATE)
            .or_else(|_| conn.define_domain_xml(&xml))
            .map_err(|err| map_virt_error(err, "define virtual machine"))?;
        if let Some(variables) = variables {
            variables.keep();
        }
        if domain.is_active().unwrap_or(false) {
            return Err(Error::Hypervisor(
                "new virtual machine was defined in an active state".into(),
            ));
        }
        Self::summary_from_domain(&domain)
    }
}

fn volume_name_for(vm_name: &str, format: veyron_core::vm::config::DiskFormat) -> String {
    match format {
        veyron_core::vm::config::DiskFormat::Raw => format!("{vm_name}.img"),
        _ => format!("{vm_name}.qcow2"),
    }
}

fn nvram_path_for(disk_path: &str) -> String {
    let path = std::path::Path::new(disk_path);
    let stem = path
        .file_stem()
        .and_then(|value| value.to_str())
        .unwrap_or("guest");
    path.with_file_name(format!("{stem}_VARS.fd"))
        .display()
        .to_string()
}

fn removal_preview(conn: &Connect, id: &VmId) -> Result<veyron_core::vm::VmRemovalPreview> {
    let domain = LibvirtHypervisor::lookup(conn, id)?;
    let name = domain
        .name()
        .map_err(|err| map_virt_error(err, "read virtual machine name"))?;
    let uuid = domain
        .uuid_string()
        .map_err(|err| map_virt_error(err, "read virtual machine UUID"))?;
    let state = LibvirtHypervisor::domain_state(&domain)?;
    let has_saved_state = domain
        .has_managed_save(0)
        .map_err(|err| map_virt_error(err, "inspect saved virtual machine state"))?;
    let snapshots = domain
        .list_all_snapshots(0)
        .map_err(|err| map_virt_error(err, "inspect virtual machine snapshots"))?;
    let storage = LibvirtHypervisor::storage_inventory(conn, id)?;
    let mut paths = Vec::new();
    for disk in storage.disks {
        let mut entry = veyron_core::vm::VmStorageRemovalPath {
            path: disk.path.clone(),
            deletable: false,
            reason: String::new(),
        };
        if state != VmPowerState::ShutOff {
            entry.reason = "VM must be powered off".into();
        } else if !snapshots.is_empty() {
            entry.reason = "disk has snapshot dependencies; storage is preserved".into();
        } else {
            match conn.lookup_storage_vol_by_path(&disk.path) {
                Ok(volume) if !crate::storage::volume_owned_by(&volume, &uuid) => {
                    entry.reason =
                        "external or ownership is unverified; storage is preserved".into();
                }
                Ok(_) => {
                    let owners = volume_domain_owners(conn, &disk.path)?;
                    if owners.len() != 1 || owners[0].0 != name {
                        entry.reason = "storage is shared or usage could not be isolated".into();
                    } else if owners[0].1 {
                        entry.reason = "storage is in use by an active VM".into();
                    } else {
                        entry.deletable = true;
                        entry.reason = "Veyron-owned disk volume; not shared".into();
                    }
                }
                Err(_) => {
                    entry.reason =
                        "external or ownership is unverified; storage is preserved".into();
                }
            }
        }
        paths.push(entry);
    }
    Ok(veyron_core::vm::VmRemovalPreview {
        id: id.clone(),
        name,
        state,
        has_saved_state,
        storage: paths,
    })
}

fn delete_removal_storage_paths(
    vm_name: &str,
    paths: &[String],
    mut delete: impl FnMut(&str) -> Result<()>,
) -> Result<()> {
    let mut deleted = Vec::new();
    for path in paths {
        if let Err(error) = delete(path) {
            return Err(Error::PartialVmRemoval(format!(
                "{vm_name} was unregistered; cleanup stopped at {path}: {error}. Already deleted: {}. Remaining storage was preserved.",
                if deleted.is_empty() {
                    "none".to_string()
                } else {
                    deleted.join(", ")
                }
            )));
        }
        deleted.push(path.clone());
    }
    Ok(())
}

fn snapshot(error: &Error) -> ErrorSnapshot {
    ErrorSnapshot {
        unavailable: matches!(error, Error::PermissionDenied(_)),
        reason: error.to_string(),
    }
}

/// Wait for exclusive use of the session daemon in tests.
#[cfg(test)]
pub(crate) fn session_test_turn() -> std::sync::MutexGuard<'static, ()> {
    static TURN: Mutex<()> = Mutex::new(());
    TURN.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use veyron_core::ids::VmId;

    /// A connected backend. Session tests define and remove domains that the
    /// others would see while scanning the inventory, so they run one at a time.
    struct Live {
        backend: LibvirtHypervisor,
        _turn: Option<std::sync::MutexGuard<'static, ()>>,
    }

    impl std::ops::Deref for Live {
        type Target = LibvirtHypervisor;

        fn deref(&self) -> &LibvirtHypervisor {
            &self.backend
        }
    }

    /// Tests that write to the system libvirt, which holds the real machines
    /// of the developer, run only when they are asked for.
    fn system_changes_allowed() -> bool {
        std::env::var("VEYRON_TEST_SYSTEM_LIBVIRT").ok().as_deref() == Some("1")
    }

    fn skip_integration() -> bool {
        std::env::var("VEYRON_SKIP_LIBVIRT").ok().as_deref() == Some("1")
    }

    /// Every integration test starts here, or with `skip_integration`. Their
    /// names begin with the connection: `session_` tests create disposable
    /// guests, and `system_` tests leave existing guests alone.
    fn live(uri: &str) -> Option<Live> {
        if skip_integration() {
            return None;
        }
        let turn = (uri == "qemu:///session").then(session_test_turn);
        let backend = LibvirtHypervisor::new();
        backend.connect(uri).ok()?;
        Some(Live {
            backend,
            _turn: turn,
        })
    }

    #[test]
    fn lifecycle_and_removal_operations_require_a_connection() {
        let backend = LibvirtHypervisor::new();
        let id = VmId::new("00000000-0000-0000-0000-000000000000");
        assert!(matches!(
            backend.start_vm(&id),
            Err(Error::BackendNotReady { .. })
        ));
        assert!(matches!(
            backend.pause_vm(&id),
            Err(Error::BackendNotReady { .. })
        ));
        assert!(matches!(
            backend.undefine_vm(&veyron_core::vm::RemoveVmRequest {
                vm_id: id.clone(),
                delete_storage_paths: Vec::new(),
                confirmed: true,
            }),
            Err(Error::BackendNotReady { .. })
        ));
        assert!(matches!(
            backend.create_vm(&veyron_core::vm::VmCreateRequest {
                config: VmConfig::new(id.clone(), "x"),
                disk: veyron_core::vm::DiskCreateSpec::default(),
                iso_path: None,
                driver_iso_path: None,
                accept_missing_drivers: false,
                confirmed: true,
            }),
            Err(Error::BackendNotReady { .. })
        ));
    }

    #[test]
    fn invalid_uri_reports_connection_failure() {
        let backend = LibvirtHypervisor::new();
        let err = backend
            .connect("qemu+unix:///tmp/veyron-missing-libvirt/system")
            .expect_err("missing libvirt socket should fail");
        assert!(
            matches!(
                err,
                Error::ConnectionFailed(_) | Error::Hypervisor(_) | Error::PermissionDenied(_)
            ),
            "unexpected error: {err}"
        );
        assert!(matches!(
            backend.readiness(),
            BackendReadiness::NotConnected { .. } | BackendReadiness::Unavailable { .. }
        ));
        assert!(backend.list_vms().is_err());
    }

    #[test]
    fn removal_cleanup_reports_partial_failure_and_preserves_unprocessed_paths() {
        let mut attempted = Vec::new();
        let error = delete_removal_storage_paths(
            "guest",
            &["/disk-a".into(), "/disk-b".into(), "/disk-c".into()],
            |path| {
                attempted.push(path.to_string());
                if path == "/disk-b" {
                    Err(Error::Hypervisor("simulated delete failure".into()))
                } else {
                    Ok(())
                }
            },
        )
        .expect_err("second deletion should fail");
        assert!(matches!(error, Error::PartialVmRemoval(_)));
        let message = error.to_string();
        assert!(message.contains("unregistered"));
        assert!(message.contains("/disk-a"));
        assert!(message.contains("/disk-b"));
        assert!(message.contains("Remaining storage was preserved"));
        assert_eq!(attempted, ["/disk-a", "/disk-b"]);
    }

    #[test]
    fn session_uri_lists_registered_domains() {
        let Some(backend) = live("qemu:///session") else {
            return;
        };
        assert_eq!(backend.uri().as_deref(), Some("qemu:///session"));
        assert!(matches!(backend.readiness(), BackendReadiness::Ready));
        let vms = backend.list_vms().expect("session inventory");
        eprintln!("qemu:///session inventory: {} VM(s)", vms.len());
        for vm in vms {
            eprintln!("  {} {} {:?}", vm.name, vm.id, vm.state);
            assert!(!vm.name.is_empty());
            assert!(!vm.id.as_str().is_empty());
            let details = backend.get_details(&vm.id).expect("session details");
            assert_eq!(details.name, vm.name);
            assert_eq!(details.state, vm.state);
        }
    }

    #[test]
    fn system_uri_lists_registered_domains() {
        let Some(backend) = live("qemu:///system") else {
            return;
        };
        assert_eq!(backend.uri().as_deref(), Some("qemu:///system"));
        assert!(matches!(backend.readiness(), BackendReadiness::Ready));
        let vms = backend.list_vms().expect("system inventory");
        eprintln!("qemu:///system inventory: {} VM(s)", vms.len());
        for vm in &vms {
            let details = backend.get_details(&vm.id).expect("system details");
            eprintln!(
                "  {} {} {:?} mem={}MiB vcpu={} fw={}",
                vm.name, vm.id, vm.state, details.memory_mib, details.vcpus, details.firmware
            );
            assert!(!vm.name.is_empty());
            assert_eq!(details.id, vm.id);
            assert!(!details.firmware.is_empty());
            let state = backend.power_state(&vm.id).expect("system power state");
            assert_eq!(state, vm.state);
        }
    }

    #[test]
    fn session_to_system_switch_reloads_connection() {
        let Some(backend) = live("qemu:///session") else {
            return;
        };
        if backend.connect("qemu:///system").is_err() {
            return;
        }
        assert_eq!(backend.uri().as_deref(), Some("qemu:///system"));
        backend.list_vms().expect("inventory after switch");
        backend.disconnect();
        assert!(backend.uri().is_none());
        assert!(backend.list_vms().is_err());
    }

    #[test]
    fn session_create_defines_powered_off_vm_and_refuses_overwrite() {
        let Some(backend) = live("qemu:///session") else {
            return;
        };
        let name = format!("veyron-phase5-{}", std::process::id());
        let mut request = veyron_core::vm::VmCreateRequest::new(VmConfig::new(
            veyron_core::ids::VmId::new(format!(
                "aaaaaaaa-bbbb-cccc-dddd-{:012x}",
                std::process::id()
            )),
            name.clone(),
        ));
        request.confirmed = true;
        request.disk.size_gib = 1;
        request.config.firmware = veyron_core::vm::config::FirmwareKind::Uefi;
        request.config.networks = vec![veyron_core::vm::config::NetworkConfig {
            attachment: veyron_core::vm::config::NetworkAttachment::Nat,
            model: veyron_core::vm::config::NetworkModel::Virtio,
            bridge: None,
            mac_address: None,
        }];

        let outcome = backend.create_vm(&request).expect("create session VM");
        let _cleanup = CleanupOnPanic::new(&name, &outcome.disk_path);
        assert_eq!(outcome.summary.name, name);
        assert_eq!(
            outcome.summary.state,
            veyron_core::vm::VmPowerState::ShutOff
        );
        assert!(std::path::Path::new(&outcome.disk_path).is_file());

        let duplicate = backend.create_vm(&request).expect_err("duplicate create");
        assert!(matches!(duplicate, Error::AlreadyExists(_)));

        cleanup_created_vm("qemu:///session", &name, &outcome.disk_path);
        assert!(backend.list_vms().unwrap().iter().all(|vm| vm.name != name));
    }

    #[test]
    fn session_vm_removal_preserves_storage_by_default_and_deletes_only_selected_owned_storage() {
        let Some(backend) = live("qemu:///session") else {
            return;
        };
        for (tag, delete_storage) in [("preserve", false), ("delete", true)] {
            let unrelated_before = backend
                .list_vms()
                .expect("read baseline inventory")
                .into_iter()
                .map(|vm| vm.id)
                .collect::<Vec<_>>();
            let name = format!("veyron-phase12-{tag}-{}", std::process::id());
            let id = VmId::new(format!(
                "12121212-1212-1212-1212-{:012x}",
                std::process::id() * 2 + u32::from(delete_storage)
            ));
            let mut request =
                veyron_core::vm::VmCreateRequest::new(VmConfig::new(id.clone(), name.clone()));
            request.confirmed = true;
            request.disk.size_gib = 1;
            request.config.firmware = if delete_storage {
                veyron_core::vm::config::FirmwareKind::Bios
            } else {
                veyron_core::vm::config::FirmwareKind::Uefi
            };
            request.config.memory.size_mib = 512;
            let outcome = backend
                .create_vm(&request)
                .expect("create disposable session VM");
            let _cleanup = CleanupOnPanic::new(&name, &outcome.disk_path);
            let nvram_path = (!delete_storage).then(|| nvram_path_for(&outcome.disk_path));
            if let Some(nvram_path) = nvram_path.as_deref() {
                let files = resolve_firmware(veyron_core::vm::config::FirmwareKind::Uefi)
                    .expect("resolve UEFI firmware")
                    .expect("UEFI firmware is installed");
                std::fs::copy(&files.vars_template, nvram_path)
                    .expect("create disposable NVRAM file");
            }
            let preview = backend.vm_removal_preview(&id).expect("removal preview");
            assert_eq!(preview.storage.len(), 1);
            let disk = &preview.storage[0];
            assert!(
                disk.deletable,
                "created disk should be marked safe: {}",
                disk.reason
            );
            let selected = if delete_storage {
                vec![disk.path.clone()]
            } else {
                Vec::new()
            };
            backend
                .undefine_vm(&veyron_core::vm::RemoveVmRequest {
                    vm_id: id.clone(),
                    delete_storage_paths: selected,
                    confirmed: true,
                })
                .expect("remove disposable VM");
            let after = backend.list_vms().expect("inventory after removal");
            assert!(after.iter().all(|vm| vm.id != id));
            assert!(
                unrelated_before
                    .iter()
                    .all(|unrelated_id| after.iter().any(|vm| &vm.id == unrelated_id)),
                "removal must preserve unrelated VM definitions"
            );
            let volume_exists = Connect::open(Some("qemu:///session"))
                .and_then(|conn| conn.lookup_storage_vol_by_path(&outcome.disk_path))
                .is_ok();
            assert_eq!(volume_exists, !delete_storage);
            if let Some(nvram_path) = nvram_path {
                assert!(
                    std::path::Path::new(&nvram_path).exists(),
                    "VM removal must preserve firmware NVRAM"
                );
                let _ = std::fs::remove_file(nvram_path);
            }
            if !delete_storage {
                // The test owns this disposable volume after proving default removal preserves it.
                if let Ok(conn) = Connect::open(Some("qemu:///session")) {
                    if let Ok(volume) = conn.lookup_storage_vol_by_path(&outcome.disk_path) {
                        let _ = volume.delete(0);
                    }
                }
            }
        }
    }

    #[test]
    fn session_saved_state_discard_is_verified_and_domain_remains_registered() {
        let Some(backend) = live("qemu:///session") else {
            return;
        };
        let name = format!("veyron-phase12-saved-{}", std::process::id());
        let id = VmId::new(format!(
            "abababab-cdcd-efef-1212-{:012x}",
            std::process::id()
        ));
        let mut request =
            veyron_core::vm::VmCreateRequest::new(VmConfig::new(id.clone(), name.clone()));
        request.confirmed = true;
        request.disk.size_gib = 1;
        request.config.firmware = veyron_core::vm::config::FirmwareKind::Bios;
        request.config.memory.size_mib = 512;
        let outcome = backend
            .create_vm(&request)
            .expect("create disposable saved-state VM");
        let _cleanup = CleanupOnPanic::new(&name, &outcome.disk_path);
        backend.start_vm(&id).expect("start disposable VM");
        let conn = Connect::open(Some("qemu:///session")).expect("open session connection");
        let domain = conn
            .lookup_domain_by_uuid_string(id.as_str())
            .expect("lookup VM");
        if let Err(error) = domain.managed_save(0) {
            eprintln!("session libvirt managed-save unsupported here: {error}");
            cleanup_created_vm("qemu:///session", &name, &outcome.disk_path);
            return;
        }
        assert_eq!(backend.power_state(&id).unwrap(), VmPowerState::Saved);
        assert!(matches!(
            backend.discard_saved_state(&veyron_core::vm::DiscardSavedStateRequest {
                vm_id: id.clone(),
                confirmed: false,
            }),
            Err(Error::SavedStateDiscardConfirmationRequired)
        ));
        backend
            .discard_saved_state(&veyron_core::vm::DiscardSavedStateRequest {
                vm_id: id.clone(),
                confirmed: true,
            })
            .expect("discard managed save");
        assert_eq!(backend.power_state(&id).unwrap(), VmPowerState::ShutOff);
        assert!(!domain.has_managed_save(0).unwrap());
        assert!(backend.list_vms().unwrap().iter().any(|vm| vm.id == id));
        cleanup_created_vm("qemu:///session", &name, &outcome.disk_path);
    }

    #[test]
    fn session_live_virtio_disk_hotplug_updates_live_and_persistent_xml() {
        let Some(backend) = live("qemu:///session") else {
            return;
        };
        let suffix = std::process::id();
        let name = format!("veyron-phase14-disk-{suffix}");
        let id = VmId::new(format!("14141414-1414-1414-1414-{suffix:012x}"));
        let mut create =
            veyron_core::vm::VmCreateRequest::new(VmConfig::new(id.clone(), name.clone()));
        create.confirmed = true;
        create.disk.size_gib = 1;
        create.config.firmware = veyron_core::vm::config::FirmwareKind::Bios;
        create.config.chipset = veyron_core::vm::config::Chipset::I440fx;
        create.config.memory.size_mib = 512;
        let outcome = backend
            .create_vm(&create)
            .expect("create disposable i440fx guest");
        if let Err(error) = backend.start_vm(&id) {
            cleanup_created_vm("qemu:///session", &name, &outcome.disk_path);
            panic!("start disposable guest: {error}");
        }
        let disk_path = std::env::temp_dir().join(format!("veyron-phase14-{}.qcow2", suffix));
        let image = std::process::Command::new("qemu-img")
            .args(["create", "-f", "qcow2"])
            .arg(&disk_path)
            .arg("1M")
            .output()
            .expect("create live disk fixture");
        assert!(image.status.success());
        let attached = match backend.attach_disk(&AttachDiskRequest {
            vm_id: id.clone(),
            path: disk_path.to_string_lossy().into_owned(),
            format: veyron_core::vm::config::DiskFormat::Qcow2,
            bus: veyron_core::vm::config::StorageControllerKind::Virtio,
            create: None,
        }) {
            Ok(inventory) => inventory,
            Err(error) => {
                let _ = backend.force_stop_vm(&id);
                cleanup_created_vm("qemu:///session", &name, &outcome.disk_path);
                let _ = std::fs::remove_file(&disk_path);
                panic!("live attach supported VirtIO disk: {error}");
            }
        };
        let disk = attached
            .disks
            .iter()
            .find(|disk| disk.path == disk_path.to_string_lossy())
            .expect("attached disk inventory");
        let active = Connect::open(Some("qemu:///session"))
            .unwrap()
            .lookup_domain_by_name(&name)
            .unwrap()
            .xml_desc(0)
            .unwrap();
        let inactive = backend.read_domain_xml(&id).unwrap();
        assert!(device_fragment(&active, "disk", &disk.target).is_ok());
        assert!(device_fragment(&inactive, "disk", &disk.target).is_ok());
        let create_while_running = backend
            .attach_disk(&AttachDiskRequest {
                vm_id: id.clone(),
                path: String::new(),
                format: veyron_core::vm::config::DiskFormat::Qcow2,
                bus: veyron_core::vm::config::StorageControllerKind::Virtio,
                create: Some(CreateVolumeRequest {
                    pool: "veyron".into(),
                    name: format!("phase14-live-should-not-create-{suffix}"),
                    format: veyron_core::vm::config::DiskFormat::Qcow2,
                    size_gib: 1,
                    confirmed: true,
                }),
            })
            .expect_err("creating new storage while running is refused");
        assert!(matches!(create_while_running, Error::InvalidState(_)));
        let host_device = backend
            .attach_disk(&AttachDiskRequest {
                vm_id: id.clone(),
                path: "/dev/null".into(),
                format: veyron_core::vm::config::DiskFormat::Raw,
                bus: veyron_core::vm::config::StorageControllerKind::Virtio,
                create: None,
            })
            .expect_err("host devices are never eligible live disks");
        assert!(matches!(host_device, Error::InvalidConfig(_)));
        let unsupported_live_remove = backend
            .detach_disk(&veyron_core::storage::DetachDiskRequest {
                vm_id: id.clone(),
                target: disk.target.clone(),
                confirmed: true,
            })
            .expect_err("libvirt reported successful detach without removing the running disk");
        assert!(matches!(unsupported_live_remove, Error::InvalidState(_)));
        backend
            .force_stop_vm(&id)
            .expect("stop before offline detach");
        let detached = backend
            .detach_disk(&veyron_core::storage::DetachDiskRequest {
                vm_id: id.clone(),
                target: disk.target.clone(),
                confirmed: true,
            })
            .expect("detach disk while powered off");
        assert!(detached
            .disks
            .iter()
            .all(|item| item.path != disk_path.to_string_lossy()));
        assert!(disk_path.exists(), "detaching must preserve storage");
        assert_eq!(backend.power_state(&id).unwrap(), VmPowerState::ShutOff);
        cleanup_created_vm("qemu:///session", &name, &outcome.disk_path);
        let _ = std::fs::remove_file(disk_path);
    }

    /// Removes a disposable guest and its disk even when a test fails.
    struct DisposableVm {
        name: String,
        disk_path: String,
    }

    impl Drop for DisposableVm {
        fn drop(&mut self) {
            cleanup_created_vm("qemu:///session", &self.name, &self.disk_path);
        }
    }

    /// Create a small BIOS guest whose SPICE console requires `password`.
    fn disposable_spice_vm(
        backend: &LibvirtHypervisor,
        label: &str,
        id: &VmId,
        chipset: veyron_core::vm::config::Chipset,
        password: &str,
    ) -> DisposableVm {
        let name = format!("veyron-{label}-{}", std::process::id());
        let mut request =
            veyron_core::vm::VmCreateRequest::new(VmConfig::new(id.clone(), name.clone()));
        request.confirmed = true;
        request.disk.size_gib = 1;
        request.config.firmware = veyron_core::vm::config::FirmwareKind::Bios;
        request.config.chipset = chipset;
        request.config.memory.size_mib = 256;
        request.config.display = veyron_core::vm::config::DisplayChannel::Spice;
        let outcome = backend.create_vm(&request).expect("create disposable VM");
        let vm = DisposableVm {
            name,
            disk_path: outcome.disk_path,
        };
        let conn = Connect::open(Some("qemu:///session")).unwrap();
        let domain = conn.lookup_domain_by_name(&vm.name).unwrap();
        let xml = domain.xml_desc(sys::VIR_DOMAIN_XML_INACTIVE).unwrap();
        let protected = xml.replacen(
            "<graphics type='spice'",
            &format!("<graphics type='spice' passwd='{password}'"),
            1,
        );
        assert_ne!(xml, protected);
        conn.define_domain_xml(&protected).unwrap();
        vm
    }

    fn saved_console_password(name: &str) -> Option<String> {
        let xml = Connect::open(Some("qemu:///session"))
            .unwrap()
            .lookup_domain_by_name(name)
            .unwrap()
            .xml_desc(REDEFINE_XML_FLAGS)
            .unwrap();
        let rest = xml.split("passwd='").nth(1)?;
        Some(rest.split('\'').next()?.to_string())
    }

    #[test]
    fn session_live_nic_attach_is_verified_and_failed_attach_is_compensated() {
        use veyron_core::vm::config::{Chipset, NetworkAttachment, NetworkModel};

        let Some(backend) = live("qemu:///session") else {
            return;
        };
        let id = VmId::new(format!(
            "14141414-1414-1414-1515-{:012x}",
            std::process::id()
        ));
        let vm = disposable_spice_vm(&backend, "phase14-nic", &id, Chipset::Q35, "nic-probe");
        let request = |mac: &str| AttachNicRequest {
            vm_id: id.clone(),
            attachment: NetworkAttachment::Isolated,
            source: String::new(),
            model: NetworkModel::Virtio,
            mac_address: mac.into(),
            live: true,
            confirmed: true,
        };
        assert!(matches!(
            backend.attach_nic(&request("")),
            Err(Error::InvalidState(_))
        ));
        backend.start_vm(&id).expect("start disposable Q35 guest");
        let before = backend.vm_nics(&id).unwrap().interfaces.len();

        let mac = "52:54:00:ab:cd:e1";
        let inventory = backend
            .attach_nic(&request(&mac.to_ascii_uppercase()))
            .expect("attach a user-mode VirtIO NIC live");
        assert_eq!(inventory.interfaces.len(), before + 1);
        let conn = Connect::open(Some("qemu:///session")).unwrap();
        let domain = conn.lookup_domain_by_name(&vm.name).unwrap();
        assert_eq!(
            NicPresence::read(&domain, mac).unwrap(),
            NicPresence::EVERYWHERE
        );
        let duplicate = backend
            .attach_nic(&request(mac))
            .expect_err("a MAC address already in use");
        assert!(matches!(duplicate, Error::AlreadyExists(_)));

        // Fill the remaining hotplug ports. The next request must be refused
        // before the saved definition is touched.
        let refused = (0..16)
            .find_map(|index| {
                backend
                    .attach_nic(&request(&format!("52:54:00:ab:ce:{index:02x}")))
                    .err()
            })
            .expect("hotplug ports are finite");
        assert!(
            matches!(&refused, Error::InvalidState(reason) if reason.contains("hotplug port")),
            "{refused}"
        );

        // Skip the preflight so QEMU really rejects the device after the saved
        // definition was updated, which exercises the compensation path.
        let before = backend.vm_nics(&id).unwrap();
        let config = domain.xml_desc(REDEFINE_XML_FLAGS).unwrap();
        let failed_mac = "52:54:00:ab:cf:01";
        let failure = hotplug_isolated_nic(&conn, &domain, &config, failed_mac, true)
            .expect_err("no port is left")
            .to_string();
        assert!(
            failure.contains("absent from the running guest and the saved definition"),
            "{failure}"
        );
        assert_eq!(backend.vm_nics(&id).unwrap(), before);
        assert_eq!(
            NicPresence::read(&domain, failed_mac).unwrap(),
            NicPresence {
                live_xml: false,
                qemu: false,
                persistent_xml: false
            }
        );
        assert_eq!(
            saved_console_password(&vm.name).as_deref(),
            Some("nic-probe")
        );

        let index = inventory
            .interfaces
            .iter()
            .find(|nic| nic.mac_address == mac)
            .unwrap()
            .index;
        let detach = veyron_core::network::DetachNicRequest {
            vm_id: id.clone(),
            index,
            confirmed: true,
        };
        assert!(matches!(
            backend.detach_nic(&detach),
            Err(Error::InvalidState(_))
        ));
        assert_eq!(
            NicPresence::read(&domain, mac).unwrap(),
            NicPresence::EVERYWHERE
        );
        backend.force_stop_vm(&id).unwrap();
        let remaining = backend.detach_nic(&detach).expect("detach while off");
        assert!(remaining
            .interfaces
            .iter()
            .all(|nic| nic.mac_address != mac));
        assert_eq!(
            saved_console_password(&vm.name).as_deref(),
            Some("nic-probe"),
            "offline edits must keep the console password"
        );
    }

    #[test]
    fn free_hotplug_ports_ignore_occupied_and_non_hotplug_controllers() {
        let xml = "<devices><disk><address type='drive' bus='0'/></disk>\
            <interface><address type='pci' domain='0x0000' bus='0x01' slot='0x00'/></interface>\
            <controller type='pci' index='0' model='pcie-root'/>\
            <controller type='pci' index='1' model='pcie-root-port'>\
            <address type='pci' bus='0x00' slot='0x02'/></controller>\
            <controller type='pci' index='16' model='pcie-root-port'/></devices>";
        assert_eq!(free_hotplug_ports(xml), 1);
        assert_eq!(free_hotplug_ports(&xml.replace("0x01", "0x10")), 1);
        assert_eq!(free_hotplug_ports("<devices/>"), 0);
    }

    /// Minimal driver for a root shell on a guest serial port.
    struct GuestShell {
        port: std::fs::File,
        log: String,
    }

    impl GuestShell {
        fn open(live_xml: &str) -> Self {
            use std::os::unix::fs::OpenOptionsExt;

            let serial = live_xml.split("<serial type='pty'>").nth(1).unwrap();
            let path = serial.split("<source path='").nth(1).unwrap();
            let path = path.split('\'').next().unwrap();
            let port = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .custom_flags(0o4000 | 0o400) // O_NONBLOCK | O_NOCTTY
                .open(path)
                .expect("open guest serial port");
            Self {
                port,
                log: String::new(),
            }
        }

        fn wait_for(&mut self, text: &str, seconds: u64) -> String {
            use std::io::Read;

            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(seconds);
            let mut buffer = [0u8; 4096];
            loop {
                if let Some(end) = self.log.find(text) {
                    let rest = self.log.split_off(end + text.len());
                    return std::mem::replace(&mut self.log, rest);
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "guest did not print {text:?}; output: {}",
                    self.log
                );
                match self.port.read(&mut buffer) {
                    Ok(count) if count > 0 => {
                        self.log
                            .push_str(&String::from_utf8_lossy(&buffer[..count]));
                    }
                    _ => std::thread::sleep(std::time::Duration::from_millis(50)),
                }
            }
        }

        fn send(&mut self, line: &str) {
            use std::io::Write;

            self.port.write_all(line.as_bytes()).unwrap();
            self.port.write_all(b"\n").unwrap();
        }

        /// Run a command and return its output. Panics when it fails.
        fn run(&mut self, command: &str, seconds: u64) -> String {
            // The echoed command line must not contain the finished marker.
            self.send(&format!("{command}; echo \"DO\"\"NE=$?\""));
            let output = self.wait_for("DONE=", seconds);
            let status = self.wait_for("\n", 5);
            println!("guest$ {command}\n{output}{status}");
            assert_eq!(status.trim(), "0", "{command}: {output}");
            output
        }
    }

    /// Guest-level checks need an OS. Boots an Alpine "virt" ISO, which has a
    /// serial console and a password-less root login. Needs outbound network
    /// access from the guest to install the agents.
    ///
    /// VEYRON_TEST_GUEST_ISO=/path/alpine-virt.iso cargo test -p veyron-virt -- \
    ///     --ignored --nocapture session_guest_os
    #[test]
    #[ignore = "boots a real guest; set VEYRON_TEST_GUEST_ISO"]
    fn session_guest_os_uses_shared_folder_live_nic_and_agents() {
        use veyron_core::guest::{
            AgentHealth, SharedFolderAccess, SharedFolderMapping, SharedFolderTransport,
        };
        use veyron_core::vm::config::{NetworkAttachment, NetworkConfig, NetworkModel};

        let iso = std::env::var("VEYRON_TEST_GUEST_ISO").expect("VEYRON_TEST_GUEST_ISO");
        let backend = live("qemu:///session").expect("session libvirt");
        let suffix = std::process::id();
        let id = VmId::new(format!("15151515-1515-1515-1616-{suffix:012x}"));
        let name = format!("veyron-phase15-guest-{suffix}");
        let shared = std::env::temp_dir().join(&name);
        std::fs::create_dir_all(shared.join("rw")).unwrap();
        std::fs::create_dir_all(shared.join("ro")).unwrap();
        std::fs::write(shared.join("rw/host.txt"), "from-host\n").unwrap();
        std::fs::write(shared.join("ro/host.txt"), "read-only-host\n").unwrap();

        let mut create =
            veyron_core::vm::VmCreateRequest::new(VmConfig::new(id.clone(), name.clone()));
        create.confirmed = true;
        create.disk.size_gib = 1;
        create.iso_path = Some(iso);
        create.config.firmware = veyron_core::vm::config::FirmwareKind::Bios;
        create.config.memory.size_mib = 2048;
        create.config.networks = vec![NetworkConfig {
            attachment: NetworkAttachment::Nat,
            model: NetworkModel::Virtio,
            bridge: None,
            mac_address: None,
        }];
        let outcome = backend.create_vm(&create).expect("create guest");
        let _vm = DisposableVm {
            name: name.clone(),
            disk_path: outcome.disk_path,
        };
        let original = backend.get_settings(&id).unwrap();
        let mut edited = original.clone();
        edited.advanced.serial_ports = 1;
        edited.guest_integration.guest_agent_channel = true;
        edited.guest_integration.spice_agent_channel = true;
        for (tag, access) in [
            ("rw", SharedFolderAccess::ReadWrite),
            ("ro", SharedFolderAccess::ReadOnly),
        ] {
            edited
                .guest_integration
                .shared_folders
                .push(SharedFolderMapping {
                    id: tag.into(),
                    host_path: shared.join(tag).display().to_string(),
                    mount_tag: tag.into(),
                    access,
                    transport: SharedFolderTransport::VirtioFs,
                    enabled: true,
                });
        }
        backend
            .update_settings(&veyron_core::vm::VmSettingsUpdate {
                original,
                edited,
                confirmed: true,
            })
            .expect("configure guest integration");
        let conn = Connect::open(Some("qemu:///session")).unwrap();
        let domain = conn.lookup_domain_by_name(&name).unwrap();
        // Shared folders and agent channels occupy the default hotplug ports.
        let config = domain.xml_desc(REDEFINE_XML_FLAGS).unwrap();
        conn.define_domain_xml(&config.replacen(
            "</devices>",
            "<controller type='pci' model='pcie-root-port'/></devices>",
            1,
        ))
        .expect("add a spare hotplug port");
        backend.start_vm(&id).expect("start guest with VirtIO-FS");
        let mut shell = GuestShell::open(&domain.xml_desc(0).unwrap());
        shell.wait_for("localhost login:", 120);
        shell.send("root");
        shell.wait_for("localhost:~#", 20);

        // Without a running agent both channels must report that honestly.
        let idle = backend.guest_information(&id).unwrap();
        assert_ne!(idle.guest_agent.health, AgentHealth::Connected);
        assert_ne!(idle.spice_agent.health, AgentHealth::Connected);

        shell.run("modprobe virtiofs; mkdir -p /mnt/rw /mnt/ro", 10);
        shell.run(
            "mount -t virtiofs rw /mnt/rw && mount -t virtiofs ro /mnt/ro",
            10,
        );
        assert!(shell.run("cat /mnt/rw/host.txt", 5).contains("from-host"));
        assert!(shell
            .run("cat /mnt/ro/host.txt", 5)
            .contains("read-only-host"));
        shell.run("echo from-guest > /mnt/rw/guest.txt && sync", 5);
        assert_eq!(
            std::fs::read_to_string(shared.join("rw/guest.txt")).unwrap(),
            "from-guest\n"
        );
        shell.run("! touch /mnt/ro/guest.txt", 5);
        assert!(!shared.join("ro/guest.txt").exists());

        let mac = "52:54:00:ab:cd:e2";
        backend
            .attach_nic(&AttachNicRequest {
                vm_id: id.clone(),
                attachment: NetworkAttachment::Isolated,
                source: String::new(),
                model: NetworkModel::Virtio,
                mac_address: mac.into(),
                live: true,
                confirmed: true,
            })
            .expect("live NIC attach to a running OS");
        shell.run("sleep 2; cat /sys/class/net/eth1/address", 10);
        shell.run(&format!("grep -qi {mac} /sys/class/net/eth1/address"), 5);
        shell.run("ip link set eth1 up && udhcpc -i eth1 -q -n", 20);

        shell.run("ip link set eth0 up && udhcpc -i eth0 -q -n", 20);
        shell.run(
            "echo https://dl-cdn.alpinelinux.org/alpine/latest-stable/main > /etc/apk/repositories; echo https://dl-cdn.alpinelinux.org/alpine/latest-stable/community >> /etc/apk/repositories; apk add -q qemu-guest-agent",
            120,
        );
        // Alpine's live image has no udev rules for named VirtIO ports.
        shell.run("mkdir -p /dev/virtio-ports; for p in /sys/class/virtio-ports/*; do ln -sf /dev/${p##*/} /dev/virtio-ports/$(cat $p/name); done; ls /dev/virtio-ports", 10);
        shell.run(
            "qemu-ga -d -m virtio-serial -p /dev/virtio-ports/org.qemu.guest_agent.0",
            10,
        );
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
        let connected = loop {
            let info = backend.guest_information(&id).unwrap();
            if info.guest_agent.health == AgentHealth::Connected {
                break info;
            }
            assert!(std::time::Instant::now() < deadline, "{info:?}");
            std::thread::sleep(std::time::Duration::from_millis(500));
        };
        println!("{connected:#?}");
        assert!(connected.os.label().contains("Alpine"));
        assert_eq!(connected.hostname, "localhost");
        assert!(connected
            .addresses
            .iter()
            .any(|item| item.mac_address == mac));

        // Clipboard and resizing need the agent inside a desktop session.
        shell.run("modprobe uinput; modprobe virtio_gpu; ls /dev/dri", 10);
        shell.run(
            "apk add -q xorg-server xrandr xclip spice-vdagent mesa-dri-gallium xf86-input-libinput",
            240,
        );
        shell.run("mkdir -p /run/spice-vdagentd; (Xorg :0 vt7 >/tmp/x.log 2>&1 &); sleep 4; export DISPLAY=:0; xrandr | head -3", 20);
        shell.run("spice-vdagentd -d -x >/tmp/vd.log 2>&1 & sleep 1; spice-vdagent >/tmp/va.log 2>&1; sleep 1; cat /tmp/vd.log; pgrep vdagentd", 20);
        assert_eq!(
            backend.guest_information(&id).unwrap().spice_agent.health,
            AgentHealth::Connected
        );

        let endpoint = backend.console_endpoint(&id).unwrap();
        let mut console = crate::ConsoleSession::connect(&endpoint).unwrap();
        // Poll until `done` accepts the session, as the desktop client would.
        let poll_until =
            |console: &mut crate::ConsoleSession,
             what: &str,
             done: &mut dyn FnMut(&mut crate::ConsoleSession) -> bool| {
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
                while !done(console) {
                    assert!(std::time::Instant::now() < deadline, "timed out: {what}");
                    console.poll().expect("poll guest console");
                }
            };
        poll_until(
            &mut console,
            "agent announcement",
            &mut |console| matches!(console, crate::ConsoleSession::Spice(client) if client.guest_agent_ready()),
        );

        console
            .send_input(&veyron_core::vm::ConsoleInput::Clipboard(
                "host clipboard ✓".into(),
            ))
            .unwrap();
        shell.send("sleep 2; timeout 8 xclip -o -selection clipboard; echo \"DO\"\"NE=\"");
        let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::time::Instant::now() < until {
            console.poll().unwrap();
        }
        let pasted = shell.wait_for("DONE=", 15);
        println!("guest paste: {pasted}");
        assert!(pasted.contains("host clipboard ✓"));

        shell.send("printf guest-clipboard | xclip -i -selection clipboard");
        let mut copied = None;
        poll_until(&mut console, "guest clipboard", &mut |console| {
            copied = copied.take().or_else(|| console.take_clipboard());
            copied.is_some()
        });
        assert_eq!(copied.as_deref(), Some("guest-clipboard"));

        console.request_desktop_size(1152, 864).unwrap();
        // virtio-gpu offers the size as the preferred mode. A desktop
        // environment applies it; this bare X server has to be told.
        console.poll().unwrap();
        let modes = shell.run("sleep 1; xrandr", 10);
        assert!(modes.contains("1152x864"), "{modes}");
        shell.run("xrandr --output Virtual-1 --preferred", 10);
        poll_until(&mut console, "display resize", &mut |console| {
            (console.frame().width, console.frame().height) == (1152, 864)
        });
        drop(console);
        println!("{}", shell.run("xrandr | grep '*'", 10));

        // A running OS releases the device, so compensation can really undo an
        // attach that had already reached the guest.
        let live_xml = domain.xml_desc(0).unwrap();
        let nic = device_fragment(&live_xml, "interface", mac)
            .unwrap()
            .to_string();
        let restored =
            crate::nic_xml::detach_nic(&domain.xml_desc(REDEFINE_XML_FLAGS).unwrap(), 1).unwrap();
        let report = compensate_live_nic_attach(&conn, &domain, &restored, &nic, mac);
        assert_eq!(
            report,
            "the NIC is absent from the running guest and the saved definition"
        );
        shell.run("! test -e /sys/class/net/eth1", 5);

        let _ = std::fs::remove_dir_all(shared);
    }

    #[test]
    fn session_live_nic_attach_is_refused_on_unverified_chipsets() {
        use veyron_core::vm::config::{Chipset, NetworkAttachment, NetworkModel};

        let Some(backend) = live("qemu:///session") else {
            return;
        };
        let id = VmId::new(format!(
            "14141414-1414-1414-1616-{:012x}",
            std::process::id()
        ));
        let _vm = disposable_spice_vm(&backend, "phase14-pc", &id, Chipset::I440fx, "pc-probe");
        backend.start_vm(&id).unwrap();
        let before = backend.vm_nics(&id).unwrap();
        let refused = backend.attach_nic(&AttachNicRequest {
            vm_id: id.clone(),
            attachment: NetworkAttachment::Isolated,
            source: String::new(),
            model: NetworkModel::Virtio,
            mac_address: String::new(),
            live: true,
            confirmed: true,
        });
        assert!(matches!(refused, Err(Error::InvalidConfig(_))));
        assert_eq!(backend.vm_nics(&id).unwrap(), before);
    }

    #[test]
    fn session_spice_password_is_accepted_and_wrong_password_is_rejected() {
        let Some(backend) = live("qemu:///session") else {
            return;
        };
        let id = VmId::new(format!(
            "15151515-1515-1515-1717-{:012x}",
            std::process::id()
        ));
        let _vm = disposable_spice_vm(
            &backend,
            "phase15-ticket",
            &id,
            veyron_core::vm::config::Chipset::Q35,
            "spice-probe",
        );
        backend.start_vm(&id).unwrap();
        let mut endpoint = backend.console_endpoint(&id).unwrap();
        let connect = |endpoint: &ConsoleEndpoint, password: &str| {
            crate::ConsoleSession::connect_with_password(endpoint, Some(password))
        };
        endpoint.password_protected = true;
        let mut session = connect(&endpoint, "spice-probe").expect("correct SPICE password");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !session.poll().expect("poll authenticated console") {
            assert!(std::time::Instant::now() < deadline, "no frame received");
        }
        // Firmware text must decode to visible pixels, not only to a size.
        while !session
            .frame()
            .rgba
            .chunks(4)
            .any(|pixel| pixel[..3] != [0; 3])
        {
            assert!(std::time::Instant::now() < deadline, "frame stayed blank");
            session.poll().unwrap();
        }
        drop(session);
        let error = connect(&endpoint, "wrong").err().expect("wrong password");
        assert!(
            error.to_string().contains("authentication failed"),
            "{error}"
        );
    }

    #[test]
    fn session_virtual_nvme_attach_inventory_and_detach_round_trip() {
        let Some(backend) = live("qemu:///session") else {
            return;
        };
        let host_nvme = backend
            .list_host_nvme_namespaces()
            .expect("read-only host NVMe discovery");
        assert!(host_nvme.iter().all(|device| {
            device.device_path.starts_with("/dev/nvme")
                && (device.safety_label().contains("never assign")
                    || device.safety_label().contains("passthrough unavailable"))
        }));
        let suffix = std::process::id();
        let name = format!("veyron-phase13-nvme-{suffix}");
        let id = VmId::new(format!("13131313-1313-1313-1313-{suffix:012x}"));
        let mut create =
            veyron_core::vm::VmCreateRequest::new(VmConfig::new(id.clone(), name.clone()));
        create.confirmed = true;
        create.disk.size_gib = 1;
        create.config.firmware = veyron_core::vm::config::FirmwareKind::Bios;
        create.config.memory.size_mib = 512;
        let outcome = backend
            .create_vm(&create)
            .expect("create disposable NVMe test VM");
        let original = backend
            .vm_storage(&id)
            .expect("read original disk inventory");
        assert_eq!(original.disks.len(), 1);
        let disk_name = format!("nvme-extra-{suffix}");
        let attached = backend
            .attach_disk(&AttachDiskRequest {
                vm_id: id.clone(),
                path: String::new(),
                format: veyron_core::vm::config::DiskFormat::Qcow2,
                bus: veyron_core::vm::config::StorageControllerKind::Nvme,
                create: Some(CreateVolumeRequest {
                    pool: "veyron".into(),
                    name: disk_name,
                    format: veyron_core::vm::config::DiskFormat::Qcow2,
                    size_gib: 1,
                    confirmed: true,
                }),
            })
            .expect("attach file-backed virtual NVMe namespace");
        assert_eq!(attached.disks.len(), 2);
        assert!(attached.disks.iter().any(|disk| {
            disk.path == original.disks[0].path
                && disk.target == original.disks[0].target
                && disk.bus == original.disks[0].bus
        }));
        let nvme_disk = attached
            .disks
            .iter()
            .find(|disk| disk.bus == veyron_core::vm::config::StorageControllerKind::Nvme)
            .expect("NVMe disk in inventory");
        assert_eq!(nvme_disk.target, "nvme0n1");
        let nvme_path = nvme_disk.path.clone();
        let xml = backend.read_domain_xml(&id).expect("read defined NVMe XML");
        assert!(xml.contains("<controller type='nvme' index='0'>"));
        assert!(xml.contains("<serial>VY131313131313131313</serial>"));
        assert!(xml.contains("bus='nvme'"));

        if let Err(error) = backend.start_vm(&id) {
            cleanup_created_vm("qemu:///session", &name, &outcome.disk_path);
            panic!("QEMU could not start the disposable virtual NVMe guest: {error}");
        }
        assert_eq!(backend.power_state(&id).unwrap(), VmPowerState::Running);
        backend
            .force_stop_vm(&id)
            .expect("stop disposable NVMe integration guest");
        assert_eq!(backend.power_state(&id).unwrap(), VmPowerState::ShutOff);

        let rejected_host_device = backend
            .attach_disk(&AttachDiskRequest {
                vm_id: id.clone(),
                path: "/dev/null".into(),
                format: veyron_core::vm::config::DiskFormat::Raw,
                bus: veyron_core::vm::config::StorageControllerKind::Nvme,
                create: None,
            })
            .expect_err("physical and non-file host devices must not attach as virtual NVMe");
        assert!(matches!(rejected_host_device, Error::InvalidConfig(_)));

        let detached = backend
            .detach_disk(&veyron_core::storage::DetachDiskRequest {
                vm_id: id.clone(),
                target: nvme_disk.target.clone(),
                confirmed: true,
            })
            .expect("detach virtual NVMe namespace");
        assert_eq!(detached.disks.len(), 1);
        assert_eq!(detached.disks[0].path, original.disks[0].path);
        assert!(
            Connect::open(Some("qemu:///session"))
                .and_then(|conn| conn.lookup_storage_vol_by_path(&nvme_path))
                .is_ok(),
            "detaching must preserve the backing volume"
        );
        if let Ok(conn) = Connect::open(Some("qemu:///session")) {
            if let Ok(volume) = conn.lookup_storage_vol_by_path(&nvme_path) {
                let _ = volume.delete(0);
            }
        }
        cleanup_created_vm("qemu:///session", &name, &outcome.disk_path);
    }

    #[test]
    fn session_failed_storage_attach_rollback_removes_only_the_new_volume() {
        let Some(_backend) = live("qemu:///session") else {
            return;
        };
        let conn = Connect::open(Some("qemu:///session")).expect("open session connection");
        let suffix = std::process::id();
        let volume_name = format!("phase13-rollback-{suffix}");
        let volume = crate::storage::create_volume_for_vm(
            &conn,
            "qemu:///session",
            &CreateVolumeRequest {
                pool: "veyron".into(),
                name: volume_name,
                format: veyron_core::vm::config::DiskFormat::Qcow2,
                size_gib: 1,
                confirmed: true,
            },
            &format!("fefefefe-1313-1313-1313-{suffix:012x}"),
        )
        .expect("create disposable volume that simulates pre-attach state");
        let created = (
            volume.pool.clone(),
            volume.name.clone(),
            volume.path.clone(),
        );
        assert!(conn.lookup_storage_vol_by_path(&volume.path).is_ok());
        // This is the same cleanup helper used after XML edits and libvirt
        // define failures in attach_disk.
        rollback_created(&conn, Some(&created));
        assert!(conn.lookup_storage_vol_by_path(&volume.path).is_err());
    }

    #[test]
    fn session_removal_preview_refuses_shared_storage() {
        let Some(backend) = live("qemu:///session") else {
            return;
        };
        let suffix = std::process::id();
        let name = format!("veyron-phase12-shared-a-{suffix}");
        let shared_name = format!("veyron-phase12-shared-b-{suffix}");
        let id = VmId::new(format!("cdcdcdcd-1212-3434-5656-{suffix:012x}"));
        let shared_id = VmId::new(format!("dededede-1212-3434-5656-{suffix:012x}"));
        let mut request =
            veyron_core::vm::VmCreateRequest::new(VmConfig::new(id.clone(), name.clone()));
        request.confirmed = true;
        request.disk.size_gib = 1;
        request.config.firmware = veyron_core::vm::config::FirmwareKind::Bios;
        request.config.memory.size_mib = 512;
        let outcome = backend.create_vm(&request).expect("create source VM");
        let _cleanup = CleanupOnPanic::new(&name, &outcome.disk_path);
        let mut second_config = backend.get_config(&id).expect("read source config");
        second_config.id = shared_id.clone();
        second_config.name = shared_name.clone();
        backend
            .define_vm(&second_config)
            .expect("define second VM using same disk");

        let preview = backend
            .vm_removal_preview(&id)
            .expect("preview shared disk");
        assert_eq!(preview.storage.len(), 1);
        assert!(!preview.storage[0].deletable);
        assert!(preview.storage[0].reason.contains("shared"));
        let error = backend
            .undefine_vm(&veyron_core::vm::RemoveVmRequest {
                vm_id: id.clone(),
                delete_storage_paths: vec![outcome.disk_path.clone()],
                confirmed: true,
            })
            .expect_err("shared disk must not be deleted");
        assert!(matches!(error, Error::InvalidConfig(_)));
        assert!(backend.list_vms().unwrap().iter().any(|vm| vm.id == id));
        assert!(backend
            .list_vms()
            .unwrap()
            .iter()
            .any(|vm| vm.id == shared_id));
        cleanup_created_vm("qemu:///session", &shared_name, &outcome.disk_path);
        cleanup_created_vm("qemu:///session", &name, &outcome.disk_path);
    }

    #[test]
    fn session_lifecycle_start_pause_resume_shutdown_and_confirmed_force_stop() {
        let Some(backend) = live("qemu:///session") else {
            return;
        };
        let name = format!("veyron-phase6-{}", std::process::id());
        let mut request = veyron_core::vm::VmCreateRequest::new(VmConfig::new(
            veyron_core::ids::VmId::new(format!(
                "cccccccc-dddd-eeee-ffff-{:012x}",
                std::process::id()
            )),
            name.clone(),
        ));
        request.confirmed = true;
        request.disk.size_gib = 1;
        request.config.firmware = veyron_core::vm::config::FirmwareKind::Bios;
        request.config.memory.size_mib = 512;
        request.config.networks = vec![veyron_core::vm::config::NetworkConfig {
            attachment: veyron_core::vm::config::NetworkAttachment::Nat,
            model: veyron_core::vm::config::NetworkModel::Virtio,
            bridge: None,
            mac_address: None,
        }];

        let outcome = backend.create_vm(&request).expect("create lifecycle VM");
        let _cleanup = CleanupOnPanic::new(&name, &outcome.disk_path);
        let id = outcome.summary.id.clone();

        let pause_off = backend.pause_vm(&id).expect_err("pause powered-off VM");
        assert!(matches!(pause_off, Error::InvalidState(_)));

        backend.start_vm(&id).expect("start session VM");
        assert_eq!(
            backend.power_state(&id).unwrap(),
            veyron_core::vm::VmPowerState::Running
        );

        backend.pause_vm(&id).expect("pause session VM");
        assert_eq!(
            backend.power_state(&id).unwrap(),
            veyron_core::vm::VmPowerState::Paused
        );

        backend.resume_vm(&id).expect("resume session VM");
        assert_eq!(
            backend.power_state(&id).unwrap(),
            veyron_core::vm::VmPowerState::Running
        );

        backend
            .shutdown_vm(&id)
            .expect("ACPI shutdown request is accepted");
        let after_shutdown = backend.power_state(&id).unwrap();
        assert!(
            matches!(
                after_shutdown,
                veyron_core::vm::VmPowerState::Running | veyron_core::vm::VmPowerState::ShutOff
            ),
            "shutdown must not force-stop the guest: {after_shutdown:?}"
        );

        if after_shutdown != veyron_core::vm::VmPowerState::ShutOff {
            backend.force_stop_vm(&id).expect("confirmed force stop");
        }
        assert_eq!(
            backend.power_state(&id).unwrap(),
            veyron_core::vm::VmPowerState::ShutOff
        );

        cleanup_created_vm("qemu:///session", &name, &outcome.disk_path);
        assert!(backend.list_vms().unwrap().iter().all(|vm| vm.name != name));
    }

    /// Waits four seconds and then puts the machine to sleep (S3) through the
    /// power register of the chipset, as an operating system does.
    const SLEEPER: &[u8] = &[
        0xb4, 0x86, 0xb9, 0x3d, 0x00, 0xba, 0x00, 0x09, 0xcd, 0x15, // wait
        0xba, 0x04, 0x06, 0xb8, 0x00, 0x24, 0xef, // out 0x604, 0x2400
        0xf4, 0xeb, 0xfd, // halt
    ];

    #[test]
    fn session_a_pause_and_a_sleep_are_told_apart_and_only_the_guest_or_a_request_causes_them() {
        use veyron_core::vm::{StateReason, VmPowerState};
        let Some(backend) = live("qemu:///session") else {
            return;
        };
        let name = format!("veyron-sleep-{}", std::process::id());
        let mut request = veyron_core::vm::VmCreateRequest::new(VmConfig::new(
            veyron_core::ids::VmId::new(format!(
                "abababab-dddd-eeee-ffff-{:012x}",
                std::process::id()
            )),
            name.clone(),
        ));
        request.confirmed = true;
        request.disk.size_gib = 1;
        request.disk.format = veyron_core::vm::config::DiskFormat::Raw;
        request.config.firmware = veyron_core::vm::config::FirmwareKind::Bios;
        request.config.memory.size_mib = 512;
        request.config.display = veyron_core::vm::config::DisplayChannel::Spice;
        request.config.networks = Vec::new();
        let outcome = backend.create_vm(&request).expect("create sleeper");
        let _cleanup = CleanupOnPanic::new(&name, &outcome.disk_path);
        let id = outcome.summary.id.clone();
        let now = || {
            let machines = backend.list_vms().unwrap();
            let machine = machines.into_iter().find(|vm| vm.id == id).unwrap();
            (machine.state, machine.reason)
        };
        let until = |state: VmPowerState| {
            for _ in 0..100 {
                if now().0 == state {
                    return now().1;
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            panic!("not {state:?} but {:?}", now());
        };

        // The guest has nothing to run yet. Losing the console, or a guest
        // agent that does not answer, leaves the machine alone.
        backend.start_vm(&id).expect("start");
        let endpoint = backend.console_endpoint(&id).unwrap();
        for _ in 0..3 {
            drop(crate::ConsoleSession::connect(&endpoint).expect("console"));
            let _ = backend.guest_information(&id);
            std::thread::sleep(std::time::Duration::from_millis(300));
            assert_eq!(now().0, VmPowerState::Running);
        }
        backend.pause_vm(&id).unwrap();
        assert_eq!(now(), (VmPowerState::Paused, StateReason::PausedByUser));
        backend.resume_vm(&id).unwrap();
        assert_eq!(now(), (VmPowerState::Running, StateReason::Resumed));

        // QEMU stops by itself, without a request to libvirt.
        backend
            .with_conn(|conn| {
                LibvirtHypervisor::lookup(conn, &id)?
                    .qemu_monitor_command("stop", sys::VIR_DOMAIN_QEMU_MONITOR_COMMAND_HMP)
                    .map_err(|err| map_virt_error(err, "stop"))
            })
            .unwrap();
        let reason = until(VmPowerState::Paused);
        assert_eq!(reason, StateReason::Unexplained);
        assert!(reason.is_problem());
        backend.resume_vm(&id).unwrap();
        until(VmPowerState::Running);
        backend.force_stop_vm(&id).unwrap();
        assert_eq!(now(), (VmPowerState::ShutOff, StateReason::ForcedOff));

        // Now with a guest that goes to sleep.
        let mut sector = [0u8; 512];
        sector[..SLEEPER.len()].copy_from_slice(SLEEPER);
        sector[510..].copy_from_slice(&[0x55, 0xaa]);
        {
            use std::os::unix::fs::FileExt;
            std::fs::OpenOptions::new()
                .write(true)
                .open(&outcome.disk_path)
                .and_then(|disk| disk.write_all_at(&sector, 0))
                .expect("write the boot sector");
        }
        backend.start_vm(&id).expect("start the sleeper");
        assert_eq!(until(VmPowerState::Asleep), StateReason::GuestSleeps);
        assert!(backend.shutdown_vm(&id).is_err());
        backend.resume_vm(&id).expect("wake");
        until(VmPowerState::Running);
        backend.force_stop_vm(&id).unwrap();
        cleanup_created_vm("qemu:///session", &name, &outcome.disk_path);
    }

    #[test]
    fn session_console_discovery_reads_live_spice_and_vnc_endpoints() {
        let Some(backend) = live("qemu:///session") else {
            return;
        };

        for (suffix, display) in [
            ("spice", veyron_core::vm::config::DisplayChannel::Spice),
            ("vnc", veyron_core::vm::config::DisplayChannel::Vnc),
        ] {
            let name = format!("veyron-phase7-{suffix}-{}", std::process::id());
            let mut request = veyron_core::vm::VmCreateRequest::new(VmConfig::new(
                veyron_core::ids::VmId::new(format!(
                    "dddddddd-eeee-ffff-aaaa-{:012x}",
                    std::process::id() as u64 + suffix.len() as u64
                )),
                name.clone(),
            ));
            request.confirmed = true;
            request.disk.size_gib = 1;
            request.config.firmware = veyron_core::vm::config::FirmwareKind::Bios;
            request.config.memory.size_mib = 512;
            request.config.display = display;
            request.config.networks = vec![veyron_core::vm::config::NetworkConfig {
                attachment: veyron_core::vm::config::NetworkAttachment::Nat,
                model: veyron_core::vm::config::NetworkModel::Virtio,
                bridge: None,
                mac_address: None,
            }];

            let outcome = backend.create_vm(&request).expect("create console VM");
            let _cleanup = CleanupOnPanic::new(&name, &outcome.disk_path);
            let id = outcome.summary.id.clone();
            let shutoff = backend
                .console_endpoint(&id)
                .expect_err("console requires a running guest");
            assert!(matches!(shutoff, Error::InvalidState(_)));

            backend.start_vm(&id).expect("start console VM");
            let endpoint = backend
                .console_endpoint(&id)
                .expect("discover live graphical console");
            match display {
                veyron_core::vm::config::DisplayChannel::Spice => {
                    assert_eq!(endpoint.protocol, veyron_core::vm::ConsoleProtocol::Spice);
                }
                _ => {
                    assert_eq!(endpoint.protocol, veyron_core::vm::ConsoleProtocol::Vnc);
                }
            }
            assert!(
                endpoint.port.is_some() || endpoint.socket.is_some() || endpoint.tls_port.is_some()
            );
            let uri = endpoint.connection_uri().expect("console URI");
            assert!(!uri.contains("passwd"));
            assert!(!format!("{endpoint:?}").contains("passwd"));

            backend.force_stop_vm(&id).expect("stop console VM");
            cleanup_created_vm("qemu:///session", &name, &outcome.disk_path);
        }
    }

    #[test]
    fn session_embedded_console_connects_spice_and_vnc_then_reconnects() {
        let Some(backend) = live("qemu:///session") else {
            return;
        };

        for (suffix, display) in [
            ("spice", veyron_core::vm::config::DisplayChannel::Spice),
            ("vnc", veyron_core::vm::config::DisplayChannel::Vnc),
        ] {
            let name = format!("veyron-phase15-{suffix}-{}", std::process::id());
            let mut request = veyron_core::vm::VmCreateRequest::new(VmConfig::new(
                veyron_core::ids::VmId::new(format!(
                    "eeeeeeee-ffff-aaaa-bbbb-{:012x}",
                    std::process::id() as u64 + suffix.len() as u64
                )),
                name.clone(),
            ));
            request.confirmed = true;
            request.disk.size_gib = 1;
            request.config.firmware = veyron_core::vm::config::FirmwareKind::Bios;
            request.config.memory.size_mib = 512;
            request.config.display = display;
            request.config.networks = vec![veyron_core::vm::config::NetworkConfig {
                attachment: veyron_core::vm::config::NetworkAttachment::Nat,
                model: veyron_core::vm::config::NetworkModel::Virtio,
                bridge: None,
                mac_address: None,
            }];

            let outcome = backend
                .create_vm(&request)
                .expect("create embedded console VM");
            let _cleanup = CleanupOnPanic::new(&name, &outcome.disk_path);
            let id = outcome.summary.id.clone();
            backend.start_vm(&id).expect("start embedded console VM");
            std::thread::sleep(std::time::Duration::from_millis(800));
            let endpoint = backend
                .console_endpoint(&id)
                .expect("discover live graphical console");

            let mut session = crate::ConsoleSession::connect(&endpoint)
                .unwrap_or_else(|error| panic!("connect {suffix} console: {error}"));
            let mut saw_frame = false;
            for _ in 0..80 {
                match session.poll() {
                    Ok(true) => {
                        saw_frame = session.frame().width > 0 && !session.frame().rgba.is_empty();
                        if saw_frame {
                            break;
                        }
                    }
                    Ok(false) => {}
                    Err(error) => panic!("poll {suffix} console: {error}"),
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            session
                .send_input(&veyron_core::vm::ConsoleInput::Key {
                    keysym: 0xff0d,
                    scancode: 0x1c,
                    pressed: true,
                })
                .unwrap_or_else(|error| panic!("send {suffix} key: {error}"));
            session
                .send_input(&veyron_core::vm::ConsoleInput::Pointer {
                    x: 10,
                    y: 10,
                    buttons: 0,
                })
                .unwrap_or_else(|error| panic!("send {suffix} pointer: {error}"));
            drop(session);

            let mut reconnected = crate::ConsoleSession::connect(&endpoint)
                .unwrap_or_else(|error| panic!("reconnect {suffix} console: {error}"));
            let _ = reconnected.poll();
            drop(reconnected);

            assert!(
                saw_frame,
                "{suffix} embedded console produced no framebuffer"
            );

            backend
                .force_stop_vm(&id)
                .expect("stop embedded console VM");
            cleanup_created_vm("qemu:///session", &name, &outcome.disk_path);
        }
    }

    #[test]
    fn system_console_is_unavailable_while_existing_guests_are_powered_off() {
        let Some(backend) = live("qemu:///system") else {
            return;
        };
        let before = backend.list_vms().expect("system inventory");
        for vm in &before {
            if vm.state == veyron_core::vm::VmPowerState::ShutOff {
                let error = backend
                    .console_endpoint(&vm.id)
                    .expect_err("powered-off guest has no live console");
                assert!(matches!(error, Error::InvalidState(_)));
            }
        }
        let after = backend
            .list_vms()
            .expect("system inventory after console checks");
        assert_eq!(before.len(), after.len());
        for vm in &before {
            assert!(after
                .iter()
                .any(|other| other.id == vm.id && other.state == vm.state));
        }
    }

    /// The whole way of an ISO from a closed home folder: a new machine, another
    /// ISO, the settings, an existing machine, and its removal from the drive.
    /// QEMU never runs, and its account is one that does not exist.
    #[test]
    fn session_iso_access_follows_the_definition_and_keeps_the_path() {
        use crate::file_access::tests::{account, list, Home};

        const CLOSED: &str = "user::rwx,group::---,other::---";
        let (Some(mut backend), Some(home)) = (live("qemu:///session"), Home::new()) else {
            return;
        };
        backend.backend.access = home.access();
        backend.backend.access.pretend = Some(account());
        let first = home.file("Downloads/Windows 11 & more.iso");
        let second = home.file("nested/deep/b.iso");
        let nested = home.path("nested");
        std::fs::set_permissions(&nested, std::os::unix::fs::PermissionsExt::from_mode(0o700))
            .unwrap();
        let open = |path: &std::path::Path| list(path).contains("--x,group");

        let name = format!("veyron-phase-iso-{}", std::process::id());
        let id = VmId::new(format!(
            "19191919-1919-1919-1919-{:012x}",
            std::process::id()
        ));
        let mut request =
            veyron_core::vm::VmCreateRequest::new(VmConfig::new(id.clone(), name.clone()));
        request.confirmed = true;
        request.disk.size_gib = 1;
        request.config.firmware = veyron_core::vm::config::FirmwareKind::Bios;

        // An ISO that cannot be opened creates nothing.
        request.iso_path = Some(home.path("missing.iso").display().to_string());
        assert!(backend.create_vm(&request).is_err());
        assert!(backend.list_vms().unwrap().iter().all(|vm| vm.name != name));
        assert_eq!(list(&home.path("")), CLOSED);

        request.iso_path = Some(first.clone());
        let outcome = backend.create_vm(&request).unwrap();
        let _cleanup = CleanupOnPanic::new(&name, &outcome.disk_path);
        assert!(open(&home.path("")));
        let iso = || backend.get_settings(&id).unwrap().storage.iso_path;
        assert_eq!(iso(), first);

        // Another ISO, in the storage window.
        let target = backend
            .vm_storage(&id)
            .unwrap()
            .optical
            .into_iter()
            .find(|disk| disk.path == first)
            .unwrap()
            .target;
        let attach = |path: &str| {
            backend.attach_iso(&AttachIsoRequest {
                vm_id: id.clone(),
                target: target.clone(),
                iso_path: path.into(),
            })
        };
        attach(&second).unwrap();
        assert_eq!(iso(), second);
        assert!(open(&nested) && open(&home.path("")));
        assert!(attach(&home.path("missing.iso").display().to_string()).is_err());
        assert_eq!(iso(), second);

        // Back again, in the settings. The folder of the other one is closed.
        let original = backend.get_settings(&id).unwrap();
        let mut edited = original.clone();
        edited.storage.iso_path = first.clone();
        backend
            .update_settings(&VmSettingsUpdate {
                original,
                edited,
                confirmed: true,
            })
            .unwrap();
        assert_eq!(iso(), first);
        assert_eq!(list(&nested), CLOSED);

        // An existing machine whose home folder was closed since.
        std::fs::set_permissions(
            home.path(""),
            std::os::unix::fs::PermissionsExt::from_mode(0o700),
        )
        .unwrap();
        let review = backend.review_file_access(&id).unwrap();
        let entry = format!("enter {}", home.path("").display());
        assert!(review.grants.contains(&entry), "{review:?}");
        assert_eq!(iso(), first);

        // Without its ISO, the start is refused before libvirt is asked.
        std::fs::remove_file(&first).unwrap();
        let refused = backend.start_vm(&id).unwrap_err();
        assert!(matches!(refused, Error::FileAccess(_)), "{refused}");
        assert_eq!(backend.power_state(&id).unwrap(), VmPowerState::ShutOff);
        assert_eq!(iso(), first);

        backend
            .detach_iso(&DetachIsoRequest {
                vm_id: id.clone(),
                target,
            })
            .unwrap();
        assert_eq!(list(&home.path("")), CLOSED);
        cleanup_created_vm("qemu:///session", &name, &outcome.disk_path);
    }

    /// Windows with its installation media and the driver disc, both in a
    /// closed home folder: created, changed in the settings, and with files
    /// that got lost. Nothing is started.
    #[test]
    fn session_windows_gets_a_drive_for_its_drivers() {
        use crate::file_access::tests::{account, list, Home};
        use veyron_core::vm::config::{
            DiskConfig, DiskFormat, FirmwareKind, StorageControllerKind,
        };
        use veyron_core::windows_media::samples;

        let (Some(mut backend), Some(home)) = (live("qemu:///session"), Home::new()) else {
            return;
        };
        backend.backend.access = home.access();
        backend.backend.access.pretend = Some(account());
        let disc = |name: &str, contents: &[u8]| {
            let path = home.file(name);
            std::fs::write(&path, contents).unwrap();
            path
        };
        let windows = disc("Downloads/Windows 11.iso", &samples::windows());
        let both = samples::drivers(&["viostor", "vioscsi"]);
        let drivers = disc("nested/deep/virtio-win.iso", &both);
        let renamed = disc("nested/my drivers.iso", &both);
        let block_only = disc("Downloads/block.iso", &samples::drivers(&["viostor"]));
        let nested = home.path("nested");
        std::fs::set_permissions(&nested, std::os::unix::fs::PermissionsExt::from_mode(0o700))
            .unwrap();
        let open = |path: &std::path::Path| list(path).contains("--x,group");

        let request = |number: u32, bus, driver_disc: Option<&String>| {
            let process = std::process::id();
            let id = VmId::new(format!("2a2a2a2a-2a2a-2a2a-{number:04x}-{process:012x}"));
            let name = format!("veyron-phase-windows{number}-{process}");
            let mut request = veyron_core::vm::VmCreateRequest::new(VmConfig::new(id, name));
            request.confirmed = true;
            request.disk.size_gib = 1;
            request.config.firmware = FirmwareKind::Bios;
            request.config.os_type = "windows 11".into();
            request.config.disks = vec![DiskConfig {
                path: String::new(),
                format: DiskFormat::Qcow2,
                controller: bus,
                bootable: true,
                readonly: false,
            }];
            request.iso_path = Some(windows.clone());
            request.driver_iso_path = driver_disc.cloned();
            request
        };
        let drives = |id: &VmId| {
            backend
                .vm_storage(id)
                .unwrap()
                .optical
                .into_iter()
                .map(|disk| (disk.target, disk.path))
                .collect::<Vec<_>>()
        };
        let save = |id: &VmId, edit: &dyn Fn(&mut VmSettings)| {
            let original = backend.get_settings(id).unwrap();
            let mut edited = original.clone();
            edit(&mut edited);
            backend.update_settings(&VmSettingsUpdate {
                original,
                edited,
                confirmed: true,
            })
        };

        // Nothing is created that Setup could not install to.
        for (number, bus, discs) in [
            (1, StorageControllerKind::Virtio, None),
            (2, StorageControllerKind::Scsi, Some(&block_only)),
            (3, StorageControllerKind::Virtio, Some(&windows)),
        ] {
            let request = request(number, bus, discs);
            assert!(backend.create_vm(&request).is_err());
            let machines = backend.list_vms().unwrap();
            assert!(machines.iter().all(|vm| vm.name != request.config.name));
        }

        for (number, bus) in [
            (4, StorageControllerKind::Virtio),
            (5, StorageControllerKind::Scsi),
            (6, StorageControllerKind::Sata),
        ] {
            let request = request(number, bus, Some(&drivers));
            let id = request.config.id.clone();
            let outcome = backend.create_vm(&request).unwrap();
            let _cleanup = CleanupOnPanic::new(&request.config.name, &outcome.disk_path);
            assert!(open(&nested) && open(&home.path("")));
            let settings = backend.get_settings(&id).unwrap();
            assert_eq!(settings.storage.disks.len(), 1);
            assert_eq!(settings.storage.disks[0].bus, bus);
            assert_eq!(settings.storage.iso_path, windows);
            assert_eq!(settings.storage.driver_iso_path, drivers);
            let discs = drives(&id).into_iter().map(|(_, path)| path);
            assert_eq!(
                discs.collect::<Vec<_>>(),
                [&windows, &drivers].map(Clone::clone)
            );

            // Replaced by one with any name, and detached and attached again.
            save(&id, &|edited| {
                edited.storage.driver_iso_path = renamed.clone()
            })
            .unwrap();
            let changed = backend.get_settings(&id).unwrap().storage;
            assert_eq!(changed.driver_iso_path, renamed);
            assert_eq!(changed.iso_path, windows);
            save(&id, &|edited| edited.storage.driver_iso_path.clear()).unwrap();
            assert_eq!(drives(&id).len(), 1);
            assert!(!open(&nested), "nobody needs this folder any more");
            save(&id, &|edited| {
                edited.storage.driver_iso_path = drivers.clone()
            })
            .unwrap();
            // The installation media stays the first drive, also when it is
            // attached after the drivers.
            save(&id, &|edited| edited.storage.iso_path.clear()).unwrap();
            assert_eq!(
                backend.get_settings(&id).unwrap().storage.driver_iso_path,
                drivers
            );
            save(&id, &|edited| edited.storage.iso_path = windows.clone()).unwrap();
            let discs = drives(&id);
            assert!(discs[0].0 < discs[1].0, "{discs:?}");
            assert_eq!(discs[0].1, windows);
            assert_eq!(discs[1].1, drivers);
            assert!(save(&id, &|edited| {
                edited.storage.driver_iso_path = "/nowhere/virtio-win.iso".into()
            })
            .is_err());

            // Every other connection for the disk, beside the two drives.
            for bus in [
                StorageControllerKind::Sata,
                StorageControllerKind::Virtio,
                StorageControllerKind::Scsi,
                StorageControllerKind::Virtio,
            ] {
                let now = backend.get_settings(&id).unwrap().storage.disks[0].bus;
                if now == bus {
                    continue;
                }
                save(&id, &|edited| edited.storage.disks[0].bus = bus).unwrap();
                let storage = backend.get_settings(&id).unwrap().storage;
                assert_eq!(storage.disks[0].bus, bus);
                assert_eq!(storage.disks[0].path, outcome.disk_path);
                assert_eq!(
                    (storage.iso_path, storage.driver_iso_path),
                    (windows.clone(), drivers.clone())
                );
                if bus == StorageControllerKind::Scsi {
                    let xml = backend.read_domain_xml(&id).unwrap();
                    assert!(xml.contains("model='virtio-scsi'"));
                }
            }

            // The driver disc is not needed for a start, and a lost file does
            // not keep other settings from being saved.
            std::fs::rename(&drivers, home.path("nested/away")).unwrap();
            backend.prepare_file_access(&id).unwrap();
            save(&id, &|edited| edited.general.description = "changed".into()).unwrap();
            assert_eq!(
                backend.get_settings(&id).unwrap().storage.driver_iso_path,
                drivers
            );
            std::fs::rename(home.path("nested/away"), &drivers).unwrap();
            cleanup_created_vm("qemu:///session", &request.config.name, &outcome.disk_path);
        }

        // Without a driver disc, SATA works.
        let request = request(7, StorageControllerKind::Sata, None);
        let outcome = backend.create_vm(&request).unwrap();
        let _cleanup = CleanupOnPanic::new(&request.config.name, &outcome.disk_path);
        assert_eq!(drives(&request.config.id).len(), 1);
        cleanup_created_vm("qemu:///session", &request.config.name, &outcome.disk_path);
    }

    /// Uses a read-only connection, so that libvirt itself rules out a start.
    /// A start would take a GPU from the host if the check were broken.
    #[test]
    fn system_gpu_guests_are_refused_before_start() {
        if skip_integration() {
            return;
        }
        let Ok(conn) = Connect::open_read_only(Some("qemu:///system")) else {
            return;
        };
        let Ok(domains) = conn.list_all_domains(LIST_FLAGS) else {
            return;
        };
        for domain in &domains {
            let machine = LibvirtHypervisor::pci_assignment(domain, "qemu:///system").unwrap();
            if machine.devices.iter().any(|device| device.managed) {
                let uri = conn.uri().unwrap_or_default();
                let refused = LibvirtHypervisor::pci_assignment(domain, &uri)
                    .and_then(|machine| gpu::passthrough::require_startable_definition(&machine))
                    .expect_err("libvirt would detach a host device");
                assert!(matches!(refused, Error::GpuRefused(_)), "{refused}");
                // Start with GPU must not fail here after it moved the GPU.
                gpu::passthrough::require_switchable(&machine).unwrap();
            }
        }
    }

    /// Addresses that no computer here has, so nothing physical is involved.
    fn absent_gpu() -> Option<Vec<veyron_core::ids::PciAddress>> {
        let functions = vec![
            veyron_core::ids::PciAddress::new(0, 0xfe, 0, 0),
            veyron_core::ids::PciAddress::new(0, 0xfe, 0, 1),
        ];
        functions
            .iter()
            .all(|function| {
                !std::path::Path::new(&format!("/sys/bus/pci/devices/{function}")).exists()
            })
            .then_some(functions)
    }

    #[test]
    fn session_gpu_assignment_is_saved_verified_and_removed() {
        use veyron_core::gpu::passthrough::{AssignedPciDevice, AssignmentMode, GpuChange};
        use veyron_core::vm::config::Chipset;

        let (Some(backend), Some(gpu)) = (live("qemu:///session"), absent_gpu()) else {
            return;
        };
        for (number, chipset, mode) in [
            (1, Chipset::Q35, AssignmentMode::Permanent),
            (2, Chipset::I440fx, AssignmentMode::Permanent),
            (3, Chipset::Q35, AssignmentMode::Runtime),
        ] {
            let id = VmId::new(format!(
                "16161616-1616-1616-16{number:02}-{:012x}",
                std::process::id()
            ));
            let label = format!("phase16-gpu{number}");
            let vm = disposable_spice_vm(&backend, &label, &id, chipset, "gpu-probe");
            let xml =
                || backend.with_conn(|conn| inactive_xml(&LibvirtHypervisor::lookup(conn, &id)?));
            let before = xml().unwrap();

            let assign = GpuChange::Assign {
                vm_id: id.clone(),
                devices: gpu.clone(),
                mode,
            };
            let preview = backend.preview_gpu_change(&assign).unwrap();
            assert_eq!(xml().unwrap(), before, "a preview saves nothing");
            assert!(preview.added.contains("managed='no'"));
            assert!(!preview.added.contains("gpu-probe"));
            assert!(backend
                .apply_gpu_change(&assign, preview.fingerprint + 1)
                .is_err());
            assert_eq!(xml().unwrap(), before);

            backend
                .apply_gpu_change(&assign, preview.fingerprint)
                .unwrap();
            let saved = xml().unwrap();
            crate::gpu_xml::verify(&saved, &gpu).unwrap();
            let devices = crate::gpu_xml::assigned_devices(&saved);
            assert_eq!(
                devices,
                gpu.iter()
                    .map(|address| AssignedPciDevice {
                        address: address.clone(),
                        in_definition: true,
                        managed: false,
                    })
                    .collect::<Vec<_>>()
            );
            if chipset == Chipset::Q35 {
                assert_eq!(guest_slots(&saved), [(0, true), (1, false)]);
            }
            assert_eq!(
                saved_console_password(&vm.name).as_deref(),
                Some("gpu-probe")
            );
            let details = backend.get_details(&id).unwrap();
            assert!(details.gpu_assignment.contains("saved in the definition"));
            assert_eq!(
                crate::gpu_xml::role(&saved) == veyron_core::gpu::GpuRole::DynamicHandoff,
                mode == AssignmentMode::Runtime
            );

            // libvirt keeps a changed note, and every device as it was.
            if mode == AssignmentMode::Permanent {
                let adopt = GpuChange::Assign {
                    vm_id: id.clone(),
                    devices: gpu.clone(),
                    mode: AssignmentMode::Runtime,
                };
                let preview = backend.preview_gpu_change(&adopt).unwrap();
                assert!(!preview.added.contains("hostdev"));
                assert!(!preview.removed.contains("hostdev"));
                backend
                    .apply_gpu_change(&adopt, preview.fingerprint)
                    .unwrap();
                let adopted = xml().unwrap();
                assert_eq!(
                    crate::gpu_xml::role(&adopted),
                    veyron_core::gpu::GpuRole::DynamicHandoff
                );
                let without_note = |xml: &str| {
                    let start = xml.find("<metadata>").unwrap();
                    let end = xml.find("</metadata>").unwrap();
                    format!("{}{}", &xml[..start], &xml[end..])
                };
                assert_eq!(without_note(&adopted), without_note(&saved));
                assert!(backend.preview_gpu_change(&adopt).is_err());
            }

            // Another machine sees the conflict.
            let known = backend.pci_assignments().unwrap();
            assert!(known
                .machines
                .iter()
                .any(|machine| machine.vm_id == id && machine.saved_by_veyron));

            // The device does not exist, so libvirt refuses. Nothing is detached.
            assert!(backend.start_vm(&id).is_err());
            assert_eq!(backend.power_state(&id).unwrap(), VmPowerState::ShutOff);

            // A copy does not inherit the GPU.
            crate::gpu_xml::verify(&crate::gpu_xml::without_host_pci(&saved), &[]).unwrap();

            let remove = GpuChange::Remove { vm_id: id.clone() };
            let preview = backend.preview_gpu_change(&remove).unwrap();
            assert!(preview.removed.contains("0xfe"));
            backend
                .apply_gpu_change(&remove, preview.fingerprint)
                .unwrap();
            assert!(!xml().unwrap().contains("type='pci' managed"));
            crate::gpu_xml::verify(&xml().unwrap(), &[]).unwrap();

            // Assigning again reuses the port instead of adding one each time.
            let ports = xml().unwrap().matches("pcie-root-port").count();
            let preview = backend.preview_gpu_change(&assign).unwrap();
            backend
                .apply_gpu_change(&assign, preview.fingerprint)
                .unwrap();
            assert_eq!(xml().unwrap().matches("pcie-root-port").count(), ports);
        }
    }

    #[test]
    fn session_failed_gpu_assignment_keeps_the_previous_definition() {
        use veyron_core::gpu::passthrough::{AssignmentMode, GpuChange};
        use veyron_core::vm::config::Chipset;

        let (Some(backend), Some(gpu)) = (live("qemu:///session"), absent_gpu()) else {
            return;
        };
        let id = VmId::new(format!(
            "16161616-1616-1616-1699-{:012x}",
            std::process::id()
        ));
        let _vm = disposable_spice_vm(&backend, "phase16-undo", &id, Chipset::Q35, "gpu-probe");
        let xml = || backend.with_conn(|conn| inactive_xml(&LibvirtHypervisor::lookup(conn, &id)?));
        let before = xml().unwrap();

        // libvirt rejects two devices at one guest address.
        let twice = GpuChange::Assign {
            vm_id: id.clone(),
            devices: vec![gpu[0].clone(), gpu[0].clone()],
            mode: AssignmentMode::Permanent,
        };
        let preview = backend.preview_gpu_change(&twice).unwrap();
        assert!(backend
            .apply_gpu_change(&twice, preview.fingerprint)
            .is_err());
        assert_eq!(xml().unwrap(), before);

        // libvirt accepts the definition, but reading it back finds a mismatch.
        let edited = crate::gpu_xml::assign(&before, &gpu, AssignmentMode::Permanent)
            .unwrap()
            .xml;
        let mismatch = backend
            .with_conn(|conn| LibvirtHypervisor::save_gpu_xml(conn, &before, &edited, &gpu[..1]))
            .unwrap_err();
        assert!(mismatch.to_string().contains("did not save"), "{mismatch}");
        assert_eq!(xml().unwrap(), before);

        // A definition that lets libvirt detach the device is never started.
        let managed = edited.replace("type='pci' managed='no'", "type='pci' managed='yes'");
        backend
            .with_conn(|conn| {
                conn.define_domain_xml(&managed)
                    .map_err(|err| map_virt_error(err, "define"))
            })
            .unwrap();
        let refused = backend.start_vm(&id).unwrap_err();
        assert!(refused.to_string().contains("host desktop"), "{refused}");
    }

    /// Guest function and multifunction flag of every PCI host device. All of
    /// them have to share one slot.
    fn guest_slots(xml: &str) -> Vec<(u32, bool)> {
        use crate::settings_xml::{attr_of, elements};
        let mut slots = std::collections::HashSet::new();
        let found = elements(xml, "hostdev")
            .into_iter()
            .map(|block| {
                let guest = elements(block, "address")
                    .into_iter()
                    .find(|address| attr_of(address, "type").as_deref() == Some("pci"))
                    .expect("guest address");
                slots.insert((attr_of(guest, "bus"), attr_of(guest, "slot")));
                let function = attr_of(guest, "function").unwrap();
                (
                    u32::from_str_radix(function.trim_start_matches("0x"), 16).unwrap(),
                    attr_of(guest, "multifunction").as_deref() == Some("on"),
                )
            })
            .collect();
        assert_eq!(slots.len(), 1);
        found
    }

    #[test]
    fn system_create_reports_storage_or_permission_errors_without_touching_existing_vms() {
        if !system_changes_allowed() {
            return;
        }
        let Some(backend) = live("qemu:///system") else {
            return;
        };
        let before = backend.list_vms().expect("system inventory before create");
        let name = format!("veyron-phase5-sys-{}", std::process::id());
        let mut request = veyron_core::vm::VmCreateRequest::new(VmConfig::new(
            veyron_core::ids::VmId::new(format!(
                "bbbbbbbb-cccc-dddd-eeee-{:012x}",
                std::process::id()
            )),
            name.clone(),
        ));
        request.confirmed = true;
        request.disk.size_gib = 1;
        match backend.create_vm(&request) {
            Ok(outcome) => {
                assert_eq!(
                    outcome.summary.state,
                    veyron_core::vm::VmPowerState::ShutOff
                );
                cleanup_created_vm("qemu:///system", &name, &outcome.disk_path);
            }
            Err(error) => {
                assert!(
                    matches!(
                        error,
                        Error::PermissionDenied(_)
                            | Error::Hypervisor(_)
                            | Error::ConnectionFailed(_)
                    ),
                    "unexpected system create error: {error}"
                );
            }
        }
        let after = backend.list_vms().expect("system inventory after create");
        assert_eq!(before.len(), after.len());
        for vm in &before {
            assert!(after
                .iter()
                .any(|other| other.id == vm.id && other.name == vm.name));
        }
    }

    #[test]
    fn session_settings_update_offline_guest_and_refuse_running_edits() {
        let Some(backend) = live("qemu:///session") else {
            return;
        };
        let name = format!("veyron-phase8-{}", std::process::id());
        let mut request = veyron_core::vm::VmCreateRequest::new(VmConfig::new(
            veyron_core::ids::VmId::new(format!(
                "eeeeeeee-ffff-aaaa-bbbb-{:012x}",
                std::process::id()
            )),
            name.clone(),
        ));
        request.confirmed = true;
        request.disk.size_gib = 1;
        request.config.firmware = veyron_core::vm::config::FirmwareKind::Bios;
        request.config.memory.size_mib = 512;
        request.config.networks = vec![veyron_core::vm::config::NetworkConfig {
            attachment: veyron_core::vm::config::NetworkAttachment::Nat,
            model: veyron_core::vm::config::NetworkModel::Virtio,
            bridge: None,
            mac_address: None,
        }];

        let outcome = backend.create_vm(&request).expect("create settings VM");
        let _cleanup = CleanupOnPanic::new(&name, &outcome.disk_path);
        let id = outcome.summary.id.clone();
        let original = backend.get_settings(&id).expect("load settings");
        assert_eq!(original.general.name, name);
        assert_eq!(original.system.memory_mib, 512);
        assert!(!original.storage.disks.is_empty());

        let mut edited = original.clone();
        edited.system.memory_mib = 768;
        edited.general.description = "phase 8 guest".into();
        backend
            .update_settings(&veyron_core::vm::VmSettingsUpdate {
                original: original.clone(),
                edited,
                confirmed: true,
            })
            .expect("save offline settings");
        let saved = backend.get_settings(&id).expect("reload settings");
        assert_eq!(saved.system.memory_mib, 768);
        assert_eq!(saved.general.description, "phase 8 guest");
        assert_eq!(saved.storage.disks[0].path, original.storage.disks[0].path);
        assert!(std::path::Path::new(&outcome.disk_path).is_file());

        backend.start_vm(&id).expect("start settings VM");
        let running = backend.get_settings(&id).expect("load running settings");
        let mut running_edit = running.clone();
        running_edit.system.memory_mib = 1024;
        let refused = backend
            .update_settings(&veyron_core::vm::VmSettingsUpdate {
                original: running,
                edited: running_edit,
                confirmed: true,
            })
            .expect_err("running edits refused");
        assert!(matches!(refused, Error::InvalidState(_)));
        backend.force_stop_vm(&id).expect("stop settings VM");

        cleanup_created_vm("qemu:///session", &name, &outcome.disk_path);
        assert!(backend.list_vms().unwrap().iter().all(|vm| vm.name != name));
    }

    #[test]
    fn session_settings_define_virtiofs_share_when_host_capability_exists() {
        if !veyron_core::guest::GuestIntegrationCapabilities::detect().virtiofs_available {
            return;
        }
        let Some(backend) = live("qemu:///session") else {
            return;
        };
        let suffix = std::process::id();
        let name = format!("veyron-phase15-share-{suffix}");
        let id = VmId::new(format!("15151515-1515-1515-1515-{suffix:012x}"));
        let path = std::env::temp_dir().join(format!("veyron-phase15-share-{suffix}"));
        std::fs::create_dir_all(&path).expect("create disposable shared directory");
        let mut request = veyron_core::vm::VmCreateRequest::new(VmConfig::new(id, name.clone()));
        request.confirmed = true;
        request.disk.size_gib = 1;
        request.config.firmware = veyron_core::vm::config::FirmwareKind::Bios;
        request.config.memory.size_mib = 512;
        let outcome = backend
            .create_vm(&request)
            .expect("create disposable shared-folder VM");
        let _cleanup = CleanupOnPanic::new(&name, &outcome.disk_path);
        let vm_id = outcome.summary.id.clone();
        let original = backend.get_settings(&vm_id).expect("read VM settings");
        let mut edited = original.clone();
        edited
            .guest_integration
            .shared_folders
            .push(veyron_core::guest::SharedFolderMapping {
                id: "phase15-docs".into(),
                host_path: path.display().to_string(),
                mount_tag: "docs".into(),
                access: veyron_core::guest::SharedFolderAccess::ReadOnly,
                transport: veyron_core::guest::SharedFolderTransport::VirtioFs,
                enabled: true,
            });
        backend
            .update_settings(&veyron_core::vm::VmSettingsUpdate {
                original,
                edited,
                confirmed: true,
            })
            .expect("define offline VirtIO-FS share");
        let xml = backend
            .read_domain_xml(&vm_id)
            .expect("read updated domain XML");
        assert!(xml.contains("driver type='virtiofs'"));
        assert!(xml.contains("target dir='docs'"));
        assert!(xml.contains("<readonly/>"));
        assert!(xml.contains("<memoryBacking>"));
        let saved = backend
            .get_settings(&vm_id)
            .expect("reload shared-folder settings");
        assert_eq!(
            saved.guest_integration.shared_folders[0].host_path,
            path.display().to_string()
        );
        cleanup_created_vm("qemu:///session", &name, &outcome.disk_path);
        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn system_settings_load_does_not_change_existing_guests() {
        if !system_changes_allowed() {
            return;
        }
        let Some(backend) = live("qemu:///system") else {
            return;
        };
        let before = backend.list_vms().expect("system inventory");
        let mut snapshots = Vec::new();
        for vm in &before {
            let settings = backend.get_settings(&vm.id).expect("system settings");
            snapshots.push((vm.id.clone(), settings.general.name.clone(), vm.state));
            let refused = backend.update_settings(&veyron_core::vm::VmSettingsUpdate {
                original: settings.clone(),
                edited: settings,
                confirmed: true,
            });
            assert!(refused.is_err());
        }
        let after = backend.list_vms().expect("system inventory after settings");
        assert_eq!(before.len(), after.len());
        for (id, name, state) in snapshots {
            let current = after.iter().find(|vm| vm.id == id).expect("guest remains");
            assert_eq!(current.name, name);
            assert_eq!(current.state, state);
        }
    }

    #[test]
    fn session_usb_discovery_and_hardware_settings_round_trip() {
        let Some(backend) = live("qemu:///session") else {
            return;
        };
        let devices = backend
            .list_host_usb_devices()
            .expect("discover host USB devices");
        for device in &devices {
            assert!(!device.vendor_id.is_empty());
            assert!(!device.product_id.is_empty());
        }
        let firmware = backend
            .list_firmware_configs()
            .expect("discover firmware configurations");
        assert_eq!(firmware.len(), 2);
        let capabilities = backend
            .host_hardware_capabilities()
            .expect("host hardware capabilities");
        assert!(capabilities.host_cpus >= 1);

        let name = format!("veyron-phase11-{}", std::process::id());
        let mut request = veyron_core::vm::VmCreateRequest::new(VmConfig::new(
            veyron_core::ids::VmId::new(format!(
                "aaaaaaaa-bbbb-cccc-dddd-{:012x}",
                std::process::id()
            )),
            name.clone(),
        ));
        request.confirmed = true;
        request.disk.size_gib = 1;
        request.config.firmware = veyron_core::vm::config::FirmwareKind::Bios;
        request.config.memory.size_mib = 512;
        let outcome = backend.create_vm(&request).expect("create phase 11 VM");
        let _cleanup = CleanupOnPanic::new(&name, &outcome.disk_path);
        let id = outcome.summary.id.clone();
        let original = backend.get_settings(&id).expect("load hardware settings");
        assert!(original.system.ballooning);
        let mut edited = original.clone();
        edited.advanced.rng = true;
        edited.advanced.serial_ports = 1;
        edited.advanced.input.pointing_device = "usb-tablet".into();
        backend
            .update_settings(&veyron_core::vm::VmSettingsUpdate {
                original: original.clone(),
                edited,
                confirmed: true,
            })
            .expect("save hardware settings");
        let saved = backend.get_settings(&id).expect("reload hardware settings");
        assert!(saved.advanced.rng);
        assert_eq!(saved.advanced.serial_ports, 1);
        assert!(saved.usb.devices.is_empty());
        assert_eq!(saved.storage.disks[0].path, original.storage.disks[0].path);

        let mut incompatible = saved.clone();
        incompatible.system.chipset = veyron_core::vm::Chipset::I440fx;
        incompatible.system.firmware = veyron_core::vm::FirmwareKind::UefiSecureBoot;
        let refused = backend.update_settings(&veyron_core::vm::VmSettingsUpdate {
            original: saved.clone(),
            edited: incompatible,
            confirmed: true,
        });
        assert!(refused.is_err());

        cleanup_created_vm("qemu:///session", &name, &outcome.disk_path);
    }

    /// The machine of a user in `/var/lib/libvirt/images`: its variables
    /// belong to QEMU's account, and appeared after the pool was read. Uses a
    /// libvirt daemon of its own, and starts no machine.
    #[test]
    fn session_keys_can_be_enrolled_where_only_libvirt_can_read() {
        use crate::portability::tests::RootDaemon;
        use crate::secure_boot::place;
        use crate::varstore::tests::{check_with_virt_fw_vars, used_store};
        use crate::varstore::VarStore;
        use std::os::unix::fs::MetadataExt;
        use std::path::Path;
        use veyron_core::secure_boot::SecureBootKeys;
        use veyron_core::vm::FirmwareKind;
        if skip_integration()
            || resolve_firmware(FirmwareKind::UefiSecureBoot).is_err()
            || !host_hardware_capabilities().tpm_emulator_supported
        {
            return;
        }
        let dir = std::path::PathBuf::from(format!("/tmp/veyron-nvram-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let Some((daemon, conn)) = RootDaemon::start(&dir) else {
            let _ = std::fs::remove_dir_all(&dir);
            eprintln!("skipped: no user namespace for a libvirtd of its own");
            return;
        };
        let root = dir.join("pool");
        let _pool = conn
            .create_storage_pool_xml(
                &format!(
                    "<pool type='dir'><name>default</name><target><path>{}</path></target></pool>",
                    root.display()
                ),
                0,
            )
            .expect("pool of root");
        let uri = format!(
            "qemu:///system?socket={}",
            dir.join("sock/libvirt-sock").display()
        );
        let backend = LibvirtHypervisor::new();
        backend.connect(&uri).expect("connect");
        let files = || {
            let mut names = std::fs::read_dir(&root)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .collect::<Vec<_>>();
            names.sort();
            names
        };
        let read = |path: &str| {
            crate::transfer::read_small(&conn, Path::new(path), 1 << 24, false).unwrap()
        };
        // The files of account 952 in the namespace of the daemon.
        let assert_private = |path: &str| {
            let facts = std::fs::metadata(path).unwrap();
            assert_eq!(
                (facts.uid(), facts.gid(), facts.mode() & 0o7777),
                (100_952, 100_952, 0o600),
                "{path}"
            );
            assert!(std::fs::read(path).is_err());
        };
        let create = |name: &str, firmware| {
            let mut request = veyron_core::vm::VmCreateRequest::new(VmConfig::new(
                veyron_core::vm::fresh_vm_id(),
                name,
            ));
            request.confirmed = true;
            request.disk.size_gib = 1;
            request.config.firmware = firmware;
            request.config.tpm = true;
            request.config.networks.clear();
            let id = backend.create_vm(&request).expect("create").summary.id;
            let xml = backend.read_domain_xml(&id).unwrap();
            let nvram = crate::firmware::existing_nvram_path(&xml).unwrap();
            (id, nvram)
        };
        let save = |original: &VmSettings, edit: &dyn Fn(&mut VmSettings)| {
            let mut edited = original.clone();
            edit(&mut edited);
            backend.update_settings(&VmSettingsUpdate {
                original: original.clone(),
                edited,
                confirmed: true,
            })
        };
        let enroll = |edited: &mut VmSettings| {
            edited.system.firmware = FirmwareKind::UefiSecureBoot;
            edited.system.enroll_secure_boot_keys = true;
        };
        // What libvirt does at the first start.
        let first_start = |nvram: &str, contents: &[u8]| {
            std::fs::write(dir.join("used.fd"), contents).unwrap();
            let script = format!(
                "cp \"$1/used.fd\" '{nvram}'; chown 952:952 '{nvram}'; chmod 600 '{nvram}'"
            );
            assert!(RootDaemon::as_root(&dir, &script)
                .status()
                .unwrap()
                .success());
        };

        // A new machine with Secure Boot has its file from the beginning.
        let (id, nvram) = create("new", FirmwareKind::UefiSecureBoot);
        assert_private(&nvram);
        check_with_virt_fw_vars(&read(&nvram));
        let settings = backend.get_settings(&id).unwrap();
        assert_eq!(settings.system.secure_boot_keys, SecureBootKeys::Enrolled);

        // A used machine without keys.
        let (id, nvram) = create("used", FirmwareKind::Uefi);
        let used = used_store();
        first_start(&nvram, &used);
        assert_private(&nvram);
        assert!(
            conn.lookup_storage_vol_by_path(&nvram).is_err(),
            "the pool must not know the file yet"
        );
        let before = files();
        let pools = conn.list_all_storage_pools(0).unwrap().len();
        let original = backend.get_settings(&id).unwrap();
        assert_eq!(original.system.secure_boot_keys, SecureBootKeys::Missing);
        let definition = backend.read_domain_xml(&id).unwrap();

        // No permission: nothing is created or changed.
        let reader = Connect::open_read_only(Some(&uri)).expect("read-only connection");
        let keyed = VarStore::parse(used.clone())
            .unwrap()
            .with_microsoft_keys()
            .unwrap();
        let other = root.join("other_VARS.fd").display().to_string();
        assert!(place(&reader, &definition, &other, &keyed).is_err());
        assert_eq!(files(), before);

        // Not saved in the end: the file is removed again.
        let placed = place(&conn, &definition, &other, &keyed).expect("place");
        assert_private(&other);
        assert_eq!(read(&other), keyed);
        assert!(place(&conn, &definition, &other, &keyed).is_err());
        drop(placed);
        assert!(place(&conn, &definition, &nvram, &keyed).is_err());
        assert!(place(&conn, &definition, &other, &used).is_err(), "no keys");
        assert_eq!(files(), before);
        assert_eq!(read(&nvram), used);

        // libvirt refuses the definition after the file was created.
        let refused = save(&original, &|edited| {
            enroll(edited);
            edited.storage.disks[0].bus = veyron_core::vm::config::StorageControllerKind::Ide;
        });
        assert!(refused.is_err(), "Q35 has no IDE controller");
        assert_eq!(files(), before);
        assert_eq!(backend.read_domain_xml(&id).unwrap(), definition);

        save(&original, &enroll).expect("enroll");
        let changed = backend.get_settings(&id).unwrap();
        assert_eq!(changed.system.firmware, FirmwareKind::UefiSecureBoot);
        assert_eq!(changed.system.secure_boot_keys, SecureBootKeys::Enrolled);
        assert!(changed.advanced.tpm.enabled);
        let xml = backend.read_domain_xml(&id).unwrap();
        let new = crate::firmware::existing_nvram_path(&xml).unwrap();
        assert_ne!(new, nvram);
        assert_private(&new);
        let contents = read(&new);
        check_with_virt_fw_vars(&contents);
        let old = VarStore::parse(used.clone()).unwrap();
        assert!(VarStore::parse(contents.clone()).unwrap().keeps(&old));
        assert_eq!(read(&nvram), used, "the old file is not touched");
        assert_eq!(files().len(), before.len() + 1);

        // Off and on again uses the same file.
        save(&changed, &|edited| {
            edited.system.firmware = FirmwareKind::Uefi
        })
        .expect("off");
        let off = backend.get_settings(&id).unwrap();
        assert_eq!(off.system.secure_boot_keys, SecureBootKeys::Enrolled);
        save(&off, &|edited| {
            edited.system.firmware = FirmwareKind::UefiSecureBoot
        })
        .expect("on");
        let xml = backend.read_domain_xml(&id).unwrap();
        assert_eq!(
            crate::firmware::existing_nvram_path(&xml),
            Some(new.clone())
        );
        assert_eq!(read(&new), contents);
        assert_eq!(files().len(), before.len() + 1);

        // Variables that cannot be understood are left alone.
        let (id, nvram) = create("damaged", FirmwareKind::Uefi);
        first_start(&nvram, &vec![7; used.len()]);
        let before = files();
        let definition = backend.read_domain_xml(&id).unwrap();
        let original = backend.get_settings(&id).unwrap();
        assert_eq!(original.system.secure_boot_keys, SecureBootKeys::Unknown);
        assert!(save(&original, &enroll).is_err());
        assert_eq!(files(), before);
        assert_eq!(backend.read_domain_xml(&id).unwrap(), definition);
        assert_eq!(conn.list_all_storage_pools(0).unwrap().len(), pools);

        drop(reader);
        drop(backend);
        drop((_pool, conn));
        drop(daemon);
        assert!(!dir.exists());
    }

    /// Defines machines and never starts them.
    #[test]
    fn libvirt_accepts_secure_boot_with_tpm_and_added_keys() {
        use crate::secure_boot::file_has_keys;
        use veyron_core::secure_boot::SecureBootKeys;
        use veyron_core::vm::FirmwareKind;
        let Some(backend) = live("qemu:///session") else {
            return;
        };
        if resolve_firmware(FirmwareKind::UefiSecureBoot).is_err()
            || !host_hardware_capabilities().tpm_emulator_supported
        {
            return;
        }
        for (number, firmware) in [FirmwareKind::UefiSecureBoot, FirmwareKind::Uefi]
            .into_iter()
            .enumerate()
        {
            let name = format!("veyron-secureboot-{number}-{}", std::process::id());
            let mut request = veyron_core::vm::VmCreateRequest::new(VmConfig::new(
                veyron_core::vm::fresh_vm_id(),
                name.clone(),
            ));
            request.confirmed = true;
            request.disk.size_gib = 1;
            request.config.os_type = "windows 11".into();
            request.config.firmware = firmware;
            request.config.tpm = true;
            let outcome = backend.create_vm(&request).expect("create");
            let _cleanup = CleanupOnPanic::new(&name, &outcome.disk_path);
            let id = outcome.summary.id.clone();
            let settings = backend.get_settings(&id).expect("settings");
            assert_eq!(settings.system.firmware, firmware);
            assert!(settings.advanced.tpm.enabled);
            assert_eq!(settings.advanced.tpm.version, "2.0");
            let xml = backend.read_domain_xml(&id).unwrap();
            let nvram =
                std::path::PathBuf::from(crate::firmware::existing_nvram_path(&xml).unwrap());
            let mut last = settings;
            if firmware == FirmwareKind::UefiSecureBoot {
                assert_eq!(last.system.secure_boot_keys, SecureBootKeys::Enrolled);
                assert!(xml.contains("<smm state='on'/>"));
                let template = crate::portability::nvram_template(&xml).unwrap();
                assert_eq!(file_has_keys(std::path::Path::new(&template)), Some(true));
            } else {
                // As if the machine had been used, on a system without keys.
                let used = crate::varstore::tests::used_store();
                std::fs::write(&nvram, &used).unwrap();
                let original = backend.get_settings(&id).unwrap();
                assert_eq!(original.system.secure_boot_keys, SecureBootKeys::Missing);
                let mut edited = original.clone();
                edited.system.firmware = FirmwareKind::UefiSecureBoot;
                edited.system.enroll_secure_boot_keys = true;
                let save = |original, edited| {
                    backend.update_settings(&veyron_core::vm::VmSettingsUpdate {
                        original,
                        edited,
                        confirmed: true,
                    })
                };
                save(original, edited).expect("libvirt accepts the change");
                last = backend.get_settings(&id).unwrap();
                assert_eq!(last.system.firmware, FirmwareKind::UefiSecureBoot);
                assert_eq!(last.system.secure_boot_keys, SecureBootKeys::Enrolled);
                assert_eq!(std::fs::read(&nvram).unwrap(), used, "never written");
                let _ = std::fs::remove_file(&nvram);
            }
            // Off again, also with the features that libvirt filled in.
            let mut edited = last.clone();
            edited.system.firmware = FirmwareKind::Uefi;
            backend
                .update_settings(&veyron_core::vm::VmSettingsUpdate {
                    original: last,
                    edited,
                    confirmed: true,
                })
                .expect("switch off");
            let xml = backend.read_domain_xml(&id).unwrap();
            assert!(xml.contains("secure='no'"), "{xml}");
            let off = backend.get_settings(&id).unwrap();
            assert_eq!(off.system.secure_boot_keys, SecureBootKeys::Enrolled);
            cleanup_created_vm("qemu:///session", &name, &outcome.disk_path);
        }
    }

    #[test]
    fn session_firmware_nvram_is_preserved_when_settings_change() {
        let Some(backend) = live("qemu:///session") else {
            return;
        };
        if crate::firmware::resolve_firmware(veyron_core::vm::FirmwareKind::Uefi).is_err() {
            return;
        }
        let name = format!("veyron-phase11-nvram-{}", std::process::id());
        let mut request = veyron_core::vm::VmCreateRequest::new(VmConfig::new(
            veyron_core::ids::VmId::new(format!(
                "bbbbbbbb-cccc-dddd-eeee-{:012x}",
                std::process::id()
            )),
            name.clone(),
        ));
        request.confirmed = true;
        request.disk.size_gib = 1;
        request.config.firmware = veyron_core::vm::FirmwareKind::Uefi;
        request.config.memory.size_mib = 512;
        let outcome = match backend.create_vm(&request) {
            Ok(outcome) => outcome,
            Err(_) => return,
        };
        let id = outcome.summary.id.clone();
        let xml = backend.read_domain_xml(&id).unwrap_or_default();
        let nvram = crate::firmware::existing_nvram_path(&xml);
        let before = nvram.as_ref().and_then(|path| std::fs::read(path).ok());
        let original = backend.get_settings(&id).expect("load uefi settings");
        let mut edited = original.clone();
        edited.general.description = "preserve nvram".into();
        backend
            .update_settings(&veyron_core::vm::VmSettingsUpdate {
                original,
                edited,
                confirmed: true,
            })
            .expect("save uefi settings");
        if let (Some(path), Some(before)) = (nvram, before) {
            let after = std::fs::read(&path).expect("nvram remains");
            assert_eq!(before, after);
        }
        cleanup_created_vm("qemu:///session", &name, &outcome.disk_path);
        if let Some(path) = crate::firmware::existing_nvram_path(&xml) {
            let _ = std::fs::remove_file(path);
        }
    }

    #[test]
    fn session_storage_create_resize_attach_detach_and_delete() {
        let Some(backend) = live("qemu:///session") else {
            return;
        };
        let name = format!("veyron-phase9-{}", std::process::id());
        let mut request = veyron_core::vm::VmCreateRequest::new(VmConfig::new(
            veyron_core::ids::VmId::new(format!(
                "99999999-aaaa-bbbb-cccc-{:012x}",
                std::process::id()
            )),
            name.clone(),
        ));
        request.confirmed = true;
        request.disk.size_gib = 1;
        request.config.firmware = veyron_core::vm::config::FirmwareKind::Bios;
        request.config.memory.size_mib = 512;
        let outcome = backend.create_vm(&request).expect("create storage VM");
        let _cleanup = CleanupOnPanic::new(&name, &outcome.disk_path);
        let id = outcome.summary.id.clone();
        let original_disk = outcome.disk_path.clone();

        let pools = backend.list_storage_pools().expect("list pools");
        assert!(!pools.is_empty());
        let pool = pools
            .iter()
            .find(|item| item.name == "veyron" || item.name == "default")
            .or(pools.first())
            .expect("a storage pool")
            .name
            .clone();

        let extra_name = format!("{name}-extra");
        let created = backend
            .create_volume(&veyron_core::storage::CreateVolumeRequest {
                pool: pool.clone(),
                name: extra_name.clone(),
                format: veyron_core::vm::config::DiskFormat::Qcow2,
                size_gib: 1,
                confirmed: true,
            })
            .expect("create extra volume");
        assert!(std::path::Path::new(&created.path).is_file());
        assert!(created.capacity_bytes >= veyron_core::storage::gib_to_bytes(1));

        let duplicate = backend
            .create_volume(&veyron_core::storage::CreateVolumeRequest {
                pool: pool.clone(),
                name: extra_name.clone(),
                format: veyron_core::vm::config::DiskFormat::Qcow2,
                size_gib: 1,
                confirmed: true,
            })
            .expect_err("duplicate volume");
        assert!(matches!(duplicate, Error::AlreadyExists(_)));
        assert!(std::path::Path::new(&created.path).is_file());

        let invalid = backend
            .create_volume(&veyron_core::storage::CreateVolumeRequest {
                pool: pool.clone(),
                name: format!("{name}-bad"),
                format: veyron_core::vm::config::DiskFormat::Qcow2,
                size_gib: 0,
                confirmed: true,
            })
            .expect_err("invalid size");
        assert!(matches!(invalid, Error::InvalidConfig(_)));
        assert!(std::path::Path::new(&original_disk).is_file());

        let missing = backend
            .list_storage_volumes("veyron-missing-pool")
            .expect_err("missing pool");
        assert!(matches!(missing, Error::NotFound(_) | Error::Hypervisor(_)));

        let shrunk = backend
            .resize_volume(&veyron_core::storage::ResizeVolumeRequest {
                pool: pool.clone(),
                name: created.name.clone(),
                size_gib: 1,
            })
            .expect_err("resize must grow");
        assert!(matches!(shrunk, Error::InvalidConfig(_)));

        let resized = backend
            .resize_volume(&veyron_core::storage::ResizeVolumeRequest {
                pool: pool.clone(),
                name: created.name.clone(),
                size_gib: 2,
            })
            .expect("grow volume");
        assert!(resized.capacity_bytes >= veyron_core::storage::gib_to_bytes(2));

        let attached = backend
            .attach_disk(&veyron_core::storage::AttachDiskRequest {
                vm_id: id.clone(),
                path: created.path.clone(),
                format: veyron_core::vm::config::DiskFormat::Qcow2,
                bus: veyron_core::vm::config::StorageControllerKind::Virtio,
                create: None,
            })
            .expect("attach extra disk");
        assert!(attached.disks.len() >= 2);
        assert!(attached
            .disks
            .iter()
            .any(|disk| disk.path == created.path && !disk.target.is_empty()));

        let storage = backend.vm_storage(&id).expect("inspect VM storage");
        assert!(storage.disks[0].capacity_bytes > 0);
        let extra_target = storage
            .disks
            .iter()
            .find(|disk| disk.path == created.path)
            .expect("attached disk")
            .target
            .clone();

        backend.start_vm(&id).expect("start storage VM");
        let running = backend
            .detach_disk(&veyron_core::storage::DetachDiskRequest {
                vm_id: id.clone(),
                target: extra_target.clone(),
                confirmed: true,
            })
            .expect_err("running storage edits refused");
        assert!(matches!(running, Error::InvalidState(_)));
        backend.force_stop_vm(&id).expect("stop storage VM");

        let detached = backend
            .detach_disk(&veyron_core::storage::DetachDiskRequest {
                vm_id: id.clone(),
                target: extra_target,
                confirmed: true,
            })
            .expect("detach extra disk");
        assert!(detached.disks.iter().all(|disk| disk.path != created.path));
        assert!(std::path::Path::new(&created.path).is_file());
        assert!(std::path::Path::new(&original_disk).is_file());

        let with_cd = backend
            .add_cdrom(&veyron_core::storage::AddCdromRequest {
                vm_id: id.clone(),
                bus: veyron_core::vm::config::StorageControllerKind::Sata,
            })
            .expect("add cdrom");
        let iso = std::env::temp_dir().join(format!("{name}.iso"));
        std::fs::write(&iso, b"veyron-iso").expect("write temp iso");
        let iso_path = iso.display().to_string();
        let cd_target = with_cd
            .optical
            .last()
            .map(|disk| disk.target.clone())
            .unwrap_or_else(|| "sdb".into());
        // The create path may already include an empty or populated cdrom; attach to the added drive.
        backend
            .attach_iso(&veyron_core::storage::AttachIsoRequest {
                vm_id: id.clone(),
                target: cd_target.clone(),
                iso_path: iso_path.clone(),
            })
            .expect("attach iso");
        let loaded = backend.vm_storage(&id).expect("iso inventory");
        assert!(loaded.optical.iter().any(|disk| disk.path == iso_path));
        backend
            .detach_iso(&veyron_core::storage::DetachIsoRequest {
                vm_id: id.clone(),
                target: cd_target.clone(),
            })
            .expect("eject iso");
        let _ = std::fs::remove_file(&iso);

        let unconfirmed = backend
            .delete_volume(&veyron_core::storage::DeleteVolumeRequest {
                pool: pool.clone(),
                name: created.name.clone(),
                confirmed: false,
            })
            .expect_err("delete requires confirmation");
        assert!(matches!(
            unconfirmed,
            Error::StorageDeleteConfirmationRequired
        ));
        assert!(std::path::Path::new(&created.path).is_file());

        backend
            .delete_volume(&veyron_core::storage::DeleteVolumeRequest {
                pool: pool.clone(),
                name: created.name.clone(),
                confirmed: true,
            })
            .expect("delete detached volume");
        assert!(!std::path::Path::new(&created.path).is_file());
        assert!(std::path::Path::new(&original_disk).is_file());

        cleanup_created_vm("qemu:///session", &name, &original_disk);
        assert!(backend.list_vms().unwrap().iter().all(|vm| vm.name != name));
    }

    #[test]
    fn guest_images_report_capacity() {
        let folder = std::env::temp_dir().join(format!("veyron-images-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let disk_path = folder.join("example.img").display().to_string();
        let iso_path = folder.join("example.iso").display().to_string();
        let (disk_size, iso_size) = (3 * 1024 * 1024, 1024 * 1024);
        std::fs::write(&disk_path, vec![1; disk_size]).unwrap();
        std::fs::write(&iso_path, vec![1; iso_size]).unwrap();

        // libvirt's own simulation, so no hypervisor or existing guest matters.
        let (conn, _) = crate::report::simulated();
        let uuid = "11111111-2222-4333-8444-666666666666";
        let domain = conn
            .define_domain_xml(&format!(
                "<domain type='test'>
  <name>example-images</name>
  <uuid>{uuid}</uuid>
  <memory>1024</memory>
  <os><type>hvm</type></os>
  <devices>
    <disk type='file' device='disk'>
      <driver name='qemu' type='raw'/>
      <source file='{disk_path}'/>
      <target dev='vda' bus='virtio'/>
    </disk>
    <disk type='file' device='cdrom'>
      <driver name='qemu' type='raw'/>
      <source file='{iso_path}'/>
      <target dev='sda' bus='sata'/>
      <readonly/>
    </disk>
  </devices>
</domain>"
            ))
            .unwrap();
        let storage = LibvirtHypervisor::storage_inventory(&conn, &VmId::new(uuid));
        domain.undefine().unwrap();
        std::fs::remove_dir_all(&folder).unwrap();

        let storage = storage.expect("storage of the simulated guest");
        assert_eq!((storage.disks.len(), storage.optical.len()), (1, 1));
        let (disk, iso) = (&storage.disks[0], &storage.optical[0]);
        assert_eq!((&disk.path, &iso.path), (&disk_path, &iso_path));
        assert_eq!(disk.capacity_bytes, disk_size as u64);
        assert_eq!(iso.capacity_bytes, iso_size as u64);
        assert!(disk.allocation_bytes > 0);
        assert!(iso.allocation_bytes > 0);
    }

    /// Reads whatever guests this computer has, and changes none of them.
    #[test]
    fn system_guest_images_report_capacity_when_readable() {
        let Some(backend) = live("qemu:///system") else {
            return;
        };
        for vm in backend.list_vms().expect("system inventory") {
            let storage = backend.vm_storage(&vm.id).expect("guest storage");
            for disk in storage.disks.iter().chain(&storage.optical) {
                let readable = std::fs::metadata(&disk.path)
                    .is_ok_and(|image| image.is_file() && image.len() > 0);
                if readable {
                    assert!(disk.capacity_bytes > 0, "capacity of {}", disk.device);
                    assert!(disk.allocation_bytes > 0, "allocation of {}", disk.device);
                }
            }
        }
    }

    #[test]
    fn system_storage_listing_does_not_change_existing_guests() {
        let Some(backend) = live("qemu:///system") else {
            return;
        };
        let before = backend.list_vms().expect("system inventory");
        let mut snapshots = Vec::new();
        for vm in &before {
            let xml_storage = backend.vm_storage(&vm.id).ok();
            snapshots.push((vm.id.clone(), vm.name.clone(), vm.state, xml_storage));
        }
        match backend.list_storage_pools() {
            Ok(pools) => {
                for pool in pools {
                    let _ = backend.list_storage_volumes(&pool.name);
                }
            }
            Err(error) => {
                assert!(matches!(
                    error,
                    Error::PermissionDenied(_) | Error::Hypervisor(_) | Error::ConnectionFailed(_)
                ));
            }
        }
        let denied = backend.create_volume(&veyron_core::storage::CreateVolumeRequest {
            pool: "veyron-phase9-missing".into(),
            name: "should-not-exist.qcow2".into(),
            format: veyron_core::vm::config::DiskFormat::Raw,
            size_gib: 1,
            confirmed: true,
        });
        assert!(denied.is_err());
        let after = backend.list_vms().expect("system inventory after storage");
        assert_eq!(before.len(), after.len());
        for (id, name, state, storage) in snapshots {
            let current = after.iter().find(|vm| vm.id == id).expect("guest remains");
            assert_eq!(current.name, name);
            assert_eq!(current.state, state);
            if let Some(original) = storage {
                let now = backend.vm_storage(&id).expect("storage remains readable");
                assert_eq!(now.disks.len(), original.disks.len());
                for (left, right) in now.disks.iter().zip(original.disks.iter()) {
                    assert_eq!(left.path, right.path);
                    assert_eq!(left.target, right.target);
                }
            }
        }
    }

    #[test]
    fn session_missing_network_maps_to_not_found() {
        let Some(backend) = live("qemu:///session") else {
            return;
        };
        let missing = backend
            .get_network("veyron-phase10-missing")
            .expect_err("missing network");
        assert!(matches!(missing, Error::NotFound(_) | Error::Hypervisor(_)));
    }

    #[test]
    fn session_unavailable_bridge_is_refused() {
        let Some(backend) = live("qemu:///session") else {
            return;
        };
        let refused = backend
            .create_network(&veyron_core::network::CreateNetworkRequest {
                name: format!("veyron-phase10-br-{}", std::process::id()),
                mode: veyron_core::network::VirtualNetworkMode::Bridged,
                subnet: String::new(),
                prefix: 24,
                ipv4_address: String::new(),
                netmask: String::new(),
                dhcp_enabled: false,
                dhcp_start: String::new(),
                dhcp_end: String::new(),
                reservations: Vec::new(),
                dns_forwarders: Vec::new(),
                dns_hosts: Vec::new(),
                bridge: "veyron-missing-bridge".into(),
                available_bridges: Vec::new(),
                confirmed: true,
            })
            .expect_err("missing host bridge");
        assert!(matches!(refused, Error::InvalidConfig(_)));
    }

    #[test]
    fn session_network_create_edit_nics_and_delete() {
        let Some(backend) = live("qemu:///session") else {
            return;
        };
        let net_name = format!("veyron-p10-{}", std::process::id());
        let vm_name = format!("veyron-p10vm-{}", std::process::id());
        cleanup_created_network("qemu:///session", &net_name);

        let created = backend.create_network(&veyron_core::network::CreateNetworkRequest {
            name: net_name.clone(),
            mode: veyron_core::network::VirtualNetworkMode::Isolated,
            subnet: "192.168.180.0/24".into(),
            prefix: 24,
            ipv4_address: String::new(),
            netmask: String::new(),
            dhcp_enabled: true,
            dhcp_start: "192.168.180.10".into(),
            dhcp_end: "192.168.180.200".into(),
            reservations: vec![veyron_core::network::DhcpReservation {
                mac: "52:54:00:aa:bb:cc".into(),
                ip: "192.168.180.20".into(),
                name: "guest".into(),
            }],
            dns_forwarders: vec!["1.1.1.1".into()],
            dns_hosts: vec![veyron_core::network::DnsHost {
                ip: "192.168.180.1".into(),
                hostname: "gateway".into(),
            }],
            bridge: String::new(),
            available_bridges: Vec::new(),
            confirmed: true,
        });
        let created = match created {
            Ok(network) => network,
            Err(error) => {
                assert!(
                    matches!(
                        error,
                        Error::PermissionDenied(_)
                            | Error::Hypervisor(_)
                            | Error::ConnectionFailed(_)
                    ),
                    "unexpected session network create error: {error}"
                );
                return;
            }
        };
        assert_eq!(created.name, net_name);
        assert!(!created.active);
        assert_eq!(
            created.mode,
            veyron_core::network::VirtualNetworkMode::Isolated
        );
        assert_eq!(created.reservations[0].ip, "192.168.180.20");

        let duplicate = backend
            .create_network(&veyron_core::network::CreateNetworkRequest {
                name: net_name.clone(),
                mode: veyron_core::network::VirtualNetworkMode::Isolated,
                subnet: "192.168.180.0/24".into(),
                prefix: 24,
                ipv4_address: String::new(),
                netmask: String::new(),
                dhcp_enabled: true,
                dhcp_start: "192.168.180.10".into(),
                dhcp_end: "192.168.180.200".into(),
                reservations: Vec::new(),
                dns_forwarders: Vec::new(),
                dns_hosts: Vec::new(),
                bridge: String::new(),
                available_bridges: Vec::new(),
                confirmed: true,
            })
            .expect_err("duplicate network");
        assert!(matches!(duplicate, Error::AlreadyExists(_)));

        let updated = backend
            .update_network(&veyron_core::network::UpdateNetworkRequest {
                name: net_name.clone(),
                mode: veyron_core::network::VirtualNetworkMode::Isolated,
                subnet: "192.168.180.0/24".into(),
                prefix: 24,
                ipv4_address: "192.168.180.1".into(),
                netmask: "255.255.255.0".into(),
                dhcp_enabled: true,
                dhcp_start: "192.168.180.20".into(),
                dhcp_end: "192.168.180.180".into(),
                reservations: vec![veyron_core::network::DhcpReservation {
                    mac: "52:54:00:aa:bb:cc".into(),
                    ip: "192.168.180.30".into(),
                    name: "guest".into(),
                }],
                dns_forwarders: Vec::new(),
                dns_hosts: Vec::new(),
                bridge: String::new(),
                available_bridges: Vec::new(),
                confirmed: true,
            })
            .expect("edit inactive network");
        assert_eq!(updated.uuid, created.uuid);
        assert_eq!(updated.dhcp_ranges[0].start, "192.168.180.20");
        assert_eq!(updated.reservations[0].ip, "192.168.180.30");

        match backend.start_network(&veyron_core::network::StartNetworkRequest {
            name: net_name.clone(),
        }) {
            Ok(active) => {
                assert!(active.active);
                let edit_active =
                    backend.update_network(&veyron_core::network::UpdateNetworkRequest {
                        name: net_name.clone(),
                        mode: veyron_core::network::VirtualNetworkMode::Isolated,
                        subnet: "192.168.180.0/24".into(),
                        prefix: 24,
                        ipv4_address: "192.168.180.1".into(),
                        netmask: "255.255.255.0".into(),
                        dhcp_enabled: true,
                        dhcp_start: "192.168.180.20".into(),
                        dhcp_end: "192.168.180.180".into(),
                        reservations: Vec::new(),
                        dns_forwarders: Vec::new(),
                        dns_hosts: Vec::new(),
                        bridge: String::new(),
                        available_bridges: Vec::new(),
                        confirmed: true,
                    });
                assert!(matches!(edit_active, Err(Error::InvalidState(_))));
                backend
                    .stop_network(&veyron_core::network::StopNetworkRequest {
                        name: net_name.clone(),
                    })
                    .expect("stop temporary network");
            }
            Err(error) => {
                assert!(
                    matches!(
                        error,
                        Error::PermissionDenied(_)
                            | Error::Hypervisor(_)
                            | Error::InvalidState(_)
                            | Error::ConnectionFailed(_)
                    ),
                    "unexpected session network start error: {error}"
                );
            }
        }

        let mut request = veyron_core::vm::VmCreateRequest::new(VmConfig::new(
            veyron_core::ids::VmId::new(format!(
                "aaaaaaaa-bbbb-cccc-dddd-{:012x}",
                std::process::id()
            )),
            vm_name.clone(),
        ));
        request.confirmed = true;
        request.disk.size_gib = 1;
        request.config.firmware = veyron_core::vm::config::FirmwareKind::Bios;
        request.config.memory.size_mib = 512;
        let outcome = backend.create_vm(&request).expect("create network VM");
        let _cleanup = CleanupOnPanic::new(&vm_name, &outcome.disk_path);
        let id = outcome.summary.id.clone();
        let original_nics = backend.vm_nics(&id).expect("original NICs");

        backend
            .attach_nic(&veyron_core::network::AttachNicRequest {
                vm_id: id.clone(),
                attachment: veyron_core::vm::config::NetworkAttachment::Isolated,
                source: String::new(),
                model: veyron_core::vm::config::NetworkModel::Virtio,
                mac_address: "52:54:00:10:20:20".into(),
                live: false,
                confirmed: false,
            })
            .expect("attach first NIC");
        backend.start_vm(&id).expect("start network VM");
        let running = backend
            .attach_nic(&veyron_core::network::AttachNicRequest {
                vm_id: id.clone(),
                attachment: veyron_core::vm::config::NetworkAttachment::Isolated,
                source: String::new(),
                model: veyron_core::vm::config::NetworkModel::E1000,
                mac_address: "52:54:00:10:20:30".into(),
                live: false,
                confirmed: false,
            })
            .expect_err("running NIC edits refused");
        assert!(matches!(running, Error::InvalidState(_)));
        backend.force_stop_vm(&id).expect("stop network VM");

        let attached = backend
            .attach_nic(&veyron_core::network::AttachNicRequest {
                vm_id: id.clone(),
                attachment: veyron_core::vm::config::NetworkAttachment::HostOnly,
                source: net_name.clone(),
                model: veyron_core::vm::config::NetworkModel::E1000,
                mac_address: "52:54:00:10:20:30".into(),
                live: false,
                confirmed: false,
            })
            .expect("attach second NIC");
        assert_eq!(
            attached.interfaces.len(),
            original_nics.interfaces.len() + 2
        );
        assert!(attached.interfaces.iter().any(|nic| {
            nic.source == net_name && nic.model == veyron_core::vm::config::NetworkModel::E1000
        }));

        let listed = backend.get_network(&net_name).expect("network with guest");
        assert!(listed
            .connected_guests
            .iter()
            .any(|guest| guest.name == vm_name));
        let delete_busy = backend
            .delete_network(&veyron_core::network::DeleteNetworkRequest {
                name: net_name.clone(),
                confirmed: true,
            })
            .expect_err("network still has a guest");
        assert!(matches!(delete_busy, Error::InvalidConfig(_)));

        let extra_index = attached
            .interfaces
            .iter()
            .find(|nic| nic.source == net_name)
            .expect("attached NIC")
            .index;

        backend
            .update_nic(&veyron_core::network::UpdateNicRequest {
                vm_id: id.clone(),
                index: extra_index,
                attachment: veyron_core::vm::config::NetworkAttachment::Isolated,
                source: String::new(),
                model: veyron_core::vm::config::NetworkModel::Rtl8139,
                mac_address: "52:54:00:10:20:31".into(),
            })
            .expect("update NIC");
        let unconfirmed = backend
            .detach_nic(&veyron_core::network::DetachNicRequest {
                vm_id: id.clone(),
                index: extra_index,
                confirmed: false,
            })
            .expect_err("detach requires confirmation");
        assert!(matches!(unconfirmed, Error::NicDetachConfirmationRequired));
        let detached = backend
            .detach_nic(&veyron_core::network::DetachNicRequest {
                vm_id: id.clone(),
                index: extra_index,
                confirmed: true,
            })
            .expect("detach NIC");
        assert!(detached
            .interfaces
            .iter()
            .all(|nic| nic.mac_address != "52:54:00:10:20:31"));

        cleanup_created_vm("qemu:///session", &vm_name, &outcome.disk_path);
        backend
            .delete_network(&veyron_core::network::DeleteNetworkRequest {
                name: net_name.clone(),
                confirmed: true,
            })
            .expect("delete unused temporary network");
        assert!(backend
            .list_networks()
            .unwrap()
            .iter()
            .all(|network| network.name != net_name));

        let nat_name = format!("veyron-p10nat-{}", std::process::id());
        cleanup_created_network("qemu:///session", &nat_name);
        let nat = backend.create_network(&veyron_core::network::CreateNetworkRequest {
            name: nat_name.clone(),
            mode: veyron_core::network::VirtualNetworkMode::Nat,
            subnet: "192.168.181.0/24".into(),
            prefix: 24,
            ipv4_address: String::new(),
            netmask: String::new(),
            dhcp_enabled: true,
            dhcp_start: "192.168.181.10".into(),
            dhcp_end: "192.168.181.200".into(),
            reservations: Vec::new(),
            dns_forwarders: Vec::new(),
            dns_hosts: Vec::new(),
            bridge: String::new(),
            available_bridges: Vec::new(),
            confirmed: true,
        });
        match nat {
            Ok(network) => {
                assert_eq!(network.mode, veyron_core::network::VirtualNetworkMode::Nat);
                assert!(!network.active);
                let _ = backend.start_network(&veyron_core::network::StartNetworkRequest {
                    name: nat_name.clone(),
                });
                if backend
                    .get_network(&nat_name)
                    .map(|item| item.active)
                    .unwrap_or(false)
                {
                    let _ = backend.stop_network(&veyron_core::network::StopNetworkRequest {
                        name: nat_name.clone(),
                    });
                }
                backend
                    .delete_network(&veyron_core::network::DeleteNetworkRequest {
                        name: nat_name.clone(),
                        confirmed: true,
                    })
                    .expect("delete temporary NAT network");
            }
            Err(error) => {
                assert!(
                    matches!(
                        error,
                        Error::PermissionDenied(_)
                            | Error::Hypervisor(_)
                            | Error::ConnectionFailed(_)
                    ),
                    "unexpected session NAT create error: {error}"
                );
            }
        }
    }

    #[test]
    fn system_network_listing_does_not_change_existing_guests() {
        let Some(backend) = live("qemu:///system") else {
            return;
        };
        let before_vms = backend.list_vms().expect("system inventory");
        let mut snapshots = Vec::new();
        for vm in &before_vms {
            let nics = backend.vm_nics(&vm.id).ok();
            snapshots.push((vm.id.clone(), vm.name.clone(), vm.state, nics));
        }
        let before_networks = backend.list_networks().unwrap_or_default();
        let default_before = before_networks
            .iter()
            .find(|network| network.name == "default")
            .cloned();
        let denied = backend.create_network(&veyron_core::network::CreateNetworkRequest {
            name: "default".into(),
            mode: veyron_core::network::VirtualNetworkMode::Nat,
            subnet: "192.168.122.0/24".into(),
            prefix: 24,
            ipv4_address: "192.168.122.1".into(),
            netmask: "255.255.255.0".into(),
            dhcp_enabled: true,
            dhcp_start: "192.168.122.2".into(),
            dhcp_end: "192.168.122.254".into(),
            reservations: Vec::new(),
            dns_forwarders: Vec::new(),
            dns_hosts: Vec::new(),
            bridge: String::new(),
            available_bridges: Vec::new(),
            confirmed: true,
        });
        assert!(denied.is_err());
        let after_networks = backend.list_networks().unwrap_or_default();
        if let Some(original) = default_before {
            let current = after_networks
                .iter()
                .find(|network| network.name == "default")
                .expect("default network remains");
            assert_eq!(current.uuid, original.uuid);
            assert_eq!(current.active, original.active);
            assert_eq!(current.ipv4_address, original.ipv4_address);
            assert_eq!(current.bridge, original.bridge);
            assert_eq!(current.dhcp_ranges, original.dhcp_ranges);
        }
        let after_vms = backend.list_vms().expect("system inventory after networks");
        assert_eq!(before_vms.len(), after_vms.len());
        for (id, name, state, nics) in snapshots {
            let current = after_vms
                .iter()
                .find(|vm| vm.id == id)
                .expect("guest remains");
            assert_eq!(current.name, name);
            assert_eq!(current.state, state);
            if let Some(original) = nics {
                let now = backend.vm_nics(&id).expect("NICs remain readable");
                assert_eq!(now.interfaces.len(), original.interfaces.len());
                for (left, right) in now.interfaces.iter().zip(original.interfaces.iter()) {
                    assert_eq!(left.mac_address, right.mac_address);
                    assert_eq!(left.source, right.source);
                    assert_eq!(left.model, right.model);
                }
            }
        }
    }

    #[test]
    fn session_snapshots_restore_rename_delete_and_clones() {
        let Some(backend) = live("qemu:///session") else {
            return;
        };
        let system_before = live("qemu:///system").and_then(|system| {
            let vms = system.list_vms().ok()?;
            let mut snapshots = Vec::new();
            for vm in &vms {
                snapshots.push((vm.id.clone(), vm.name.clone(), vm.state));
            }
            Some(snapshots)
        });

        let name = format!("veyron-phase12-{}", std::process::id());
        let mut request = veyron_core::vm::VmCreateRequest::new(VmConfig::new(
            veyron_core::ids::VmId::new(format!(
                "12121212-aaaa-bbbb-cccc-{:012x}",
                std::process::id()
            )),
            name.clone(),
        ));
        request.confirmed = true;
        request.disk.size_gib = 1;
        request.config.firmware = veyron_core::vm::config::FirmwareKind::Bios;
        request.config.memory.size_mib = 512;
        let outcome = backend.create_vm(&request).expect("create snapshot VM");
        let _cleanup = CleanupOnPanic::new(&name, &outcome.disk_path);
        let id = outcome.summary.id.clone();
        let original_disk = outcome.disk_path.clone();

        let listed = backend.list_snapshots(&id).expect("list empty snapshots");
        assert!(listed.snapshots.is_empty());
        assert!(listed.capabilities.internal || listed.capabilities.external);

        let created = backend
            .create_snapshot(&veyron_core::snapshot::CreateSnapshotRequest {
                vm_id: id.clone(),
                name: "before-upgrade".into(),
                description: "clean install".into(),
                kind: veyron_core::snapshot::SnapshotKind::Internal,
                include_memory: false,
            })
            .expect("create internal snapshot");
        assert_eq!(created.snapshots.len(), 1);
        assert_eq!(created.snapshots[0].name, "before-upgrade");
        assert_eq!(created.snapshots[0].description, "clean install");
        assert!(
            created.current.as_deref() == Some("before-upgrade") || created.snapshots[0].current
        );

        let duplicate = backend
            .create_snapshot(&veyron_core::snapshot::CreateSnapshotRequest {
                vm_id: id.clone(),
                name: "before-upgrade".into(),
                description: String::new(),
                kind: veyron_core::snapshot::SnapshotKind::Internal,
                include_memory: false,
            })
            .expect_err("duplicate snapshot");
        assert!(matches!(duplicate, Error::AlreadyExists(_)));

        if created.capabilities.external {
            let child = backend
                .create_snapshot(&veyron_core::snapshot::CreateSnapshotRequest {
                    vm_id: id.clone(),
                    name: "overlay".into(),
                    description: "external child".into(),
                    kind: veyron_core::snapshot::SnapshotKind::External,
                    include_memory: false,
                })
                .expect("create external snapshot");
            assert!(child.snapshots.iter().any(|item| item.name == "overlay"));
            assert!(child
                .snapshots
                .iter()
                .any(|item| item.name == "overlay" && item.depth >= 1 || item.parent.is_some()));
        }

        let renamed = backend
            .rename_snapshot(&veyron_core::snapshot::RenameSnapshotRequest {
                vm_id: id.clone(),
                current_name: "before-upgrade".into(),
                new_name: "clean-install".into(),
            })
            .expect_err("the qcow2 tag of an internal snapshot cannot change");
        assert!(matches!(renamed, Error::InvalidConfig(_)));

        backend
            .restore_snapshot(&veyron_core::snapshot::RestoreSnapshotRequest {
                vm_id: id.clone(),
                name: "before-upgrade".into(),
                confirmed: true,
            })
            .expect("restore powered-off snapshot");
        backend
            .start_vm(&id)
            .expect("start guest before restore of powered-off snapshot");
        let restored = backend
            .restore_snapshot(&veyron_core::snapshot::RestoreSnapshotRequest {
                vm_id: id.clone(),
                name: "before-upgrade".into(),
                confirmed: true,
            })
            .expect("restore snapshot");
        assert_eq!(
            backend.power_state(&id).unwrap(),
            veyron_core::vm::VmPowerState::ShutOff
        );
        assert!(restored
            .snapshots
            .iter()
            .any(|item| item.name == "before-upgrade"));

        let unconfirmed = backend
            .delete_snapshot(&veyron_core::snapshot::DeleteSnapshotRequest {
                vm_id: id.clone(),
                name: "before-upgrade".into(),
                delete_children: true,
                confirmed: false,
            })
            .expect_err("delete confirmation");
        assert!(matches!(
            unconfirmed,
            Error::SnapshotDeleteConfirmationRequired
        ));
        backend
            .delete_snapshot(&veyron_core::snapshot::DeleteSnapshotRequest {
                vm_id: id.clone(),
                name: "before-upgrade".into(),
                delete_children: true,
                confirmed: true,
            })
            .expect("delete snapshot tree");
        assert!(backend.list_snapshots(&id).unwrap().snapshots.is_empty());

        let pools = backend.list_storage_pools().expect("list pools");
        let pool = pools
            .iter()
            .find(|item| item.name == "veyron" || item.name == "default")
            .or(pools.first())
            .expect("a storage pool")
            .name
            .clone();
        let storage = backend.vm_storage(&id).expect("source storage");
        let source_path = storage.disks[0].path.clone();

        // Snapshots legitimately changed image metadata; cloning must not.
        let original_bytes = std::fs::read(&original_disk).expect("read source disk");
        let clone_name = format!("{name}-full");
        let cloned = backend
            .clone_vm(
                &veyron_core::clone::CloneVmRequest {
                    source_id: id.clone(),
                    name: clone_name.clone(),
                    kind: veyron_core::clone::CloneKind::Full,
                    pool: pool.clone(),
                    disks: vec![veyron_core::clone::CloneDiskTarget {
                        source_path: source_path.clone(),
                        target_name: format!("{clone_name}.qcow2"),
                    }],
                    confirmed: true,
                },
                &veyron_core::clone::NoopCloneControl,
            )
            .expect("full clone");
        assert_ne!(cloned.summary.id, id);
        assert_eq!(cloned.summary.state, veyron_core::vm::VmPowerState::ShutOff);
        assert_ne!(cloned.disk_paths[0], original_disk);
        assert!(std::path::Path::new(&cloned.disk_paths[0]).is_file());
        let clone_storage = backend.vm_storage(&cloned.summary.id).expect("clone disks");
        assert_eq!(clone_storage.disks[0].path, cloned.disk_paths[0]);
        assert_eq!(
            backend.get_details(&id).unwrap().name,
            name,
            "source name stays the same"
        );
        assert!(
            std::fs::read(&original_disk).unwrap() == original_bytes,
            "cloning changed the source disk"
        );

        let duplicate_clone = backend
            .clone_vm(
                &veyron_core::clone::CloneVmRequest {
                    source_id: id.clone(),
                    name: clone_name.clone(),
                    kind: veyron_core::clone::CloneKind::Full,
                    pool: pool.clone(),
                    disks: vec![veyron_core::clone::CloneDiskTarget {
                        source_path: source_path.clone(),
                        target_name: format!("{clone_name}-again.qcow2"),
                    }],
                    confirmed: true,
                },
                &veyron_core::clone::NoopCloneControl,
            )
            .expect_err("duplicate clone name");
        assert!(matches!(duplicate_clone, Error::AlreadyExists(_)));

        let missing_pool = backend
            .clone_vm(
                &veyron_core::clone::CloneVmRequest {
                    source_id: id.clone(),
                    name: format!("{name}-missing"),
                    kind: veyron_core::clone::CloneKind::Full,
                    pool: "veyron-phase12-missing-pool".into(),
                    disks: vec![veyron_core::clone::CloneDiskTarget {
                        source_path: source_path.clone(),
                        target_name: format!("{name}-missing.qcow2"),
                    }],
                    confirmed: true,
                },
                &veyron_core::clone::NoopCloneControl,
            )
            .expect_err("missing pool");
        assert!(missing_pool.to_string().len() > 8);
        assert!(backend
            .list_vms()
            .unwrap()
            .iter()
            .all(|vm| vm.name != format!("{name}-missing")));

        let occupied = format!("{name}-occupied.qcow2");
        backend
            .create_volume(&veyron_core::storage::CreateVolumeRequest {
                pool: pool.clone(),
                name: occupied.clone(),
                format: veyron_core::vm::config::DiskFormat::Qcow2,
                size_gib: 1,
                confirmed: true,
            })
            .expect("occupy clone destination");
        let partial = backend
            .clone_vm(
                &veyron_core::clone::CloneVmRequest {
                    source_id: id.clone(),
                    name: format!("{name}-partial"),
                    kind: veyron_core::clone::CloneKind::Full,
                    pool: pool.clone(),
                    disks: vec![veyron_core::clone::CloneDiskTarget {
                        source_path: source_path.clone(),
                        target_name: occupied.clone(),
                    }],
                    confirmed: true,
                },
                &veyron_core::clone::NoopCloneControl,
            )
            .expect_err("occupied volume");
        assert!(matches!(partial, Error::AlreadyExists(_)));
        assert!(backend
            .list_vms()
            .unwrap()
            .iter()
            .all(|vm| vm.name != format!("{name}-partial")));
        assert_eq!(std::fs::read(&original_disk).unwrap(), original_bytes);

        let linked_name = format!("{name}-linked");
        match backend.clone_vm(
            &veyron_core::clone::CloneVmRequest {
                source_id: id.clone(),
                name: linked_name.clone(),
                kind: veyron_core::clone::CloneKind::Linked,
                pool: pool.clone(),
                disks: vec![veyron_core::clone::CloneDiskTarget {
                    source_path: source_path.clone(),
                    target_name: format!("{linked_name}.qcow2"),
                }],
                confirmed: true,
            },
            &veyron_core::clone::NoopCloneControl,
        ) {
            Ok(linked) => {
                assert_ne!(linked.disk_paths[0], original_disk);
                assert_eq!(std::fs::read(&original_disk).unwrap(), original_bytes);
                cleanup_created_vm("qemu:///session", &linked_name, &linked.disk_paths[0]);
            }
            Err(error) => {
                assert!(
                    matches!(error, Error::InvalidConfig(_) | Error::Hypervisor(_)),
                    "unexpected linked clone error: {error}"
                );
            }
        }

        cleanup_created_vm("qemu:///session", &clone_name, &cloned.disk_paths[0]);
        cleanup_created_vm("qemu:///session", &name, &original_disk);
        if let Ok(conn) = Connect::open(Some("qemu:///session")) {
            if let Ok(pool_handle) = conn.lookup_storage_pool_by_name(&pool) {
                if let Ok(volume) = pool_handle.lookup_storage_vol_by_name(&occupied) {
                    let _ = volume.delete(0);
                }
            }
        }

        if let (Some(system), Some(before)) = (live("qemu:///system"), system_before) {
            let after = system.list_vms().expect("system inventory after phase 12");
            assert_eq!(before.len(), after.len());
            for (sid, sname, state) in before {
                let current = after.iter().find(|vm| vm.id == sid).expect("guest remains");
                assert_eq!(current.name, sname);
                assert_eq!(current.state, state);
            }
        }
    }

    #[test]
    fn system_snapshot_listing_does_not_change_existing_guests() {
        let Some(backend) = live("qemu:///system") else {
            return;
        };
        let before = backend.list_vms().expect("system inventory");
        let mut snapshots = Vec::new();
        for vm in &before {
            let listed = backend.list_snapshots(&vm.id).ok();
            snapshots.push((vm.id.clone(), vm.name.clone(), vm.state, listed));
        }
        let after = backend.list_vms().expect("system inventory after listing");
        assert_eq!(before.len(), after.len());
        for (id, name, state, listed) in snapshots {
            let current = after.iter().find(|vm| vm.id == id).expect("guest remains");
            assert_eq!(current.name, name);
            assert_eq!(current.state, state);
            if let Some(original) = listed {
                if let Ok(now) = backend.list_snapshots(&id) {
                    assert_eq!(now.snapshots.len(), original.snapshots.len());
                }
            }
        }
    }

    fn cleanup_created_network(uri: &str, name: &str) {
        let Ok(conn) = Connect::open(Some(uri)) else {
            return;
        };
        if let Ok(network) = conn.lookup_network_by_name(name) {
            if network.is_active().unwrap_or(false) {
                let _ = network.destroy();
            }
            let _ = network.undefine();
        }
    }

    fn cleanup_created_vm(uri: &str, name: &str, disk_path: &str) {
        let Ok(conn) = Connect::open(Some(uri)) else {
            return;
        };
        if let Ok(domain) = conn.lookup_domain_by_name(name) {
            if domain.is_active().unwrap_or(false) {
                let _ = domain.destroy();
            }
            // A plain undefine is refused for a guest with snapshots or NVRAM.
            let _ = domain.undefine_flags(
                sys::VIR_DOMAIN_UNDEFINE_SNAPSHOTS_METADATA
                    | sys::VIR_DOMAIN_UNDEFINE_MANAGED_SAVE
                    | sys::VIR_DOMAIN_UNDEFINE_NVRAM,
            );
        }
        let disk = std::path::Path::new(disk_path);
        // Whatever the pool is called, and also where root owns the file.
        if let Ok(volume) = conn.lookup_storage_vol_by_path(disk_path) {
            let _ = volume.delete(0);
        }
        // External snapshots put `<disk>.<snapshot>` next to the disk.
        if name.starts_with("veyron-phase") && disk_path.contains(name) {
            for entry in disk
                .parent()
                .and_then(|dir| std::fs::read_dir(dir).ok())
                .into_iter()
                .flatten()
                .flatten()
            {
                if entry.path().file_stem() == disk.file_stem() {
                    let _ = std::fs::remove_file(entry.path());
                }
            }
        }
    }

    /// Removes a test VM when an assertion fails before the test's own cleanup.
    struct CleanupOnPanic {
        name: String,
        disk_path: String,
    }

    impl CleanupOnPanic {
        fn new(name: &str, disk_path: &str) -> Self {
            Self {
                name: name.into(),
                disk_path: disk_path.into(),
            }
        }
    }

    impl Drop for CleanupOnPanic {
        fn drop(&mut self) {
            if std::thread::panicking() {
                cleanup_created_vm("qemu:///session", &self.name, &self.disk_path);
            }
        }
    }

    #[test]
    fn session_reads_continue_while_a_change_is_running() {
        let Some(backend) = live("qemu:///session") else {
            return;
        };
        let change = backend.changes.lock().unwrap();
        std::thread::scope(|scope| {
            let (done, finished) = std::sync::mpsc::channel();
            let backend = &backend;
            scope.spawn(move || {
                // Reconnecting must not interrupt operations in progress.
                backend.connect("qemu:///session").unwrap();
                assert!(matches!(backend.readiness(), BackendReadiness::Ready));
                backend.list_vms().unwrap();
                let _ = done.send(());
            });
            let result = finished.recv_timeout(std::time::Duration::from_secs(10));
            drop(change);
            result.expect("reads waited for the running change");
        });
    }

    /// A libvirt daemon of its own, so that the test can restart it.
    struct Daemon {
        dir: std::path::PathBuf,
        process: std::process::Child,
    }

    impl Daemon {
        fn start(dir: &std::path::Path) -> Option<Self> {
            let config = dir.join("libvirtd.conf");
            std::fs::write(
                &config,
                format!("unix_sock_dir = \"{}\"\n", dir.join("run").display()),
            )
            .ok()?;
            let process = std::process::Command::new("libvirtd")
                .arg("--config")
                .arg(&config)
                .env("XDG_RUNTIME_DIR", dir.join("run"))
                .env("XDG_CONFIG_HOME", dir.join("config"))
                .env("XDG_CACHE_HOME", dir.join("cache"))
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .ok()?;
            let daemon = Self {
                dir: dir.into(),
                process,
            };
            for _ in 0..200 {
                if daemon.sockets().next().is_some() {
                    return Some(daemon);
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            None
        }

        fn sockets(&self) -> impl Iterator<Item = std::path::PathBuf> {
            [
                self.dir.join("run/libvirt-sock"),
                self.dir.join("run/libvirt/libvirt-sock"),
            ]
            .into_iter()
            .filter(|path| std::os::unix::net::UnixStream::connect(path).is_ok())
        }
    }

    impl Drop for Daemon {
        fn drop(&mut self) {
            let _ = self.process.kill();
            let _ = self.process.wait();
        }
    }

    #[test]
    fn session_a_restarted_libvirt_is_connected_again() {
        if skip_integration() {
            return;
        }
        // Socket paths are limited to about 100 characters.
        let dir = std::path::PathBuf::from(format!("/tmp/veyron-daemon-{}", std::process::id()));
        for name in ["run", "config", "cache"] {
            std::fs::create_dir_all(dir.join(name)).unwrap();
        }
        let Some(daemon) = Daemon::start(&dir) else {
            let _ = std::fs::remove_dir_all(&dir);
            eprintln!("skipped: no libvirtd that can be started here");
            return;
        };
        let socket = daemon.sockets().next().unwrap();
        let uri = format!("qemu:///session?socket={}", socket.display());
        let hypervisor = LibvirtHypervisor::new();
        hypervisor.connect(&uri).expect("connect");
        let first = hypervisor.list_vms().expect("list");
        let old = hypervisor.lock().unwrap().conn.clone().unwrap();
        assert!(works(&old));
        drop(daemon);
        assert!(!works(&old), "a stopped daemon must be noticed");
        let gone = hypervisor.list_vms().expect_err("stopped");
        assert!(matches!(gone, Error::ConnectionFailed(_)), "{gone:?}");

        // The next operation works again without any action of the user.
        let daemon = Daemon::start(&dir).expect("start again");
        hypervisor.connect(&uri).expect("connect again");
        assert_eq!(hypervisor.list_vms().expect("list again"), first);
        drop(daemon);
        let daemon = Daemon::start(&dir).expect("start a third time");
        assert_eq!(hypervisor.list_vms().expect("without connecting"), first);
        drop(daemon);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
