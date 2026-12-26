//! Lets QEMU of `qemu:///system` reach the files of a machine.
//!
//! That QEMU runs as an account of its own, which libvirt names. It cannot
//! enter a home folder, so a file there does not open, although its path is
//! correct. The path stays as the user chose it. Instead, this account gets an
//! entry in the POSIX access list of exactly those objects that stop it:
//!
//! - a folder on the way: passing through (`--x`), not listing it;
//! - an ISO or another file that QEMU only reads: reading (`r--`).
//!
//! Nobody else gains anything: the owner, the mode for others, and what every
//! other entry of the list allows stay the same. Veyron changes objects of the
//! user itself. For the folders of removable drives, which belong to root, it
//! asks an administrator through `pkexec`, and everything else is refused.
//!
//! Writable disks and firmware files need no entry of their own, because
//! libvirt gives them to QEMU's account while the machine runs.
//!
//! What was granted is written down first (`grants.json`), and withdrawn once
//! no machine refers to it.

use std::collections::VecDeque;
use std::ffi::{CStr, CString};
use std::fs::{self, File, Metadata, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};
use veyron_core::error::{Error, Result};
use veyron_core::gpu::journal::TransferJournal;
use veyron_core::vm::FileAccessReview;

use crate::host_fit::{option_files, unescape};
use crate::settings_xml::{attr_of, elements, first_element};

const ACCESS_LIST: &CStr = c"system.posix_acl_access";
const PASS: u16 = 1;
const READ: u16 = 4;

/// Where drives are mounted for a user, in folders that belong to root.
const DRIVES: [&str; 4] = ["/run/media", "/media", "/mnt", "/srv"];

// ---------------------------------------------------------------- the account

/// The account that QEMU of the system connection runs as.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Account {
    uid: u32,
    gid: u32,
    groups: Vec<u32>,
    name: String,
}

impl Account {
    /// From a label of libvirt such as `+952:+952` or `qemu:kvm`.
    fn from_label(label: &str) -> Option<Self> {
        let (user, group) = label.trim().split_once(':')?;
        // libvirt prefers names, and a plus sign marks a number.
        let uid = match user.strip_prefix('+') {
            Some(number) => number.parse().ok()?,
            None => user_named(user).map(|(uid, _)| uid).or(user.parse().ok())?,
        };
        let gid = match group.strip_prefix('+') {
            Some(number) => number.parse().ok()?,
            None => group_named(group).or(group.parse().ok())?,
        };
        let name = name_of(uid);
        Some(Self {
            uid,
            gid,
            groups: name
                .as_deref()
                .map(|name| groups_of(name, gid))
                .unwrap_or_else(|| vec![gid]),
            name: name.unwrap_or_else(|| format!("user {uid}")),
        })
    }

    /// User and group for files that belong to the account.
    pub(crate) fn ids(&self) -> (u32, u32) {
        (self.uid, self.gid)
    }

    /// The account for a machine: its own label, or else libvirt's.
    pub(crate) fn of(capabilities: &str, domain: &str) -> Option<Self> {
        // Labels before the end of the devices belong to a disk.
        let whole = domain.rfind("</devices>").map_or("", |end| &domain[end..]);
        let own = elements(whole, "seclabel")
            .into_iter()
            .filter(|label| attr_of(label, "model").as_deref() == Some("dac"))
            .find_map(|label| text(first_element(label, "label")?));
        if let Some(account) = own.as_deref().and_then(Self::from_label) {
            return Some(account);
        }
        let kind = attr_of(domain, "type").unwrap_or_else(|| "kvm".into());
        let model = elements(capabilities, "secmodel")
            .into_iter()
            .find(|model| {
                first_element(model, "model")
                    .and_then(text)
                    .is_some_and(|name| name == "dac")
            })?;
        let labels = elements(model, "baselabel");
        let label = labels
            .iter()
            .find(|label| attr_of(label, "type").as_deref() == Some(kind.as_str()))
            .or(labels.first())?;
        Self::from_label(&text(label)?)
    }
}

fn text(block: &str) -> Option<String> {
    let inner = &block[block.find('>')? + 1..];
    let inner = inner[..inner.rfind("</")?].trim();
    (!inner.is_empty()).then(|| unescape(inner))
}

/// Run a `get…_r` function of libc with a buffer that is large enough.
fn with_buffer<T>(mut call: impl FnMut(&mut [libc::c_char]) -> (i32, Option<T>)) -> Option<T> {
    let mut buffer = vec![0; 1024];
    loop {
        let (code, found) = call(&mut buffer);
        if code != libc::ERANGE || buffer.len() > 1 << 20 {
            return found.filter(|_| code == 0);
        }
        buffer.resize(buffer.len() * 4, 0);
    }
}

fn user_named(name: &str) -> Option<(u32, u32)> {
    let name = CString::new(name).ok()?;
    with_buffer(|buffer| {
        // SAFETY: every pointer is valid for the call, and the length is right.
        unsafe {
            let mut entry: libc::passwd = std::mem::zeroed();
            let mut found = std::ptr::null_mut();
            let code = libc::getpwnam_r(
                name.as_ptr(),
                &mut entry,
                buffer.as_mut_ptr(),
                buffer.len(),
                &mut found,
            );
            (
                code,
                (!found.is_null()).then_some((entry.pw_uid, entry.pw_gid)),
            )
        }
    })
}

