//! Installation media of Windows, and the disc with its VirtIO drivers.
//!
//! Windows Setup has drivers for SATA and NVMe, but none for VirtIO. Without
//! one its list of disks is empty. The drivers are on the `virtio-win` disc,
//! with a folder for each controller and version, such as `viostor\w11\amd64`.
//!
//! Discs are only read here, and only their directories.

use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::error::{Error, Result};
use crate::vm::config::StorageControllerKind;
use crate::vm::VmCreateRequest;

/// Where the drivers are published. Only opened if the user asks for it.
pub const DOWNLOAD_PAGE: &str =
    "https://fedorapeople.org/groups/virt/virtio-win/direct-downloads/stable-virtio/";

const SECTOR: u64 = 2048;
const LARGEST_DIRECTORY: u64 = 1 << 20;

/// The driver that Windows needs for a disk controller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StorageDriver {
    /// A VirtIO block device.
    Viostor,
    /// A disk of a VirtIO SCSI controller.
    Vioscsi,
}

impl StorageDriver {
    /// `None` where Windows has a driver of its own.
    pub fn for_bus(bus: StorageControllerKind) -> Option<Self> {
        match bus {
            StorageControllerKind::Virtio => Some(Self::Viostor),
            StorageControllerKind::Scsi => Some(Self::Vioscsi),
            StorageControllerKind::Sata
            | StorageControllerKind::Ide
            | StorageControllerKind::Nvme => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Viostor => "viostor",
            Self::Vioscsi => "vioscsi",
        }
    }
}

/// The version of Windows, as far as the choice of a driver needs it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowsRelease {
    Windows11,
    Other,
}

impl WindowsRelease {
    /// From the operating system of a machine. `None` if it is not Windows.
    pub fn from_os(os_type: &str) -> Option<Self> {
        let os_type = os_type.trim().to_ascii_lowercase();
        if os_type == "windows 11" {
            Some(Self::Windows11)
        } else if os_type.starts_with("windows") {
            Some(Self::Other)
        } else {
            None
        }
    }

    /// The folders of the driver disc that fit, best first.
    fn folders(self) -> &'static [&'static str] {
        match self {
            Self::Windows11 => &["w11"],
            Self::Other => &[
                "w10", "w11", "2k25", "2k22", "2k19", "2k16", "w8.1", "w8", "w7",
            ],
        }
    }

    fn folder_name(self) -> &'static str {
        match self {
            Self::Windows11 => "w11",
            Self::Other => "(your version, such as w10)",
        }
    }
}

/// What a file is good for as a driver disc.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DriverDisc {
    /// It contains the driver. The label names its version.
    Ready(String),
    /// No file was chosen.
    None,
    Missing,
    /// Your user cannot open it.
    Unreadable(String),
    /// Shorter than the disc says, like a download that was interrupted.
    Incomplete,
    /// A driver disc without the driver for this controller and version.
    Lacks(String),
    /// Something else.
    NotDrivers,
}

