//! The UEFI variables of a machine, as EDK II (OVMF) stores them in a file.
//!
//! Secure Boot needs more than firmware that supports it. The firmware checks
//! signatures only once a platform key is stored in the variables; without one
//! it stays in "setup mode" and starts everything. Arch's OVMF has no template
//! with keys, so Veyron adds them itself.
//!
//! Layout: a firmware volume header, a variable store header, and then one
//! record after another. A record is a header, the name in UTF-16, and the
//! data. A record is replaced by marking it deleted and appending a new one.
//! See `MdeModulePkg/Include/Guid/VariableFormat.h` of EDK II.

use sha2::{Digest, Sha256};
use veyron_core::error::{Error, Result};

type Guid = [u8; 16];

/// `aaf32c78-947b-439a-a180-2e144ec37792`, authenticated variables.
const STORE: Guid = guid(
    0xaaf3_2c78,
    0x947b,
    0x439a,
    [0xa1, 0x80, 0x2e, 0x14, 0x4e, 0xc3, 0x77, 0x92],
);
const GLOBAL: Guid = guid(
    0x8be4_df61,
    0x93ca,
    0x11d2,
    [0xaa, 0x0d, 0x00, 0xe0, 0x98, 0x03, 0x2b, 0x8c],
);
const IMAGE_SECURITY: Guid = guid(
    0xd719_b2cb,
    0x3d3a,
    0x4596,
    [0xa3, 0xbc, 0xda, 0xd0, 0x0e, 0x67, 0x65, 0x6f],
);
const SECURE_BOOT_ENABLE: Guid = guid(
    0xf0a3_0bc7,
    0xaf08,
    0x4556,
    [0x99, 0xc4, 0x00, 0x10, 0x09, 0xc9, 0x3a, 0x44],
);
const CUSTOM_MODE: Guid = guid(
    0xc076_ec0c,
    0x7028,
    0x4399,
    [0xa0, 0x72, 0x71, 0xee, 0x5c, 0x44, 0x8b, 0x9f],
);
const X509: Guid = guid(
    0xa5c0_59a1,
    0x94e4,
    0x4aa7,
    [0x87, 0xb5, 0xab, 0x15, 0x5c, 0x2b, 0xf0, 0x72],
);
const SHA256: Guid = guid(
    0xc1c4_1626,
    0x504c,
    0x4092,
    [0xac, 0xa9, 0x41, 0xf9, 0x36, 0x93, 0x43, 0x28],
);
/// The owner that Microsoft names for its certificates.
const MICROSOFT: Guid = guid(
    0x77fa_9abd,
    0x0359,
    0x4d32,
    [0xbd, 0x60, 0x28, 0xf4, 0xe7, 0x8f, 0x78, 0x4b],
);

const PK: &[u8] = include_bytes!("../assets/secure-boot/pk-windows-oem-devices.der");
const KEK: [&[u8]; 2] = [
    include_bytes!("../assets/secure-boot/kek-microsoft-2011.der"),
    include_bytes!("../assets/secure-boot/kek-microsoft-2023.der"),
];
const DB: [&[u8]; 5] = [
    include_bytes!("../assets/secure-boot/db-windows-production-2011.der"),
    include_bytes!("../assets/secure-boot/db-windows-uefi-2023.der"),
    include_bytes!("../assets/secure-boot/db-microsoft-uefi-2011.der"),
    include_bytes!("../assets/secure-boot/db-microsoft-uefi-2023.der"),
    include_bytes!("../assets/secure-boot/db-microsoft-option-rom-2023.der"),
];

const NON_VOLATILE: u32 = 1;
const BOOT_SERVICE: u32 = 2;
const RUNTIME: u32 = 4;
const TIME_AUTHENTICATED: u32 = 0x20;

const RECORD: usize = 60;
const START: u16 = 0x55aa;
/// A complete record.
const ADDED: u8 = 0x3f;
/// Still valid, unless a complete record with the same name follows.
const BEING_REPLACED: u8 = 0x3e;