fn name_of(uid: u32) -> Option<String> {
    with_buffer(|buffer| {
        // SAFETY: as above; the name is copied before the buffer goes away.
        unsafe {
            let mut entry: libc::passwd = std::mem::zeroed();
            let mut found = std::ptr::null_mut();
            let code = libc::getpwuid_r(
                uid,
                &mut entry,
                buffer.as_mut_ptr(),
                buffer.len(),
                &mut found,
            );
            let name = (!found.is_null())
                .then(|| CStr::from_ptr(entry.pw_name).to_string_lossy().into_owned());
            (code, name)
        }
    })
}

fn group_named(name: &str) -> Option<u32> {
    let name = CString::new(name).ok()?;
    with_buffer(|buffer| {
        // SAFETY: as above.
        unsafe {
            let mut entry: libc::group = std::mem::zeroed();
            let mut found = std::ptr::null_mut();
            let code = libc::getgrnam_r(
                name.as_ptr(),
                &mut entry,
                buffer.as_mut_ptr(),
                buffer.len(),
                &mut found,
            );
            (code, (!found.is_null()).then_some(entry.gr_gid))
        }
    })
}

/// All groups of a user, as libvirt gives them to QEMU.
fn groups_of(name: &str, gid: u32) -> Vec<u32> {
    let Ok(name) = CString::new(name) else {
        return vec![gid];
    };
    let mut groups = vec![0; 64];
    loop {
        let mut count = groups.len() as i32;
        // SAFETY: the list has room for `count` groups.
        let code =
            unsafe { libc::getgrouplist(name.as_ptr(), gid, groups.as_mut_ptr(), &mut count) };
        if code >= 0 {
            groups.truncate(count.max(0) as usize);
            return groups;
        }
        if groups.len() > 1 << 16 {
            return vec![gid];
        }
        groups.resize((count.max(0) as usize).max(groups.len() * 2), 0);
    }
}

// ------------------------------------------------------------- the access list

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Tag {
    Owner,
    User(u32),
    OwningGroup,
    Group(u32),
    Mask,
    Other,
}

/// A POSIX access list, sorted as the kernel wants it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct AccessList(Vec<(Tag, u16)>);

impl AccessList {
    /// The list that a mode stands for.
    fn from_mode(mode: u32) -> Self {
        let part = |shift: u32| ((mode >> shift) & 7) as u16;
        Self(vec![
            (Tag::Owner, part(6)),
            (Tag::OwningGroup, part(3)),
            (Tag::Other, part(0)),
        ])
    }

    fn parse(bytes: &[u8]) -> Option<Self> {
        let (version, entries) = bytes.split_at_checked(4)?;
        if version != 2_u32.to_le_bytes() || entries.len() % 8 != 0 {
            return None;
        }
        let mut list = Vec::new();
        for entry in entries.chunks_exact(8) {
            let tag = u16::from_le_bytes([entry[0], entry[1]]);
            let id = u32::from_le_bytes([entry[4], entry[5], entry[6], entry[7]]);
            let tag = match tag {
                0x01 => Tag::Owner,
                0x02 => Tag::User(id),
                0x04 => Tag::OwningGroup,
                0x08 => Tag::Group(id),
                0x10 => Tag::Mask,
                0x20 => Tag::Other,
                _ => return None,
            };
            list.push((tag, u16::from_le_bytes([entry[2], entry[3]])));
        }
        list.sort();
        Some(Self(list))
    }

    fn bytes(&self) -> Vec<u8> {
        let mut bytes = 2_u32.to_le_bytes().to_vec();
        for (tag, allowed) in &self.0 {
            let (tag, id) = match tag {
                Tag::Owner => (0x01_u16, u32::MAX),
                Tag::User(id) => (0x02, *id),
                Tag::OwningGroup => (0x04, u32::MAX),
                Tag::Group(id) => (0x08, *id),
                Tag::Mask => (0x10, u32::MAX),
                Tag::Other => (0x20, u32::MAX),
            };
            bytes.extend(tag.to_le_bytes());
            bytes.extend(allowed.to_le_bytes());
            bytes.extend(id.to_le_bytes());
        }
        bytes
    }

    /// As `setfacl --set` reads it and `getfacl --numeric` writes it.
    fn describe(&self) -> String {
        self.0
            .iter()
            .map(|(tag, allowed)| {
                let bit = |bit, letter| if allowed & bit != 0 { letter } else { '-' };
                let allowed: String = [bit(4, 'r'), bit(2, 'w'), bit(1, 'x')].iter().collect();
                match tag {
                    Tag::Owner => format!("user::{allowed}"),
                    Tag::User(id) => format!("user:{id}:{allowed}"),
                    Tag::OwningGroup => format!("group::{allowed}"),
                    Tag::Group(id) => format!("group:{id}:{allowed}"),
                    Tag::Mask => format!("mask::{allowed}"),
                    Tag::Other => format!("other::{allowed}"),
                }
            })
            .collect::<Vec<_>>()
            .join(",")
    }