impl DriverDisc {
    /// Look for the driver that `bus` needs, or for any storage driver if it
    /// needs none.
    pub fn check(path: &str, bus: StorageControllerKind, release: WindowsRelease) -> Self {
        let path = path.trim();
        if path.is_empty() {
            return Self::None;
        }
        let path = Path::new(path);
        match fs::metadata(path) {
            Ok(facts) if facts.is_file() => {}
            Ok(_) => return Self::NotDrivers,
            Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
                return Self::Unreadable(error.to_string())
            }
            Err(_) => return Self::Missing,
        }
        let mut disc = match Disc::open(path) {
            Ok(disc) => disc,
            Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
                return Self::Unreadable(error.to_string())
            }
            Err(_) => return Self::NotDrivers,
        };
        let known = [StorageDriver::Viostor, StorageDriver::Vioscsi];
        if !known.iter().any(|driver| disc.contains(&[driver.name()])) {
            return Self::NotDrivers;
        }
        if disc.length < disc.sectors * SECTOR {
            return Self::Incomplete;
        }
        let wanted = StorageDriver::for_bus(bus);
        let found = known
            .iter()
            .filter(|driver| wanted.is_none_or(|wanted| wanted == **driver))
            .any(|driver| {
                release.folders().iter().any(|folder| {
                    ["inf", "sys", "cat"].iter().all(|kind| {
                        let file = format!("{}.{kind}", driver.name());
                        disc.contains(&[driver.name(), folder, "amd64", &file])
                    })
                })
            });
        if found {
            Self::Ready(disc.label)
        } else {
            Self::Lacks(disc.label)
        }
    }

    pub fn is_ready(&self) -> bool {
        matches!(self, Self::Ready(_))
    }

    /// One or two sentences for the user.
    pub fn describe(&self, path: &str) -> String {
        let path = path.trim();
        match self {
            Self::Ready(label) => format!("Drivers available: {label} ({path})."),
            Self::None => "No driver disc was found on this computer. Download virtio-win.iso and choose Search again, or select the file with Browse.".into(),
            Self::Missing => format!("The driver disc {path} does not exist. It may have been moved or deleted."),
            Self::Unreadable(reason) => format!("The driver disc {path} cannot be read: {reason}. Choose a copy that belongs to you, for example in Downloads."),
            Self::Incomplete => format!("The driver disc {path} is incomplete. The download was probably interrupted. Download it again."),
            Self::Lacks(label) => format!("The disc {label} ({path}) has no driver for this version of Windows and this disk connection. Get a newer one."),
            Self::NotDrivers => format!("{path} is not a disc with VirtIO drivers for Windows."),
        }
    }
}

/// How to load the driver in Windows Setup. `None` if none is needed.
pub fn setup_steps(bus: StorageControllerKind, release: WindowsRelease) -> Option<String> {
    let driver = StorageDriver::for_bus(bus)?;
    Some(format!(
        "Windows Setup shows no disk until its driver is loaded: where Setup asks for the location, choose Load driver, then Browse, open the CD drive virtio-win, and select the folder {}\\{}\\amd64. The disk then appears.",
        driver.name(),
        release.folder_name()
    ))
}

/// What to do about the other devices, once a driver disc is attached.
pub fn network_steps(release: WindowsRelease) -> String {
    format!(
        "If Setup asks for a network, choose Install driver and the folder NetKVM\\{}\\amd64. In the finished Windows, run virtio-win-guest-tools.exe from the same disc. It installs the drivers for network, memory, and graphics, and the guest agent.",
        release.folder_name()
    )
}

/// Whether a file is installation media of Windows. Its discs say so in the
/// header that every system can read.
pub fn is_windows_disc(path: &str) -> bool {
    let path = Path::new(path.trim());
    path.is_file()
        && Disc::open(path).is_ok_and(|disc| {
            let label = disc.label.to_ascii_uppercase();
            disc.publisher.eq_ignore_ascii_case("MICROSOFT CORPORATION")
                || ["_X64FRE", "_X86FRE", "_X64CHK", "_A64FRE"]
                    .iter()
                    .any(|part| label.contains(part))
        })
}

/// A new Windows machine must be able to see its disk during the installation,
/// unless the user explicitly accepted that it cannot.
pub(crate) fn validate(request: &VmCreateRequest) -> Result<()> {
    let bus = request
        .config
        .disks
        .first()
        .map_or(StorageControllerKind::Virtio, |disk| disk.controller);
    let release = WindowsRelease::from_os(&request.config.os_type);
    if let Some(path) = request.driver_iso_path.as_deref() {
        crate::validate::validate_existing_file(path, "driver disc path")?;
        let disc = DriverDisc::check(path, bus, release.unwrap_or(WindowsRelease::Other));
        if !disc.is_ready() {
            return Err(Error::InvalidConfig(disc.describe(path)));
        }
        return Ok(());
    }
    let Some(driver) = StorageDriver::for_bus(bus) else {
        return Ok(());
    };
    let installs_windows = request
        .iso_path
        .as_deref()
        .is_some_and(|iso| release.is_some() || is_windows_disc(iso));
    if installs_windows && !request.accept_missing_drivers {
        return Err(Error::InvalidConfig(format!(
            "Windows Setup would not find the virtual disk: its driver {} is not on the installation media, and no driver disc is attached. Attach a driver disc, or use SATA",
            driver.name()
        )));
    }
    Ok(())
}