const fn guid(first: u32, second: u16, third: u16, rest: [u8; 8]) -> Guid {
    let (a, b, c) = (
        first.to_le_bytes(),
        second.to_le_bytes(),
        third.to_le_bytes(),
    );
    [
        a[0], a[1], a[2], a[3], b[0], b[1], c[0], c[1], rest[0], rest[1], rest[2], rest[3],
        rest[4], rest[5], rest[6], rest[7],
    ]
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Variable {
    name: String,
    owner: Guid,
    data: Vec<u8>,
    /// The record as it is stored.
    raw: Vec<u8>,
}

impl Variable {
    fn is_switch(&self) -> bool {
        self.name == "SecureBootEnable" && self.owner == SECURE_BOOT_ENABLE
            || self.name == "CustomMode" && self.owner == CUSTOM_MODE
    }
}

/// The readable contents of a variable file.
#[derive(Debug, Clone)]
pub(crate) struct VarStore {
    file: Vec<u8>,
    first: usize,
    end: usize,
    variables: Vec<Variable>,
}

impl VarStore {
    pub(crate) fn parse(file: Vec<u8>) -> Result<Self> {
        let damaged =
            |what: &str| Error::InvalidConfig(format!("the UEFI variables cannot be read: {what}"));
        if file.get(40..44) != Some(b"_FVH") {
            return Err(damaged("this is not a variable file of OVMF"));
        }
        let store = usize::from(u16_at(&file, 48).unwrap_or_default());
        if file.get(store..store + 16) != Some(&STORE) {
            return Err(damaged("the variable store has an unknown format"));
        }
        let size = u32_at(&file, store + 16).unwrap_or_default() as usize;
        let first = store + 28;
        let end = store
            .checked_add(size)
            .filter(|end| *end <= file.len() && *end > first)
            .ok_or_else(|| damaged("the variable store is cut off"))?;

        let mut variables: Vec<(u8, Variable)> = Vec::new();
        let mut at = first;
        while at + RECORD <= end && u16_at(&file, at) == Some(START) {
            let state = file[at + 2];
            let name_size = u32_at(&file, at + 36).unwrap_or_default() as usize;
            let data_size = u32_at(&file, at + 40).unwrap_or_default() as usize;
            let name_at = at + RECORD;
            let data_at = name_at.saturating_add(name_size);
            let stop = data_at.saturating_add(data_size);
            if stop > end {
                return Err(damaged("a variable is cut off"));
            }
            if state == ADDED || state == BEING_REPLACED {
                let units = file[name_at..data_at]
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|pair| u16::from_le_bytes(*pair))
                    .take_while(|unit| *unit != 0)
                    .collect::<Vec<_>>();
                let mut owner = [0; 16];
                owner.copy_from_slice(&file[at + 44..at + 60]);
                variables.push((
                    state,
                    Variable {
                        name: String::from_utf16_lossy(&units),
                        owner,
                        data: file[data_at..stop].to_vec(),
                        raw: file[at..stop].to_vec(),
                    },
                ));
            }
            at = stop.next_multiple_of(4);
        }
        if at + 2 <= end && !matches!(u16_at(&file, at), Some(0xffff | START)) {
            return Err(damaged("the list of variables is damaged"));
        }
        let complete = variables
            .iter()
            .filter(|(state, _)| *state == ADDED)
            .map(|(_, variable)| (variable.name.clone(), variable.owner))
            .collect::<Vec<_>>();
        let variables = variables
            .into_iter()
            .filter(|(state, variable)| {
                *state == ADDED || !complete.contains(&(variable.name.clone(), variable.owner))
            })
            .map(|(_, variable)| variable)
            .collect();
        Ok(Self {
            file,
            first,
            end,
            variables,
        })
    }

    fn get(&self, name: &str, owner: &Guid) -> Option<&[u8]> {
        self.variables
            .iter()
            .find(|variable| variable.name == name && variable.owner == *owner)
            .map(|variable| variable.data.as_slice())
    }

    /// Whether a platform key exists. Without one Secure Boot is not active.
    pub(crate) fn has_keys(&self) -> bool {
        self.get("PK", &GLOBAL).is_some_and(|data| !data.is_empty())
    }

    /// Whether every variable of `other` is still here, except the switches of
    /// Secure Boot itself.
    pub(crate) fn keeps(&self, other: &Self) -> bool {
        other
            .variables
            .iter()
            .filter(|variable| !variable.is_switch())
            .all(|variable| self.variables.contains(variable))
    }

    /// Whether Secure Boot was switched off in the firmware's own menu.
    pub(crate) fn switched_off(&self) -> bool {
        self.get("SecureBootEnable", &SECURE_BOOT_ENABLE)
            .is_some_and(|data| data == [0])
    }

    /// The same variables with Microsoft's keys, as a new file.
    ///
    /// Everything else stays: boot entries, settings, and a list of revoked
    /// signatures. Existing keys are never replaced.
    pub(crate) fn with_microsoft_keys(&self) -> Result<Vec<u8>> {
        if self.has_keys()
            || self.get("KEK", &GLOBAL).is_some()
            || self.get("db", &IMAGE_SECURITY).is_some()
        {
            return Err(Error::InvalidState(
                "the UEFI variables already contain Secure Boot keys, which are never replaced"
                    .into(),
            ));
        }
        let mut added = vec![
            record("PK", &GLOBAL, true, &certificates(&[PK])),
            record("KEK", &GLOBAL, true, &certificates(&KEK)),
            record("db", &IMAGE_SECURITY, true, &certificates(&DB)),
            record("SecureBootEnable", &SECURE_BOOT_ENABLE, false, &[1]),
            record("CustomMode", &CUSTOM_MODE, false, &[0]),
        ];
        if self.get("dbx", &IMAGE_SECURITY).is_none() {
            // The list of revoked signatures must exist for the guest to
            // extend it. It starts with the hash of nothing, as in EDK II.
            let nothing = signatures(&SHA256, Sha256::digest([]).as_slice());
            added.push(record("dbx", &IMAGE_SECURITY, true, &nothing));
        }
        let kept = self.variables.iter().filter(|it| !it.is_switch());

        let mut file = self.file.clone();
        file[self.first..self.end].fill(0xff);
        let mut at = self.first;
        for raw in kept.map(|variable| &variable.raw).chain(&added) {
            let stop = at + raw.len();
            if stop > self.end {
                return Err(Error::InvalidState(
                    "the UEFI variables have no room left for Secure Boot keys".into(),
                ));
            }
            file[at..stop].copy_from_slice(raw);
            at = stop.next_multiple_of(4);
        }
        Ok(file)
    }
}

