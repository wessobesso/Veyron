//! Secure Boot keys of machines.
//!
//! The variables of a machine belong to the account that QEMU runs as, and in
//! `qemu:///system` nobody else can read them. Veyron reads and creates them
//! through libvirt, and never writes to an existing file:
//!
//! - A new machine gets a file with Microsoft's keys.
//! - For keys in an existing machine, Veyron reads its variables, adds the keys
//!   to the copy, and creates a new file beside the old one, which stays.
//!
//! The new file is read back and compared before the definition names it, and
//! deleted if the definition is not saved. A template with the same keys, for
//! libvirt to create the file again if it gets lost, is in
//! `$XDG_DATA_HOME/veyron/firmware`.

use std::fs;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use veyron_core::error::{Error, Result};
use veyron_core::secure_boot::SecureBootKeys;
use veyron_core::vm::config::FirmwareKind;
use veyron_core::vm::VmSettings;
use virt::connect::Connect;

use crate::error::map_virt_error;
use crate::file_access::Account;
use crate::firmware::{existing_nvram_path, find_firmware, FirmwareFiles};
use crate::host_fit::unescape;
use crate::portability::{first_loader, nvram_template};
use crate::settings_xml::{attr_of, first_element};
use crate::transfer::{self, NewFile};
use crate::varstore::VarStore;

/// Larger than any variable file of OVMF.
const LARGEST: u64 = 16 * 1024 * 1024;

pub(crate) fn template_dir() -> PathBuf {
    if cfg!(test) {
        return std::env::temp_dir().join("veyron-test-firmware");
    }
    let set = |name| {
        std::env::var_os(name)
            .map(PathBuf::from)
            .filter(|path: &PathBuf| path.is_absolute())
    };
    set("XDG_DATA_HOME")
        .or_else(|| set("HOME").map(|home| home.join(".local/share")))
        .unwrap_or_else(|| "/tmp".into())
        .join("veyron/firmware")
}

/// Whether a template is one that Veyron prepared, not a distribution's.
pub(crate) fn is_own_template(path: &Path) -> bool {
    path.starts_with(template_dir())
}

fn read_file(path: &Path) -> Result<Vec<u8>> {
    let failed = |error: std::io::Error| {
        Error::Hypervisor(format!("could not read {}: {error}", path.display()))
    };
    if fs::metadata(path).map_err(failed)?.len() > LARGEST {
        return Err(Error::InvalidConfig(format!(
            "{} is too large for UEFI variables",
            path.display()
        )));
    }
    fs::read(path).map_err(failed)
}

/// Whether a variable file contains keys. `None` if it cannot be read.
pub(crate) fn file_has_keys(path: &Path) -> Option<bool> {
    let store = VarStore::parse(read_file(path).ok()?).ok()?;
    Some(store.has_keys())
}

/// A template with keys, made from the one that belongs to the firmware.
pub(crate) fn template_with_keys(template: &Path) -> Result<PathBuf> {
    let store = VarStore::parse(read_file(template)?)?;
    if store.has_keys() {
        return Ok(template.to_path_buf());
    }
    keep("microsoft-keys", &store.with_microsoft_keys()?)
}

/// Store a template under a name that depends on its contents, so that an
/// existing file never changes.
fn keep(name: &str, contents: &[u8]) -> Result<PathBuf> {
    use sha2::{Digest, Sha256};
    let dir = template_dir();
    let hash = Sha256::digest(contents)
        .iter()
        .take(8)
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    let path = dir.join(format!("{name}-{hash}_VARS.fd"));
    if fs::read(&path).is_ok_and(|present| present == contents) {
        return Ok(path);
    }
    let failed = |error: std::io::Error| {
        Error::Hypervisor(format!(
            "could not store the UEFI variables with Secure Boot keys in {}: {error}",
            dir.display()
        ))
    };
    fs::create_dir_all(&dir).map_err(failed)?;
    // Another thread or window may prepare the same file.
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let next = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let part = dir.join(format!(".{name}-{}-{next}.part", std::process::id()));
    let written = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&part)
        .and_then(|mut file| file.write_all(contents).and_then(|()| file.sync_all()))
        .and_then(|()| fs::rename(&part, &path));
    if written.is_err() {
        let _ = fs::remove_file(&part);
    }
    written.map_err(failed)?;
    Ok(path)
}