/// The newest usable driver disc on this computer.
///
/// Looks where distributions install it, beside the installation media, and in
/// the home folder.
pub fn find_driver_disc(
    installation_media: &str,
    bus: StorageControllerKind,
    release: WindowsRelease,
) -> Option<String> {
    let mut places = vec![
        (PathBuf::from("/usr/share/virtio-win"), 1),
        (PathBuf::from("/usr/share/virtio"), 1),
        (PathBuf::from("/var/lib/libvirt/images"), 1),
    ];
    let media = Path::new(installation_media.trim());
    if let Some(folder) = media.parent().filter(|_| media.is_absolute()) {
        places.push((folder.to_path_buf(), 1));
    }
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        places.push((home.join("Downloads"), 4));
        places.push((home, 3));
    }
    find_in(&places, bus, release)
}

fn find_in(
    places: &[(PathBuf, u32)],
    bus: StorageControllerKind,
    release: WindowsRelease,
) -> Option<String> {
    let mut found = Vec::new();
    for (folder, depth) in places {
        let Ok(facts) = fs::metadata(folder) else {
            continue;
        };
        // Each place has its own limit, so that a large one hides no other.
        let mut left = 4000;
        collect(folder, *depth, facts.dev(), &mut left, &mut found);
    }
    found.sort();
    found.dedup();
    found.reverse();
    found
        .into_iter()
        .filter_map(|(_, path)| path.into_os_string().into_string().ok())
        .find(|path| DriverDisc::check(path, bus, release).is_ready())
}

/// Files named like a driver disc. Stays on one file system, so that no
/// network folder is waited for, and follows no links to folders.
fn collect(
    folder: &Path,
    depth: u32,
    device: u64,
    left: &mut u32,
    found: &mut Vec<(SystemTime, PathBuf)>,
) {
    let Ok(entries) = fs::read_dir(folder) else {
        return;
    };
    let mut folders = Vec::new();
    for entry in entries.flatten() {
        if *left == 0 {
            return;
        }
        *left -= 1;
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() && depth > 1 && !name.starts_with('.') {
            folders.push(entry.path());
        } else if !kind.is_dir() && name.contains("virtio") && name.ends_with(".iso") {
            if let Ok(facts) = fs::metadata(entry.path()) {
                found.push((
                    facts.modified().unwrap_or(SystemTime::UNIX_EPOCH),
                    entry.path(),
                ));
            }
        }
    }
    for folder in folders {
        if fs::symlink_metadata(&folder).is_ok_and(|facts| facts.dev() == device) {
            collect(&folder, depth - 1, device, left, found);
        }
    }
}

/// The directories of an ISO 9660 image.
struct Disc {
    file: File,
    length: u64,
    label: String,
    publisher: String,
    sectors: u64,
    root: (u64, u64),
}

impl Disc {
    fn open(path: &Path) -> std::io::Result<Self> {
        let mut file = File::open(path)?;
        let length = file.metadata()?.len();
        let mut header = [0; SECTOR as usize];
        file.seek(SeekFrom::Start(16 * SECTOR))?;
        file.read_exact(&mut header)?;
        if header[0] != 1 || &header[1..6] != b"CD001" {
            return Err(std::io::ErrorKind::InvalidData.into());
        }
        let text = |range: std::ops::Range<usize>| {
            String::from_utf8_lossy(&header[range])
                .trim_matches([' ', '\0'])
                .to_string()
        };
        Ok(Self {
            length,
            label: text(40..72),
            publisher: text(318..446),
            sectors: number(&header[80..84]),
            root: (number(&header[158..162]), number(&header[166..170])),
            file,
        })
    }

    fn contains(&mut self, path: &[&str]) -> bool {
        let mut place = self.root;
        for (index, name) in path.iter().enumerate() {
            let Some((folder, next)) = self.find(place, name) else {
                return false;
            };
            if !folder && index + 1 < path.len() {
                return false;
            }
            place = next;
        }
        // An empty file is no driver.
        place.1 > 0
    }