fn record(name: &str, owner: &Guid, authenticated: bool, data: &[u8]) -> Vec<u8> {
    let name = name
        .encode_utf16()
        .chain([0])
        .flat_map(u16::to_le_bytes)
        .collect::<Vec<_>>();
    let mut attributes = NON_VOLATILE | BOOT_SERVICE;
    let mut time = [0; 16];
    if authenticated {
        attributes |= RUNTIME | TIME_AUTHENTICATED;
        // 2010-01-01. An update must be newer than what it replaces.
        time[..4].copy_from_slice(&[0xda, 0x07, 1, 1]);
    }
    let mut raw = Vec::with_capacity(RECORD + name.len() + data.len());
    raw.extend(START.to_le_bytes());
    raw.extend([ADDED, 0]);
    raw.extend(attributes.to_le_bytes());
    raw.extend(0_u64.to_le_bytes());
    raw.extend(time);
    raw.extend(0_u32.to_le_bytes());
    raw.extend((name.len() as u32).to_le_bytes());
    raw.extend((data.len() as u32).to_le_bytes());
    raw.extend(owner);
    raw.extend(name);
    raw.extend(data);
    raw
}

fn certificates(list: &[&[u8]]) -> Vec<u8> {
    list.iter()
        .flat_map(|certificate| signatures(&X509, certificate))
        .collect()
}