/// Whether the variable file of a machine exists. `None` if a folder on the
/// way hides that from this user.
fn exists(path: &Path) -> Option<bool> {
    path.try_exists().ok()
}

/// What the variables of a machine contain. Changes nothing.
pub(crate) fn keys_of(conn: &Connect, xml: &str) -> SecureBootKeys {
    find_keys(xml, |path| read_variables(conn, path, true))
}

fn find_keys(xml: &str, read: impl Fn(&Path) -> Result<Vec<u8>>) -> SecureBootKeys {
    let template = nvram_template(xml).map(|path| PathBuf::from(unescape(&path)));
    let from_template = || template.as_deref().and_then(file_has_keys);
    let path = existing_nvram_path(xml).map(|path| PathBuf::from(unescape(&path)));
    match path.as_deref().map(|path| (path, exists(path))) {
        // Created from the template at the first start.
        None | Some((_, Some(false))) => match from_template() {
            Some(true) => SecureBootKeys::Enrolled,
            Some(false) => SecureBootKeys::Missing,
            None => SecureBootKeys::Unknown,
        },
        Some((path, _)) => match read(path).and_then(VarStore::parse) {
            Ok(store) if !store.has_keys() => SecureBootKeys::Missing,
            Ok(store) if store.switched_off() => SecureBootKeys::SwitchedOff,
            Ok(_) => SecureBootKeys::Enrolled,
            Err(_) if from_template() == Some(true) => SecureBootKeys::Expected,
            Err(_) => SecureBootKeys::Unknown,
        },
    }
}

/// The firmware files of a machine after a change of its settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FirmwareChange {
    pub(crate) files: FirmwareFiles,
    pub(crate) nvram: String,
    /// For a file at `nvram` that has to be created first.
    pub(crate) contents: Option<Vec<u8>>,
}

/// Prepare a change of the firmware or of the keys. Nothing that the machine
/// uses at present is written.
pub(crate) fn prepare_change(
    conn: &Connect,
    xml: &str,
    original: &VmSettings,
    edited: &VmSettings,
    default_nvram: Option<String>,
) -> Result<Option<FirmwareChange>> {
    plan_change(xml, original, edited, default_nvram, |path| {
        read_variables(conn, path, false)
    })
}