    /// The reverse of `describe`.
    fn read(text: &str) -> Option<Self> {
        let mut list = Vec::new();
        for entry in text.split(',') {
            let mut parts = entry.split(':');
            let (kind, id, allowed) = (parts.next()?, parts.next()?, parts.next()?);
            let tag = match (kind, id) {
                ("user", "") => Tag::Owner,
                ("user", id) => Tag::User(id.parse().ok()?),
                ("group", "") => Tag::OwningGroup,
                ("group", id) => Tag::Group(id.parse().ok()?),
                ("mask", "") => Tag::Mask,
                ("other", "") => Tag::Other,
                _ => return None,
            };
            let mut bits = 0;
            for letter in allowed.chars() {
                bits |= match letter {
                    'r' => 4,
                    'w' => 2,
                    'x' => 1,
                    '-' => 0,
                    _ => return None,
                };
            }
            list.push((tag, bits));
        }
        list.sort();
        Some(Self(list))
    }

    fn get(&self, tag: Tag) -> Option<u16> {
        self.0
            .iter()
            .find(|(other, _)| *other == tag)
            .map(|(_, allowed)| *allowed)
    }

    fn set(&mut self, tag: Tag, allowed: u16) {
        self.0.retain(|(other, _)| *other != tag);
        self.0.push((tag, allowed));
        self.0.sort();
    }

    fn is_limited_by_mask(tag: Tag) -> bool {
        matches!(tag, Tag::User(_) | Tag::OwningGroup | Tag::Group(_))
    }

    /// Whether the kernel would allow this, by the rules of acl(5).
    fn allows(&self, account: &Account, owner: u32, group: u32, wanted: u16) -> bool {
        if account.uid == 0 {
            return true;
        }
        let mask = self.get(Tag::Mask).unwrap_or(7);
        let has = |allowed: u16| allowed & wanted == wanted;
        if account.uid == owner {
            return self.get(Tag::Owner).is_some_and(has);
        }
        if let Some(allowed) = self.get(Tag::User(account.uid)) {
            return has(allowed & mask);
        }
        let groups: Vec<u16> = self
            .0
            .iter()
            .filter(|(tag, _)| match tag {
                Tag::OwningGroup => account.groups.contains(&group),
                Tag::Group(id) => account.groups.contains(id),
                _ => false,
            })
            .map(|(_, allowed)| allowed & mask)
            .collect();
        if groups.is_empty() {
            self.get(Tag::Other).is_some_and(has)
        } else {
            groups.into_iter().any(has)
        }
    }

    /// Write into each entry what it really allows, so that a wider mask gives
    /// it nothing more.
    fn settled(&self) -> Self {
        let mask = self.get(Tag::Mask).unwrap_or(7);
        Self(
            self.0
                .iter()
                .map(|(tag, allowed)| {
                    if Self::is_limited_by_mask(*tag) {
                        (*tag, allowed & mask)
                    } else {
                        (*tag, *allowed)
                    }
                })
                .collect(),
        )
    }

    fn with_fitting_mask(mut self) -> Self {
        let mask = self
            .0
            .iter()
            .filter(|(tag, _)| Self::is_limited_by_mask(*tag))
            .fold(0, |all, (_, allowed)| all | allowed);
        self.set(Tag::Mask, mask);
        self
    }

    /// The account may also do this. Nobody else may do more than before.
    ///
    /// Without an entry of its own, the account has had the rights of its
    /// groups or of others. The new entry keeps them.
    fn granting(&self, account: &Account, owner: u32, group: u32, wanted: u16) -> Self {
        let mut list = self.settled();
        let had = [1, 2, 4]
            .into_iter()
            .filter(|bit| self.allows(account, owner, group, *bit))
            .fold(0, |all, bit| all | bit);
        list.set(Tag::User(account.uid), had | wanted);
        list.with_fitting_mask()
    }

    /// Without what was granted, whatever else has changed since.
    fn withdrawing(&self, uid: u32, before: &Self) -> Self {
        let mut list = self.settled();
        match before.get(Tag::User(uid)) {
            Some(allowed) => {
                let now = list.get(Tag::User(uid)).unwrap_or(0);
                list.set(Tag::User(uid), allowed & now);
            }
            None => list.0.retain(|(tag, _)| *tag != Tag::User(uid)),
        }
        let named = list
            .0
            .iter()
            .any(|(tag, _)| matches!(tag, Tag::User(_) | Tag::Group(_)));
        if named {
            list.with_fitting_mask()
        } else {
            list.0.retain(|(tag, _)| *tag != Tag::Mask);
            list
        }
    }
}

fn c_path(path: &Path) -> io::Result<CString> {
    CString::new(path.as_os_str().as_bytes())
        .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))
}