/// An `EFI_SIGNATURE_LIST` with one entry.
fn signatures(kind: &Guid, data: &[u8]) -> Vec<u8> {
    let entry = 16 + data.len() as u32;
    let mut list = kind.to_vec();
    list.extend((28 + entry).to_le_bytes());
    list.extend(0_u32.to_le_bytes());
    list.extend(entry.to_le_bytes());
    list.extend(MICROSOFT);
    list.extend(data);
    list
}

fn u16_at(bytes: &[u8], at: usize) -> Option<u16> {
    let found = bytes.get(at..at + 2)?;
    Some(u16::from_le_bytes([found[0], found[1]]))
}

fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    let found = bytes.get(at..at + 4)?;
    Some(u32::from_le_bytes([found[0], found[1], found[2], found[3]]))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// An empty variable file with the layout of OVMF's 4 MB build.
    pub(crate) fn empty_store() -> Vec<u8> {
        let mut file = vec![0xff; 540_672];
        file[..0x64].fill(0);
        file[16..32].copy_from_slice(&guid(
            0xfff1_2b8d,
            0x7696,
            0x4c8b,
            [0xa9, 0x85, 0x27, 0x47, 0x07, 0x5b, 0x4f, 0x50],
        ));
        file[32..40].copy_from_slice(&0x8_4000_u64.to_le_bytes());
        file[40..44].copy_from_slice(b"_FVH");
        file[48..50].copy_from_slice(&0x48_u16.to_le_bytes());
        file[0x48..0x58].copy_from_slice(&STORE);
        file[0x58..0x5c].copy_from_slice(&0x3_ffb8_u32.to_le_bytes());
        file[0x5c..0x5e].copy_from_slice(&[0x5a, 0xfe]);
        file
    }

    /// `empty_store` with these variables.
    fn store_with(records: &[Vec<u8>]) -> Vec<u8> {
        let mut file = empty_store();
        let mut at = 0x64;
        for raw in records {
            file[at..at + raw.len()].copy_from_slice(raw);
            at = (at + raw.len()).next_multiple_of(4);
        }
        file
    }

    /// A store as a machine leaves it after a start without keys.
    pub(crate) fn used_store() -> Vec<u8> {
        let mut old = record("Boot0000", &GLOBAL, false, b"old entry");
        old[2] = 0x3c;
        store_with(&[
            old,
            record("Boot0000", &GLOBAL, false, b"windows boot manager"),
            record("CustomMode", &CUSTOM_MODE, false, &[0]),
            record("BootOrder", &GLOBAL, false, &[0, 0]),
        ])
    }

    /// Let another program read the result: `virt-fw-vars` of virt-firmware,
    /// from the path or `VEYRON_VIRT_FW_VARS`. Skipped where it is missing.
    pub(crate) fn check_with_virt_fw_vars(contents: &[u8]) {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let file = std::env::temp_dir().join(format!(
            "veyron-fw-vars-{}-{}.fd",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::write(&file, contents).unwrap();
        let program = std::env::var_os("VEYRON_VIRT_FW_VARS").unwrap_or("virt-fw-vars".into());
        let output = std::process::Command::new(&program)
            .arg("-i")
            .arg(&file)
            .args(["-p", "-v"])
            .output();
        std::fs::remove_file(&file).unwrap();
        let Ok(output) = output else {
            eprintln!("skipped: virt-fw-vars is not installed");
            return;
        };
        let text = String::from_utf8_lossy(&output.stdout);
        let errors = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{text}{errors}");
        for part in [
            "name=PK ",
            "name=KEK ",
            "name=db ",
            "name=dbx ",
            "CN=Windows OEM Devices PK",
            "CN=Microsoft Corporation KEK 2K CA 2023",
            "CN=Microsoft Windows Production PCA 2011",
            "CN=Windows UEFI CA 2023",
            "CN=Microsoft UEFI CA 2023",
        ] {
            assert!(text.contains(part), "{part} is missing in {text}");
        }
        let switch = text.split("name=SecureBootEnable ").nth(1).unwrap();
        assert!(switch.lines().nth(1).unwrap().contains("ON"), "{switch}");
    }

    #[test]
    fn a_new_store_gets_all_keys_and_secure_boot_is_on() {
        let empty = VarStore::parse(empty_store()).unwrap();
        assert!(!empty.has_keys());
        let file = empty.with_microsoft_keys().unwrap();
        assert_eq!(file.len(), 540_672);
        check_with_virt_fw_vars(&file);
        let store = VarStore::parse(file).unwrap();
        assert!(store.has_keys());
        assert!(!store.switched_off());
        assert_eq!(store.get("PK", &GLOBAL).unwrap().len(), 44 + PK.len());
        let db = store.get("db", &IMAGE_SECURITY).unwrap();
        assert_eq!(db.len(), DB.iter().map(|der| 44 + der.len()).sum::<usize>());
        assert_eq!(store.get("KEK", &GLOBAL).unwrap()[..16], X509);
        assert!(store.get("dbx", &IMAGE_SECURITY).is_some());
    }

    #[test]
    fn adding_keys_keeps_the_boot_entries() {
        let before = VarStore::parse(used_store()).unwrap();
        let after = VarStore::parse(before.with_microsoft_keys().unwrap()).unwrap();
        assert_eq!(
            after.get("Boot0000", &GLOBAL),
            Some(&b"windows boot manager"[..])
        );
        assert_eq!(after.get("BootOrder", &GLOBAL), Some(&[0, 0][..]));
        assert_eq!(after.get("CustomMode", &CUSTOM_MODE), Some(&[0][..]));
        assert_eq!(after.variables.len(), 2 + 6);
        assert!(after.keeps(&before) && !before.keeps(&after));
        // What follows the variables belongs to the firmware.
        assert_eq!(before.file[before.end..], after.file[after.end..]);
        assert_eq!(before.file[..before.first], after.file[..after.first]);
    }

    #[test]
    fn existing_keys_are_never_replaced() {
        for (name, owner) in [("PK", GLOBAL), ("KEK", GLOBAL), ("db", IMAGE_SECURITY)] {
            let own = store_with(&[record(name, &owner, true, b"own key")]);
            let store = VarStore::parse(own).unwrap();
            assert!(matches!(
                store.with_microsoft_keys(),
                Err(Error::InvalidState(_))
            ));
        }
        let revoked = store_with(&[record("dbx", &IMAGE_SECURITY, true, b"own list")]);
        let file = VarStore::parse(revoked).unwrap().with_microsoft_keys();
        let store = VarStore::parse(file.unwrap()).unwrap();
        assert_eq!(store.get("dbx", &IMAGE_SECURITY), Some(&b"own list"[..]));
    }

    #[test]
    fn a_full_store_is_refused() {
        let filler = record("Filler", &GLOBAL, false, &vec![1; 0x3_f000]);
        let store = VarStore::parse(store_with(&[filler])).unwrap();
        assert!(store.with_microsoft_keys().is_err());
    }

    #[test]
    fn the_switch_of_the_firmware_menu_is_recognized() {
        let store = store_with(&[
            record("PK", &GLOBAL, true, b"own key"),
            record("SecureBootEnable", &SECURE_BOOT_ENABLE, false, &[0]),
        ]);
        let store = VarStore::parse(store).unwrap();
        assert!(store.has_keys() && store.switched_off());
    }

    #[test]
    fn damaged_files_are_refused() {
        assert!(VarStore::parse(Vec::new()).is_err());
        assert!(VarStore::parse(b"short".to_vec()).is_err());
        assert!(VarStore::parse(vec![0; 540_672]).is_err());
        let mut cut = empty_store();
        cut.truncate(0x1000);
        assert!(VarStore::parse(cut).is_err());
        let mut long = used_store();
        long[0x64 + 40..0x64 + 44].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(VarStore::parse(long).is_err());
        let mut garbage = empty_store();
        garbage[0x64] = 0x12;
        assert!(VarStore::parse(garbage).is_err());
    }
}