fn plan_change(
    xml: &str,
    original: &VmSettings,
    edited: &VmSettings,
    default_nvram: Option<String>,
    read: impl Fn(&Path) -> Result<Vec<u8>>,
) -> Result<Option<FirmwareChange>> {
    let kind = edited.system.firmware;
    let secure = kind == FirmwareKind::UefiSecureBoot;
    let switched = original.system.firmware != kind;
    let enroll = secure && edited.system.enroll_secure_boot_keys;
    if kind == FirmwareKind::Bios || !(switched || enroll) {
        return Ok(None);
    }
    require_plain_variables(xml)?;
    let nvram = existing_nvram_path(xml)
        .map(|path| unescape(&path))
        .or(default_nvram)
        .ok_or_else(|| {
            Error::InvalidConfig(
                "UEFI needs a place for its variables, and the machine has no disk to put them beside"
                    .into(),
            )
        })?;
    let path = Path::new(&nvram);
    let present = exists(path) != Some(false);
    let current = nvram_template(xml)
        .map(|template| PathBuf::from(unescape(&template)))
        .filter(|template| template.is_file());
    let size = |path: &Path| fs::metadata(path).map(|facts| facts.len()).ok();
    let size =
        if present { size(path) } else { None }.or_else(|| current.as_deref().and_then(size));
    if present && switched && size.is_none() {
        return Err(Error::PermissionDenied(format!(
            "your user cannot see the UEFI variables {nvram}, so Veyron cannot tell which firmware they fit. The machine is left unchanged"
        )));
    }
    let mut files = if switched {
        find_firmware(secure, size)?
    } else {
        // Only keys are added. The firmware stays exactly the same.
        let loader = first_loader(xml).map(|path| PathBuf::from(unescape(&path)));
        let vars_template = match &current {
            Some(template) => template.clone(),
            None => find_firmware(true, size)?.vars_template,
        };
        FirmwareFiles {
            loader: loader
                .ok_or_else(|| Error::InvalidConfig("the machine names no UEFI firmware".into()))?,
            vars_template,
            secure_boot: true,
        }
    };

    if !present {
        // Never started. A template that holds the variables of this machine
        // stays in use.
        if let Some(own) = current.filter(|template| is_own_template(template)) {
            files.vars_template = own;
        }
        if secure {
            files.vars_template = template_with_keys(&files.vars_template)?;
        }
        let contents = new_variables(&files)?;
        return Ok(Some(FirmwareChange {
            files,
            nvram,
            contents,
        }));
    }
    if !enroll {
        // The template tells later what the file was created from.
        files.vars_template = current.unwrap_or(files.vars_template);
        return Ok(Some(FirmwareChange {
            files,
            nvram,
            contents: None,
        }));
    }
    let store = VarStore::parse(read(path)?)?;
    let contents = store.with_microsoft_keys()?;
    if !VarStore::parse(contents.clone())?.keeps(&store) {
        return Err(Error::Hypervisor(
            "the copy of the UEFI variables is not complete. Nothing was changed".into(),
        ));
    }
    files.vars_template = template_with_keys(&files.vars_template)?;
    Ok(Some(FirmwareChange {
        files,
        contents: Some(contents),
        nvram: free_name(path)?.display().to_string(),
    }))
}

/// Read the variables of a machine, through libvirt if they belong to it.
fn read_variables(conn: &Connect, path: &Path, look: bool) -> Result<Vec<u8>> {
    if transfer::is_readable(path) {
        return read_file(path);
    }
    transfer::read_small(conn, path, LARGEST, look)
}

/// Create the variable file of a machine and verify it.
///
/// `domain` is the definition that will use it. The file is deleted again
/// unless the caller keeps it.
pub(crate) fn place(conn: &Connect, domain: &str, path: &str, contents: &[u8]) -> Result<NewFile> {
    let store = VarStore::parse(contents.to_vec())?;
    if !store.has_keys() || store.switched_off() {
        return Err(Error::Hypervisor(
            "the new UEFI variables do not switch Secure Boot on. Nothing was changed".into(),
        ));
    }
    let owner = if conn.uri().is_ok_and(|uri| uri.contains("/session")) {
        None
    } else {
        let capabilities = conn
            .capabilities()
            .map_err(|error| map_virt_error(error, "read the capabilities of the host"))?;
        Account::of(&capabilities, domain).map(|account| account.ids())
    };
    NewFile::create(conn, Path::new(path), contents, owner)
}

/// Whether libvirt stored the files of a change in the definition.
pub(crate) fn is_stored(xml: &str, change: &FirmwareChange) -> bool {
    existing_nvram_path(xml).is_some_and(|path| unescape(&path) == change.nvram)
        && first_loader(xml).is_some_and(|path| Path::new(&unescape(&path)) == change.files.loader)
}

/// The contents for the variable file of a new machine with Secure Boot.
pub(crate) fn new_variables(files: &FirmwareFiles) -> Result<Option<Vec<u8>>> {
    files
        .secure_boot
        .then(|| read_file(&files.vars_template))
        .transpose()
}

/// A name beside the present file that is not used yet.
fn free_name(path: &Path) -> Result<PathBuf> {
    let stem = path
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_else(|| "guest_VARS".into());
    let stem = stem.strip_suffix("_VARS").unwrap_or(&stem);
    (1..100)
        .map(|number| {
            let number = if number == 1 {
                String::new()
            } else {
                format!("-{number}")
            };
            path.with_file_name(format!("{stem}-secureboot{number}_VARS.fd"))
        })
        .find(|name| exists(name) == Some(false))
        .ok_or_else(|| {
            Error::PermissionDenied(format!(
                "Veyron cannot find a free name beside {} for the variables with keys. The machine is left unchanged",
                path.display()
            ))
        })
}