/// `Unsupported` if the file system has no access lists.
fn read_list(path: &Path, mode: u32) -> io::Result<AccessList> {
    let name = c_path(path)?;
    let mut buffer = vec![0_u8; 64 * 1024];
    // SAFETY: both texts are terminated, and the size is that of the buffer.
    let size = unsafe {
        libc::getxattr(
            name.as_ptr(),
            ACCESS_LIST.as_ptr(),
            buffer.as_mut_ptr().cast(),
            buffer.len(),
        )
    };
    if size < 0 {
        let error = io::Error::last_os_error();
        return match error.raw_os_error() {
            Some(libc::ENODATA) => Ok(AccessList::from_mode(mode)),
            Some(libc::EOPNOTSUPP) => Err(io::ErrorKind::Unsupported.into()),
            _ => Err(error),
        };
    }
    AccessList::parse(&buffer[..size as usize])
        .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidData))
}

fn write_list(path: &Path, list: &AccessList) -> io::Result<()> {
    let name = c_path(path)?;
    let bytes = list.bytes();
    // SAFETY: both texts are terminated, and the size is that of the list.
    let code = unsafe {
        libc::setxattr(
            name.as_ptr(),
            ACCESS_LIST.as_ptr(),
            bytes.as_ptr().cast(),
            bytes.len(),
            0,
        )
    };
    (code == 0)
        .then_some(())
        .ok_or_else(io::Error::last_os_error)
}

// ------------------------------------------------------------------- the files

/// How QEMU comes to a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Use {
    /// libvirt gives the file to QEMU's account. Only the way is needed.
    Given,
    /// QEMU reads it, and libvirt would also give it to the account.
    Read,
    /// QEMU reads it as it is.
    ReadAsIs,
}

/// A file that a definition names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Wanted {
    path: PathBuf,
    how: Use,
    /// It may be missing: libvirt creates it, or starts without it.
    optional: bool,
}

impl Wanted {
    pub(crate) fn iso(path: &str) -> Self {
        Self {
            path: path.trim().into(),
            how: Use::Read,
            optional: false,
        }
    }

    /// A disk, or anything else that libvirt gives to QEMU's account.
    pub(crate) fn given(path: &str) -> Self {
        Self {
            path: path.trim().into(),
            how: Use::Given,
            optional: false,
        }
    }
}

/// The files that QEMU opens for a definition.
pub(crate) fn wanted_files(xml: &str) -> Vec<Wanted> {
    let mut files = Vec::new();
    let mut add = |path: Option<String>, how, optional| {
        let Some(path) = path.map(|path| PathBuf::from(unescape(&path))) else {
            return;
        };
        // Devices are put into QEMU's own /dev by libvirt.
        if path.is_absolute() && !path.starts_with("/dev") {
            files.push(Wanted {
                path,
                how,
                optional,
            });
        }
    };
    for disk in elements(xml, "disk") {
        let removable = matches!(attr_of(disk, "device").as_deref(), Some("cdrom" | "floppy"));
        // A disk may forbid libvirt to change its owner.
        let as_is = elements(disk, "seclabel")
            .iter()
            .any(|label| attr_of(label, "relabel").as_deref() == Some("no"));
        let how = match (as_is, removable) {
            (true, _) => Use::ReadAsIs,
            (_, true) => Use::Read,
            _ => Use::Given,
        };
        for source in elements(disk, "source") {
            let optional =
                attr_of(source, "startupPolicy").is_some_and(|policy| policy != "mandatory");
            add(attr_of(source, "file"), how, optional);
        }
    }
    for tag in ["kernel", "initrd", "dtb", "loader", "table"] {
        for element in elements(xml, tag) {
            add(text(element), Use::Given, false);
        }
    }
    for element in elements(xml, "nvram") {
        let source = first_element(element, "source").and_then(|source| attr_of(source, "file"));
        add(source.or_else(|| text(element)), Use::Given, true);
    }
    for rom in elements(xml, "rom") {
        add(attr_of(rom, "file"), Use::ReadAsIs, false);
    }
    // libvirt does not look at these at all. Only what exists is read; the
    // others may be written by QEMU.
    for argument in elements(xml, "qemu:arg") {
        for path in attr_of(argument, "value")
            .map(|value| option_files(&unescape(&value)))
            .unwrap_or_default()
        {
            if fs::metadata(&path).is_ok_and(|facts| facts.is_file()) {
                add(Some(path), Use::ReadAsIs, true);
            }
        }
    }
    files
}

/// Everything that is passed on the way to a file.
#[derive(Debug, Default)]
struct Way {
    folders: Vec<PathBuf>,
    end: PathBuf,
    stop: Option<io::ErrorKind>,
}

/// Follow a path as the kernel does, symbolic links included.
fn way_to(path: &Path) -> Way {
    let parts = |path: &Path| -> Vec<PathBuf> {
        path.components()
            .map(|part| PathBuf::from(part.as_os_str()))
            .collect()
    };
    let mut left: VecDeque<PathBuf> = parts(path).into();
    let mut way = Way::default();
    let mut here = PathBuf::from("/");
    let mut links = 0;
    while let Some(part) = left.pop_front() {
        match Path::new(&part).components().next() {
            Some(Component::RootDir) => here = PathBuf::from("/"),
            Some(Component::ParentDir) => {
                here.pop();
            }
            Some(Component::Normal(name)) => {
                let next = here.join(name);
                match fs::symlink_metadata(&next) {
                    Err(error) => {
                        way.stop = Some(error.kind());
                        way.end = next;
                        return way;
                    }
                    Ok(facts) if facts.file_type().is_symlink() => {
                        links += 1;
                        let target = fs::read_link(&next);
                        let (Ok(target), true) = (target, links <= 40) else {
                            way.stop = Some(io::ErrorKind::InvalidInput);
                            way.end = next;
                            return way;
                        };
                        for part in parts(&target).into_iter().rev() {
                            left.push_front(part);
                        }
                        continue;
                    }
                    Ok(_) => here = next,
                }
            }
            _ => continue,
        }
        if !left.is_empty() && !way.folders.contains(&here) {
            way.folders.push(here.clone());
        }
    }
    way.end = here;
    way
}