    fn find(&mut self, (sector, size): (u64, u64), wanted: &str) -> Option<(bool, (u64, u64))> {
        if size > LARGEST_DIRECTORY {
            return None;
        }
        let mut records = vec![0; size as usize];
        self.file.seek(SeekFrom::Start(sector * SECTOR)).ok()?;
        self.file.read_exact(&mut records).ok()?;
        // A record never crosses a sector. A zero ends the sector.
        for sector in records.chunks(SECTOR as usize) {
            let mut rest = sector;
            while let Some(&length) = rest.first().filter(|length| **length >= 34) {
                let record = rest.get(..length as usize)?;
                let name = record.get(33..33 + record[32] as usize)?;
                let name = String::from_utf8_lossy(name);
                let name = name.split(';').next().unwrap_or_default();
                if name.trim_end_matches('.').eq_ignore_ascii_case(wanted) {
                    return Some((
                        record[25] & 2 != 0,
                        (number(&record[2..6]), number(&record[10..14])),
                    ));
                }
                rest = &rest[length as usize..];
            }
        }
        None
    }
}

fn number(bytes: &[u8]) -> u64 {
    bytes
        .iter()
        .rev()
        .fold(0, |value, byte| value << 8 | u64::from(*byte))
}

/// Small discs for the tests of all crates.
#[doc(hidden)]
pub mod samples {
    use std::collections::BTreeMap;

    /// An image with these files, given with `/` in their paths.
    pub fn disc(label: &str, publisher: &str, files: &[&str]) -> Vec<u8> {
        #[derive(Default)]
        struct Folder(BTreeMap<String, Option<Folder>>);
        let mut root = Folder::default();
        for file in files {
            let mut parts = file.split('/').peekable();
            let mut folder = &mut root;
            while let Some(part) = parts.next() {
                if parts.peek().is_none() {
                    folder.0.insert(part.into(), None);
                    break;
                }
                folder = folder
                    .0
                    .entry(part.into())
                    .or_insert_with(|| Some(Folder::default()))
                    .as_mut()
                    .expect("a folder");
            }
        }
        fn record(name: &[u8], folder: bool, sector: u32, size: u32) -> Vec<u8> {
            let mut record = vec![0; (33 + name.len()).next_multiple_of(2)];
            record[0] = record.len() as u8;
            record[2..6].copy_from_slice(&sector.to_le_bytes());
            record[10..14].copy_from_slice(&size.to_le_bytes());
            record[25] = if folder { 2 } else { 0 };
            record[32] = name.len() as u8;
            record[33..33 + name.len()].copy_from_slice(name);
            record
        }
        fn write(folder: &Folder, image: &mut Vec<u8>) -> u32 {
            let mut records = [record(&[0], true, 0, 2048), record(&[1], true, 0, 2048)].concat();
            for (name, inner) in &folder.0 {
                records.extend(match inner {
                    Some(inner) => record(name.as_bytes(), true, write(inner, image), 2048),
                    None => {
                        let sector = (image.len() / 2048) as u32;
                        image.extend([7; 2048]);
                        record(format!("{name};1").as_bytes(), false, sector, 2048)
                    }
                });
            }
            assert!(records.len() <= 2048, "too many files for a sample");
            records.resize(2048, 0);
            let sector = (image.len() / 2048) as u32;
            image.extend(records);
            sector
        }
        let mut image = vec![0; 18 * 2048];
        let sector = write(&root, &mut image);
        let sectors = (image.len() / 2048) as u32;
        let header = &mut image[16 * 2048..17 * 2048];
        header[..7].copy_from_slice(b"\x01CD001\x01");
        header[40..72].fill(b' ');
        header[40..40 + label.len()].copy_from_slice(label.as_bytes());
        header[80..84].copy_from_slice(&sectors.to_le_bytes());
        header[156..190].copy_from_slice(&record(&[0], true, sector, 2048));
        header[318..446].fill(b' ');
        header[318..318 + publisher.len()].copy_from_slice(publisher.as_bytes());
        image
    }

    pub fn windows() -> Vec<u8> {
        disc(
            "CCCOMA_X64FRE_EN-US_DV9",
            "MICROSOFT CORPORATION",
            &["README.TXT"],
        )
    }