/// Refuse variables that Veyron would have to convert.
fn require_plain_variables(xml: &str) -> Result<()> {
    let Some(nvram) = first_element(xml, "nvram") else {
        return Ok(());
    };
    let format = attr_of(nvram, "format");
    if attr_of(nvram, "type").is_some_and(|kind| kind != "file")
        || nvram.contains("<source")
        || format.is_some_and(|format| format != "raw")
    {
        return Err(Error::InvalidConfig(
            "the UEFI variables of this machine are not a plain file, so Veyron does not change its firmware".into(),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings_xml::{apply_settings, parse_settings};
    use crate::varstore::tests::{empty_store, used_store};
    use veyron_core::ids::VmId;

    const ID: &str = "5ec0b007-0000-4000-8000-000000000001";

    fn find_keys_in(xml: &str) -> SecureBootKeys {
        find_keys(xml, read_file)
    }

    struct Machine {
        dir: PathBuf,
        xml: String,
    }

    impl Machine {
        /// A machine as libvirt returns it, with its own firmware description.
        fn new(name: &str, secure: bool, vars: Option<&[u8]>) -> Self {
            let dir = std::env::temp_dir().join(format!("veyron-sb-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            let nvram = dir.join("guest_VARS.fd");
            if let Some(vars) = vars {
                fs::write(&nvram, vars).unwrap();
            }
            fs::write(dir.join("template.fd"), empty_store()).unwrap();
            let (yes, code) = if secure {
                ("yes", "OVMF_CODE.secboot.4m.fd")
            } else {
                ("no", "OVMF_CODE.4m.fd")
            };
            let xml = format!(
                "<domain type='kvm'>
  <name>guest</name>
  <uuid>{ID}</uuid>
  <memory unit='KiB'>4194304</memory>
  <vcpu>2</vcpu>
  <os firmware='efi'>
    <type arch='x86_64' machine='pc-q35-10.0'>hvm</type>
    <firmware>
      <feature enabled='no' name='enrolled-keys'/>
      <feature enabled='{yes}' name='secure-boot'/>
    </firmware>
    <loader readonly='yes' secure='{yes}' type='pflash' format='raw'>/usr/share/edk2/x64/{code}</loader>
    <nvram template='{0}/template.fd' templateFormat='raw' format='raw'>{0}/guest_VARS.fd</nvram>
    <boot dev='hd'/>
    <acpi>
      <table type='slic'>/tables/own.aml</table>
    </acpi>
  </os>
  <features>
    <acpi/>
    <smm state='off'/>
  </features>
  <devices>
    <disk type='file' device='disk'>
      <driver name='qemu' type='qcow2'/>
      <source file='{0}/guest.qcow2'/>
      <target dev='vda' bus='virtio'/>
    </disk>
    <tpm model='tpm-crb'>
      <backend type='emulator' version='2.0'/>
    </tpm>
    <hostdev mode='subsystem' type='pci' managed='yes'>
      <source><address domain='0x0000' bus='0x01' slot='0x00' function='0x0'/></source>
    </hostdev>
  </devices>
  <qemu:commandline>
    <qemu:arg value='-acpitable'/>
    <qemu:arg value='file=/tables/nvpcf.aml'/>
  </qemu:commandline>
</domain>",
                dir.display()
            );
            Self { dir, xml }
        }

        fn nvram(&self) -> PathBuf {
            self.dir.join("guest_VARS.fd")
        }

        fn settings(&self) -> VmSettings {
            let mut settings = parse_settings(&self.xml, VmId::new(ID)).unwrap();
            settings.system.secure_boot_keys = find_keys_in(&self.xml);
            settings
        }

        /// Save a change, without libvirt. Returns the new definition.
        fn change(&self, edit: impl FnOnce(&mut VmSettings)) -> Result<String> {
            let original = self.settings();
            let mut edited = original.clone();
            edit(&mut edited);
            let change = plan_change(&self.xml, &original, &edited, None, read_file)?;
            if let Some((contents, change)) = change
                .as_ref()
                .and_then(|change| Some((change.contents.as_ref()?, change)))
            {
                assert!(!Path::new(&change.nvram).exists());
                fs::write(&change.nvram, contents).unwrap();
            }
            apply_settings(
                &self.xml,
                &original,
                &edited,
                change.as_ref().map(|change| &change.files),
                change.as_ref().map(|change| change.nvram.as_str()),
                true,
            )
        }
    }

    impl Drop for Machine {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    fn installed() -> bool {
        [false, true]
            .iter()
            .all(|secure| find_firmware(*secure, Some(empty_store().len() as u64)).is_ok())
    }

    fn enable(settings: &mut VmSettings) {
        settings.system.firmware = FirmwareKind::UefiSecureBoot;
    }

    fn enable_with_keys(settings: &mut VmSettings) {
        enable(settings);
        settings.system.enroll_secure_boot_keys = true;
    }

    /// What must survive every change of the firmware.
    fn assert_rest_is_kept(xml: &str) {
        for part in [
            "own.aml",
            "guest.qcow2",
            "<tpm model='tpm-crb'>",
            "bus='0x01'",
            "<boot dev='hd'/>",
            "<qemu:arg value='file=/tables/nvpcf.aml'/>",
        ] {
            assert!(xml.contains(part), "{part} is missing in {xml}");
        }
        // Would contradict the files that are named now.
        assert!(!xml.contains("firmware='efi'") && !xml.contains("<feature "));
    }

    #[test]
    fn a_new_machine_gets_a_template_with_keys() {
        let dir = std::env::temp_dir().join(format!("veyron-sb-new-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let plain = dir.join("vars.fd");
        fs::write(&plain, empty_store()).unwrap();
        let keyed = template_with_keys(&plain).unwrap();
        assert!(is_own_template(&keyed));
        assert_eq!(file_has_keys(&keyed), Some(true));
        assert_eq!(fs::read(&plain).unwrap(), empty_store(), "not written to");
        // A template that has keys is used as it is.
        assert_eq!(template_with_keys(&keyed).unwrap(), keyed);
        fs::write(&plain, b"broken").unwrap();
        assert!(template_with_keys(&plain).is_err());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn enrolling_keys_leaves_the_present_file_alone() {
        if !installed() {
            return;
        }
        let machine = Machine::new("enroll", false, Some(&used_store()));
        assert_eq!(
            machine.settings().system.secure_boot_keys,
            SecureBootKeys::Missing
        );
        let xml = machine.change(enable_with_keys).unwrap();
        assert_rest_is_kept(&xml);
        assert!(xml.contains("secure='yes'") && xml.contains("<smm state='on'/>"));
        let nvram = existing_nvram_path(&xml).unwrap();
        assert!(nvram.ends_with("/guest-secureboot_VARS.fd"), "{nvram}");
        assert_eq!(find_keys_in(&xml), SecureBootKeys::Enrolled);
        let contents = fs::read(&nvram).unwrap();
        let entry = b"windows boot manager";
        assert!(contents.windows(entry.len()).any(|part| part == entry));
        assert_eq!(fs::read(machine.nvram()).unwrap(), used_store());
    }

    #[test]
    fn keys_can_be_added_where_secure_boot_is_already_on() {
        // The usual state on Arch: capable firmware, but no keys.
        let machine = Machine::new("inactive", true, Some(&used_store()));
        assert_eq!(
            machine.settings().system.secure_boot_keys,
            SecureBootKeys::Missing
        );
        let xml = machine
            .change(|edited| edited.system.enroll_secure_boot_keys = true)
            .unwrap();
        assert_rest_is_kept(&xml);
        assert!(xml.contains("/usr/share/edk2/x64/OVMF_CODE.secboot.4m.fd</loader>"));
        assert_eq!(find_keys_in(&xml), SecureBootKeys::Enrolled);
        assert_eq!(fs::read(machine.nvram()).unwrap(), used_store());
    }

    #[test]
    fn switching_secure_boot_keeps_the_variables_in_place() {
        if !installed() {
            return;
        }
        let machine = Machine::new("on", false, Some(&used_store()));
        let xml = machine.change(enable).unwrap();
        assert_rest_is_kept(&xml);
        assert_eq!(existing_nvram_path(&xml), existing_nvram_path(&machine.xml));
        assert_eq!(
            find_keys_in(&xml),
            SecureBootKeys::Missing,
            "nothing is claimed"
        );
        assert_eq!(fs::read(machine.nvram()).unwrap(), used_store());

        let keyed = VarStore::parse(used_store())
            .unwrap()
            .with_microsoft_keys()
            .unwrap();
        let machine = Machine::new("off", true, Some(&keyed));
        assert_eq!(
            machine.settings().system.secure_boot_keys,
            SecureBootKeys::Enrolled
        );
        let xml = machine
            .change(|edited| edited.system.firmware = FirmwareKind::Uefi)
            .unwrap();
        assert_rest_is_kept(&xml);
        assert!(xml.contains("secure='no'"));
        assert_eq!(existing_nvram_path(&xml), existing_nvram_path(&machine.xml));
        assert_eq!(fs::read(machine.nvram()).unwrap(), keyed, "keys stay");
    }

    #[test]
    fn a_machine_that_never_started_gets_keys_in_its_own_file() {
        if !installed() {
            return;
        }
        let machine = Machine::new("unused", false, None);
        let xml = machine.change(enable).unwrap();
        assert_eq!(existing_nvram_path(&xml), existing_nvram_path(&machine.xml));
        assert_eq!(find_keys_in(&xml), SecureBootKeys::Enrolled);
    }

    #[test]
    fn own_keys_are_never_replaced() {
        let keyed = VarStore::parse(used_store())
            .unwrap()
            .with_microsoft_keys()
            .unwrap();
        let machine = Machine::new("own", true, Some(&keyed));
        let change = machine.change(|edited| edited.system.enroll_secure_boot_keys = true);
        assert!(matches!(change, Err(Error::InvalidState(_))));
        assert_eq!(fs::read(machine.nvram()).unwrap(), keyed);
    }

    #[test]
    fn variables_of_other_firmware_are_refused() {
        let machine = Machine::new("size", false, Some(&[0; 4096]));
        assert!(machine.change(enable).is_err());
        assert_eq!(
            machine.settings().system.secure_boot_keys,
            SecureBootKeys::Unknown
        );
        let mut other = Machine::new("format", false, Some(&used_store()));
        other.xml = other.xml.replace(" format='raw'>", " format='qcow2'>");
        assert!(other.change(enable).is_err());
    }

    #[test]
    fn legacy_bios_and_unrelated_changes_need_no_firmware_files() {
        let machine = Machine::new("bios", false, Some(&used_store()));
        let original = machine.settings();
        let mut edited = original.clone();
        edited.general.description = "changed".into();
        let plan =
            |edited: &VmSettings| plan_change(&machine.xml, &original, edited, None, read_file);
        assert_eq!(plan(&edited).unwrap(), None);
        edited.system.firmware = FirmwareKind::Bios;
        assert_eq!(plan(&edited).unwrap(), None);
        let mut edited = original.clone();
        edited.system.firmware = FirmwareKind::Bios;
        edited.advanced.tpm.enabled = false;
        let xml = apply_settings(&machine.xml, &original, &edited, None, None, true).unwrap();
        assert!(!xml.contains("<loader") && !xml.contains("<nvram") && !xml.contains("firmware"));
        assert!(xml.contains("own.aml"));
        assert_eq!(fs::read(machine.nvram()).unwrap(), used_store());
    }
}