/// A FUSE file system is only for the user who mounted it, whatever its modes
/// say, unless it was mounted with `allow_other`.
fn is_private_mount(facts: &Metadata, mounts: &str) -> bool {
    let device = format!("{}:{}", libc::major(facts.dev()), libc::minor(facts.dev()));
    mounts.lines().any(|line| {
        let Some((left, right)) = line.split_once(" - ") else {
            return false;
        };
        let kind = right.split(' ').next().unwrap_or_default();
        left.split(' ').nth(2) == Some(device.as_str())
            && (kind == "fuse" || kind.starts_with("fuse."))
            && !right.contains("allow_other")
    })
}

/// Why QEMU cannot get into a folder, also with Veyron's help.
pub(crate) fn cannot_reach(capabilities: &str, folder: &Path) -> Option<String> {
    let account = Account::of(capabilities, "")?;
    let file = Wanted {
        path: folder.join("disk"),
        how: Use::Given,
        optional: true,
    };
    let plan = FileAccess::default().plan(&account, &[file]);
    plan.problem().map(str::to_string)
}

// -------------------------------------------------------------------- the plan

/// One change of one access list.
#[derive(Debug, Clone)]
struct Grant {
    path: PathBuf,
    folder: bool,
    device: u64,
    inode: u64,
    before: AccessList,
    after: AccessList,
    /// It belongs to root, so an administrator has to agree.
    administrator: bool,
}

#[derive(Debug)]
pub(crate) struct Plan {
    account: Account,
    grants: Vec<Grant>,
    /// Why access cannot be granted.
    problems: Vec<String>,
    /// What Veyron may not see. libvirt decides about it.
    unseen: Vec<String>,
}

impl Plan {
    pub(crate) fn review(&self) -> FileAccessReview {
        FileAccessReview {
            account: self.account.name.clone(),
            grants: self
                .grants
                .iter()
                .map(|grant| {
                    let what = if grant.folder { "enter" } else { "read" };
                    format!("{what} {}", grant.path.display())
                })
                .collect(),
            administrator: self.grants.iter().any(|grant| grant.administrator),
            problems: self.problems.clone(),
            unseen: self.unseen.clone(),
        }
    }

    pub(crate) fn problem(&self) -> Option<&str> {
        self.problems.first().map(String::as_str)
    }
}

// ------------------------------------------------------------------ the record

/// What Veyron granted, to withdraw exactly that.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Granted {
    path: PathBuf,
    /// Another file at the same path is not the one that was changed.
    inode: u64,
    uid: u32,
    before: String,
    after: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Record {
    grants: Vec<Granted>,
}

/// Runs the launcher as root, with these arguments.
type Administrator = Box<dyn Fn(&[String]) -> Result<()> + Send + Sync>;

pub(crate) struct FileAccess {
    folder: Option<PathBuf>,
    /// Whose objects Veyron can change by itself.
    me: u32,
    root: u32,
    drives: Vec<PathBuf>,
    /// Whether libvirt gives files to QEMU's account.
    gives: fn() -> bool,
    administrator: Administrator,
    /// For tests: judge for this account on every connection.
    #[cfg(test)]
    pub(crate) pretend: Option<Account>,
}

/// Changes the access lists that Veyron computed, as root.
///
/// Arguments: for each object `d` or `f`, `device:inode:owner`, the present
/// list, the new list, and the path. Every object is opened once, compared with
/// what was reviewed, and changed through that handle, so a path that points
/// elsewhere meanwhile changes nothing. Only an access list is ever written.
const LAUNCHER: &str = r#"
set -u
export PATH=/usr/bin LC_ALL=C
refuse() { echo "VEYRON_REFUSED $*"; undo; exit 98; }
done_lists=() done_fds=()
undo() {
    local i
    for i in "${!done_fds[@]}"; do
        setfacl --set "${done_lists[$i]}" "/proc/self/fd/${done_fds[$i]}"
    done
}
list() { getfacl --access --omit-header --numeric --no-effective "$1" 2>/dev/null | grep . | paste -sd,; }
[ $# -gt 0 ] && [ $(($# % 5)) = 0 ] || refuse "wrong arguments"
form='^[a-z0-9:,-]+$'
while [ $# -gt 0 ]; do
    kind=$1 identity=$2 before=$3 after=$4 path=$5
    shift 5
    [[ $before =~ $form && $after =~ $form ]] || refuse "unexpected access list"
    case $kind in
        d) [ -d "$path" ] || refuse "$path is not a folder" ;;
        f) [ -f "$path" ] || refuse "$path is not a file" ;;
        *) refuse "wrong arguments" ;;
    esac
    exec {fd}<"$path" || refuse "$path cannot be opened"
    here=/proc/self/fd/$fd
    [ "$(stat --dereference --format=%d:%i:%u "$here")" = "$identity" ] &&
        [ "$(list "$here")" = "$before" ] || refuse "$path changed since it was checked"
    setfacl --set "$after" "$here" || refuse "the access list of $path cannot be changed"
    done_fds+=("$fd") done_lists+=("$before")