    /// Like the published disc, with these drivers for Windows 10 and 11.
    pub fn drivers(names: &[&str]) -> Vec<u8> {
        let files = names
            .iter()
            .flat_map(|name| {
                ["w10", "w11"].into_iter().flat_map(move |release| {
                    ["cat", "inf", "sys"]
                        .map(|kind| format!("{name}/{release}/amd64/{name}.{kind}"))
                })
            })
            .collect::<Vec<_>>();
        let files = files.iter().map(String::as_str).collect::<Vec<_>>();
        disc("virtio-win-0.1.302", "", &files)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vm::config::{DiskConfig, DiskFormat, VmConfig};
    use std::os::unix::fs::PermissionsExt;
    use StorageControllerKind::{Ide, Nvme, Sata, Scsi, Virtio};
    use WindowsRelease::Windows11;

    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
            let path =
                std::env::temp_dir().join(format!("veyron-media-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn file(&self, name: &str, contents: &[u8]) -> String {
            let path = self.0.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, contents).unwrap();
            path.display().to_string()
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn each_controller_has_its_own_driver() {
        assert_eq!(StorageDriver::for_bus(Virtio), Some(StorageDriver::Viostor));
        assert_eq!(StorageDriver::for_bus(Scsi), Some(StorageDriver::Vioscsi));
        for bus in [Sata, Ide, Nvme] {
            assert_eq!(StorageDriver::for_bus(bus), None);
            assert_eq!(setup_steps(bus, Windows11), None);
        }
        let steps = |bus| setup_steps(bus, Windows11).unwrap();
        assert!(steps(Virtio).contains("viostor\\w11\\amd64"));
        assert!(steps(Scsi).contains("vioscsi\\w11\\amd64"));
    }

    #[test]
    fn the_driver_for_the_controller_must_be_on_the_disc() {
        let folder = Folder::new("drivers");
        let both = folder.file("both.iso", &samples::drivers(&["viostor", "vioscsi"]));
        for bus in [Virtio, Scsi, Sata] {
            assert_eq!(
                DriverDisc::check(&both, bus, Windows11),
                DriverDisc::Ready("virtio-win-0.1.302".into())
            );
        }
        let block = folder.file("block.iso", &samples::drivers(&["viostor"]));
        assert!(DriverDisc::check(&block, Virtio, Windows11).is_ready());
        assert!(matches!(
            DriverDisc::check(&block, Scsi, Windows11),
            DriverDisc::Lacks(_)
        ));
        // Before Windows 11, and one without the signature of the driver.
        let old = samples::disc(
            "virtio-win-0.1.190",
            "",
            &[
                "viostor/w10/amd64/viostor.inf",
                "viostor/w10/amd64/viostor.sys",
                "viostor/w10/amd64/viostor.cat",
                "viostor/w11/amd64/viostor.inf",
                "viostor/w11/ARM64/viostor.sys",
            ],
        );
        let old = folder.file("old.iso", &old);
        assert!(matches!(
            DriverDisc::check(&old, Virtio, Windows11),
            DriverDisc::Lacks(_)
        ));
        assert!(DriverDisc::check(&old, Virtio, WindowsRelease::Other).is_ready());
    }

    #[test]
    fn unusable_files_are_told_apart() {
        let folder = Folder::new("unusable");
        let check = |path: &str| DriverDisc::check(path, Virtio, Windows11);
        let complete = samples::drivers(&["viostor", "vioscsi"]);
        assert_eq!(check("  "), DriverDisc::None);
        assert_eq!(check("/nowhere/virtio-win.iso"), DriverDisc::Missing);
        assert_eq!(
            check(&folder.0.display().to_string()),
            DriverDisc::NotDrivers
        );
        for other in [&b"short"[..], &[0; 40960], &samples::windows()] {
            let path = folder.file("other.iso", other);
            assert_eq!(check(&path), DriverDisc::NotDrivers);
        }
        // A file that was replaced or cut off after it was chosen.
        let mut longer = complete.clone();
        longer[16 * 2048 + 80] += 1;
        assert_eq!(
            check(&folder.file("part.iso", &longer)),
            DriverDisc::Incomplete
        );
        let locked = folder.file("locked.iso", &complete);
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
        if File::open(&locked).is_err() {
            let status = check(&locked);
            assert!(matches!(status, DriverDisc::Unreadable(_)));
            assert!(status.describe(&locked).contains("cannot be read"));
        }
        // Damage anywhere never does more than fail.
        for at in 0..complete.len().min(60000) / 7 {
            let mut damaged = complete.clone();
            damaged[at * 7] ^= 0xff;
            if at % 97 == 0 || damaged[at * 7] != 0xff {
                check(&folder.file("damaged.iso", &damaged));
            }
        }
    }

    #[test]
    fn windows_discs_are_recognized() {
        let folder = Folder::new("windows");
        assert!(is_windows_disc(&folder.file("w.iso", &samples::windows())));
        let drivers = folder.file("d.iso", &samples::drivers(&["viostor"]));
        assert!(!is_windows_disc(&drivers));
        let linux = samples::disc("ARCH_202612", "ARCH LINUX", &["arch/version"]);
        assert!(!is_windows_disc(&folder.file("l.iso", &linux)));
        assert!(!is_windows_disc("/nowhere.iso"));
    }

    #[test]
    fn the_newest_usable_disc_is_found() {
        let folder = Folder::new("search");
        let places = [(folder.0.clone(), 3), ("/nowhere".into(), 2)];
        let find = |bus| find_in(&places, bus, Windows11);
        assert_eq!(find(Virtio), None);
        let good = samples::drivers(&["viostor"]);
        let age = |path: &str, seconds| {
            File::options()
                .write(true)
                .open(path)
                .unwrap()
                .set_modified(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(seconds))
                .unwrap();
        };
        let old = folder.file("virtio-win-0.1.285.iso", &good);
        age(&old, 100);
        folder.file("a/b/c/virtio-win.iso", &good);
        folder.file(".cache/virtio-win.iso", &good);
        folder.file("drivers.txt", &good);
        assert_eq!(find(Virtio), Some(old.clone()));
        let new = folder.file("Downloads/new/VirtIO-win.ISO", &good);
        age(&new, 200);
        // An interrupted download is newer, but of no use.
        age(&folder.file("virtio-win(1).iso", &good[..40000]), 300);
        assert_eq!(find(Virtio), Some(new));
        assert_eq!(find(Scsi), None);
    }

    #[test]
    fn windows_is_not_created_with_a_disk_it_cannot_see() {
        let folder = Folder::new("request");
        let windows = folder.file("windows.iso", &samples::windows());
        let block = folder.file("virtio-win.iso", &samples::drivers(&["viostor"]));
        let request = |os: &str, bus| {
            let mut config = VmConfig::new(crate::vm::fresh_vm_id(), "guest");
            config.os_type = os.into();
            config.disks = vec![DiskConfig {
                path: String::new(),
                format: DiskFormat::Qcow2,
                controller: bus,
                bootable: true,
                readonly: false,
            }];
            let mut request = VmCreateRequest::new(config);
            request.confirmed = true;
            request.iso_path = Some(windows.clone());
            request
        };
        let refused = request("windows 11", Virtio).validate().unwrap_err();
        assert!(refused.to_string().contains("viostor"), "{refused}");
        let refused = request("windows", Scsi).validate().unwrap_err();
        assert!(refused.to_string().contains("vioscsi"), "{refused}");
        // Recognized by the disc, whatever was chosen as the system.
        assert!(request("other", Virtio).validate().is_err());
        request("windows 11", Sata).validate().unwrap();

        let mut accepted = request("windows 11", Virtio);
        accepted.accept_missing_drivers = true;
        accepted.validate().unwrap();

        let with = |bus, disc: &str| {
            let mut request = request("windows 11", bus);
            request.driver_iso_path = Some(disc.into());
            request.validate()
        };
        with(Virtio, &block).unwrap();
        with(Sata, &block).unwrap();
        assert!(with(Scsi, &block).is_err());
        assert!(with(Virtio, &windows).is_err());
        assert!(with(Virtio, "/nowhere/virtio-win.iso").is_err());

        let mut linux = request("linux", Virtio);
        linux.iso_path = None;
        linux.validate().unwrap();
    }
}