done
"#;

/// Ask an administrator, in the password dialog of the desktop.
fn ask_administrator(arguments: &[String]) -> Result<()> {
    for program in ["/usr/bin/pkexec", "/usr/bin/setfacl", "/usr/bin/getfacl"] {
        if !Path::new(program).exists() {
            return Err(Error::FileAccess(format!("{program} is not installed")));
        }
    }
    run_launcher(
        Command::new("/usr/bin/pkexec").args(["--disable-internal-agent", "/usr/bin/bash"]),
        arguments,
    )
}

fn run_launcher(command: &mut Command, arguments: &[String]) -> Result<()> {
    let output = command
        .args(["-c", LAUNCHER, "veyron-file-access"])
        .args(arguments)
        .current_dir("/")
        .stdin(Stdio::null())
        .output()
        .map_err(|error| {
            Error::FileAccess(format!("the administrator could not be asked: {error}"))
        })?;
    if output.status.success() {
        return Ok(());
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let refused = text
        .lines()
        .find_map(|line| line.strip_prefix("VEYRON_REFUSED "));
    Err(Error::FileAccess(match (refused, output.status.code()) {
        (Some(reason), _) => reason.to_string(),
        (None, Some(126)) => "the authorization was cancelled".into(),
        (None, Some(127)) => "the authorization failed, or no password dialog is available".into(),
        (None, _) => format!(
            "the change by the administrator ended with {}",
            output.status
        ),
    }))
}

/// libvirt's default, unless the administrator of this computer changed it.
fn libvirt_gives_files() -> bool {
    !fs::read_to_string("/etc/libvirt/qemu.conf").is_ok_and(|text| {
        text.lines().any(|line| {
            line.split_once('=').is_some_and(|(key, value)| {
                key.trim() == "dynamic_ownership" && value.trim().starts_with('0')
            })
        })
    })
}

impl Default for FileAccess {
    fn default() -> Self {
        Self {
            folder: TransferJournal::default_folder("file-access"),
            // SAFETY: this call cannot fail.
            me: unsafe { libc::getuid() },
            root: 0,
            drives: DRIVES.map(PathBuf::from).to_vec(),
            gives: libvirt_gives_files,
            administrator: Box::new(ask_administrator),
            #[cfg(test)]
            pretend: None,
        }
    }
}

impl FileAccess {
    /// Find what stops the account. Nothing is changed.
    pub(crate) fn plan(&self, account: &Account, files: &[Wanted]) -> Plan {
        let mut plan = Plan {
            account: account.clone(),
            grants: Vec::new(),
            problems: Vec::new(),
            unseen: Vec::new(),
        };
        // It passes everything.
        if account.uid == 0 {
            return plan;
        }
        let mounts = fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
        for file in files {
            let way = way_to(&file.path);
            for folder in &way.folders {
                self.judge(&mut plan, file, folder, true, &mounts);
            }
            match way.stop {
                None => self.judge(&mut plan, file, &way.end, false, &mounts),
                Some(io::ErrorKind::NotFound) if file.optional => {}
                Some(io::ErrorKind::NotFound) => plan.problems.push(if way.end == file.path {
                    format!("{} does not exist", file.path.display())
                } else {
                    format!(
                        "{} does not exist, because {} is missing",
                        file.path.display(),
                        way.end.display()
                    )
                }),
                Some(io::ErrorKind::PermissionDenied) => plan.unseen.push(format!(
                    "{} cannot be checked by your account",
                    file.path.display()
                )),
                Some(kind) => plan.problems.push(format!(
                    "{} cannot be opened: {}",
                    file.path.display(),
                    io::Error::from(kind)
                )),
            }
        }
        plan.problems.dedup();
        plan
    }

    fn judge(&self, plan: &mut Plan, file: &Wanted, path: &Path, folder: bool, mounts: &str) {
        if plan.grants.iter().any(|grant| grant.path == path) {
            return;
        }
        let facts = match fs::metadata(path) {
            Ok(facts) => facts,
            Err(error) => {
                plan.unseen
                    .push(format!("{} cannot be checked: {error}", path.display()));
                return;
            }
        };
        let name = &plan.account.name;
        let fail = |reason: String| {
            format!(
                "QEMU runs as {name} and cannot open {}: {reason}",
                file.path.display()
            )
        };
        if !folder && !facts.is_file() {
            let kind = facts.file_type();
            // libvirt handles devices itself.
            if !(kind.is_block_device() || kind.is_char_device()) {
                plan.problems
                    .push(format!("{} is not a file", file.path.display()));
            }
            return;
        }
        if is_private_mount(&facts, mounts) {
            let reason = fail(format!(
                "{} is on a file system that only the user who mounted it can use. Copy the file to a local folder",
                path.display()
            ));
            plan.problems.push(reason);
            return;
        }
        let wanted = match (folder, file.how) {
            (true, _) => PASS,
            (false, Use::Given) => return,
            (false, _) => READ,
        };
        let list = read_list(path, facts.mode());
        let present = match &list {
            Ok(list) => list.clone(),
            // Without lists the mode decides.
            Err(_) => AccessList::from_mode(facts.mode()),
        };
        if present.allows(&plan.account, facts.uid(), facts.gid(), wanted) {
            return;
        }
        let mine = facts.uid() == self.me;
        // Everything else that belongs to root stays closed.
        let drive = folder
            && facts.uid() == self.root
            && self.drives.iter().any(|drives| path.starts_with(drives));
        if !folder && !mine && file.how == Use::Read && (self.gives)() {
            return;
        }
        let what = if folder { "enter" } else { "read" };
        let reason = match &list {
            _ if facts.uid() == plan.account.uid => {
                format!("its owner may not {what} {}", path.display())
            }
            _ if !mine && !drive => format!(
                "it may not {what} {}, which belongs to another user, and Veyron does not change that. Copy the file to a folder of your own",
                path.display()
            ),
            Err(error) if error.kind() == io::ErrorKind::Unsupported => format!(
                "it may not {what} {}, and that file system has no access lists. Copy the file to a folder on a Linux file system",
                path.display()
            ),
            Err(error) => format!("the access list of {} cannot be read: {error}", path.display()),
            Ok(before) => {
                plan.grants.push(Grant {
                    path: path.into(),
                    folder,
                    device: facts.dev(),
                    inode: facts.ino(),
                    before: before.clone(),
                    after: before.granting(&plan.account, facts.uid(), facts.gid(), wanted),
                    administrator: !mine,
                });
                return;
            }
        };
        let reason = fail(reason);
        plan.problems.push(reason);
    }

    /// Grant what is missing, and check the result. Either everything is
    /// granted, or nothing. Says whether something was changed.
    pub(crate) fn prepare(&self, account: &Account, files: &[Wanted]) -> Result<bool> {
        let plan = self.plan(account, files);
        if let Some(problem) = plan.problem() {
            return Err(Error::FileAccess(problem.into()));
        }
        if plan.grants.is_empty() {
            return Ok(false);
        }
        let _lock = self.lock()?;
        let (administrator, own): (Vec<_>, Vec<_>) =
            plan.grants.iter().partition(|grant| grant.administrator);
        // Written first, so that no grant is ever forgotten.
        let old = self.load()?;
        self.store(&Self::extended(&old, &plan))?;
        let undone = |error: Error, done: &[&Grant]| {
            let left: Vec<_> = done
                .iter()
                .filter(|grant| change(grant, &grant.after, &grant.before).is_err())
                .collect();
            if left.is_empty() {
                let _ = self.store(&old);
            }
            error
        };
        // First, because only this can be declined.
        if !administrator.is_empty() {
            let arguments: Vec<String> = administrator
                .iter()
                .flat_map(|grant| {
                    [
                        if grant.folder { "d" } else { "f" }.to_string(),
                        format!("{}:{}:{}", grant.device, grant.inode, self.root),
                        grant.before.describe(),
                        grant.after.describe(),
                        grant.path.display().to_string(),
                    ]
                })
                .collect();
            (self.administrator)(&arguments).map_err(|error| {
                undone(
                    Error::FileAccess(format!(
                        "{} has to be allowed to enter {}, which needs an administrator: {}",
                        account.name,
                        administrator
                            .iter()
                            .map(|grant| grant.path.display().to_string())
                            .collect::<Vec<_>>()
                            .join(", "),
                        match error {
                            Error::FileAccess(reason) => reason,
                            other => other.to_string(),
                        }
                    )),
                    &[],
                )
            })?;
        }
        let mut done: Vec<&Grant> = Vec::new();
        for grant in own {
            if let Err(error) = change(grant, &grant.before, &grant.after) {
                let error = Error::FileAccess(format!(
                    "{} could not be allowed to use {}: {error}",
                    account.name,
                    grant.path.display()
                ));
                let kept = !administrator.is_empty();
                let error = undone(error, &done);
                if kept {
                    let _ = self.store(&Self::extended(&old, &plan));
                }
                return Err(error);
            }
            done.push(grant);
        }
        // Never believed, always looked at.
        let after = self.plan(account, files);
        match (after.problem(), after.grants.first()) {
            (None, None) => Ok(true),
            (Some(problem), _) => Err(Error::FileAccess(problem.into())),
            (_, Some(grant)) => Err(Error::FileAccess(format!(
                "{} still may not use {}; its permissions changed meanwhile",
                account.name,
                grant.path.display()
            ))),
        }
    }

    /// The record with the grants of a plan. A grant that has to be repeated
    /// keeps what was there before the first one.
    fn extended(old: &Record, plan: &Plan) -> Record {
        let uid = plan.account.uid;
        let mut grants = old.grants.clone();
        for grant in &plan.grants {
            let same = |other: &Granted| {
                other.path == grant.path && other.inode == grant.inode && other.uid == uid
            };
            let before = grants
                .iter()
                .find(|other| same(other))
                .and_then(|earlier| AccessList::read(&earlier.before))
                .map(|first| grant.before.withdrawing(uid, &first))
                .unwrap_or_else(|| grant.before.clone());
            grants.retain(|other| !same(other));
            grants.push(Granted {
                path: grant.path.clone(),
                inode: grant.inode,
                uid,
                before: before.describe(),
                after: grant.after.describe(),
            });
        }
        Record { grants }
    }

    /// Withdraw what no machine needs any more. `needed` are the files of all
    /// machines. What belongs to somebody else at the moment, such as an ISO
    /// that libvirt has not given back, stays recorded for the next time.
    pub(crate) fn withdraw_unneeded(&self, needed: &[Wanted]) -> Result<()> {
        if self.load()?.grants.is_empty() {
            return Ok(());
        }
        let mut places: Vec<PathBuf> = Vec::new();
        for file in needed {
            let way = way_to(&file.path);
            places.extend(way.folders);
            places.push(way.end);
            // Also if it is missing now, for example on a drive.
            places.extend(file.path.ancestors().map(Path::to_path_buf));
        }
        let _lock = self.lock()?;
        let old = self.load()?;
        let kept: Vec<Granted> = old
            .grants
            .iter()
            .filter(|granted| places.contains(&granted.path) || !self.withdraw(granted))
            .cloned()
            .collect();
        if kept.len() == old.grants.len() {
            return Ok(());
        }
        self.store(&Record { grants: kept })
    }

    /// Whether nothing is left of a grant.
    fn withdraw(&self, granted: &Granted) -> bool {
        let facts = match fs::symlink_metadata(&granted.path) {
            Ok(facts) => facts,
            Err(error) => return error.kind() == io::ErrorKind::NotFound,
        };
        if facts.ino() != granted.inode || facts.file_type().is_symlink() {
            return true;
        }
        let Ok(present) = read_list(&granted.path, facts.mode()) else {
            return false;
        };
        let (Some(before), Some(after)) = (
            AccessList::read(&granted.before),
            AccessList::read(&granted.after),
        ) else {
            return false;
        };
        if present.get(Tag::User(granted.uid)).is_none() {
            return true;
        }
        let target = if present == after {
            before
        } else {
            present.withdrawing(granted.uid, &before)
        };
        let grant = Grant {
            path: granted.path.clone(),
            folder: facts.is_dir(),
            device: facts.dev(),
            inode: facts.ino(),
            before: present.clone(),
            after: target.clone(),
            administrator: false,
        };
        change(&grant, &present, &target).is_ok()
    }

    fn state_folder(&self) -> Result<&Path> {
        self.folder.as_deref().ok_or_else(|| {
            Error::FileAccess("there is no folder to record granted permissions in".into())
        })
    }

    fn failed(what: &str, path: &Path, error: impl std::fmt::Display) -> Error {
        Error::FileAccess(format!(
            "the record of granted permissions {} could not be {what}: {error}",
            path.display()
        ))
    }

    /// Other Veyron windows wait, also while an administrator is asked.
    fn lock(&self) -> Result<File> {
        let folder = self.state_folder()?;
        fs::create_dir_all(folder).map_err(|error| Self::failed("created", folder, error))?;
        let path = folder.join("lock");
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .map_err(|error| Self::failed("opened", &path, error))?;
        file.lock()
            .map_err(|error| Self::failed("locked", &path, error))?;
        Ok(file)
    }

    fn load(&self) -> Result<Record> {
        let Some(folder) = &self.folder else {
            return Ok(Record::default());
        };
        let path = folder.join("grants.json");
        match fs::read_to_string(&path) {
            Ok(text) => {
                serde_json::from_str(&text).map_err(|error| Self::failed("read", &path, error))
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Record::default()),
            Err(error) => Err(Self::failed("read", &path, error)),
        }
    }

    fn store(&self, record: &Record) -> Result<()> {
        let folder = self.state_folder()?;
        let path = folder.join("grants.json");
        let new = folder.join("grants.json.new");
        serde_json::to_string_pretty(record)
            .map_err(io::Error::from)
            .and_then(|text| fs::write(&new, text))
            .and_then(|()| fs::rename(&new, &path))
            .map_err(|error| Self::failed("written", &path, error))
    }
}

/// Replace a list, if the object and its list are still the reviewed ones. The
/// object is held open, so a path that points elsewhere changes nothing.
fn change(grant: &Grant, from: &AccessList, to: &AccessList) -> io::Result<()> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_PATH | libc::O_NOFOLLOW)
        .open(&grant.path)?;
    let facts = file.metadata()?;
    let here = PathBuf::from(format!("/proc/self/fd/{}", file.as_raw_fd()));
    if (facts.dev(), facts.ino()) != (grant.device, grant.inode)
        || read_list(&here, facts.mode())? != *from
    {
        return Err(io::Error::other("it changed since it was checked"));
    }
    write_list(&here, to)
}

#[cfg(test)]
#[path = "file_access_tests.rs"]
pub(crate) mod tests;
