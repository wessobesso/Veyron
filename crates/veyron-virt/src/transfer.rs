//! Copying large files: disks, firmware variables, and package contents.
//!
//! A copy shares its blocks with the original where the file system can do
//! that (Btrfs, XFS), so it takes no time and no space. Otherwise only the
//! parts that hold data are copied. Every copy is written under a temporary
//! name and renamed when it is complete, so a file with its final name is
//! always whole.

use std::ffi::CString;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;

use sha2::{Digest, Sha256};
use veyron_core::error::{Error, Result};
use veyron_core::portability::{OperationControl, OperationProgress};
use veyron_core::storage::format_bytes;
use virt::connect::Connect;
use virt::storage_vol::StorageVol;
use virt::stream::Stream;
use virt::sys;

use crate::domain_xml::escape;
use crate::error::map_virt_error;
use crate::report::if_absent;

const BLOCK: usize = 4 * 1024 * 1024;
/// `FICLONE` of `linux/fs.h`: share all blocks of another file.
const FICLONE: libc::c_ulong = 0x4004_9409;

/// Reports one part of a longer operation, and passes on a cancellation.
pub(crate) struct Meter<'a> {
    control: &'a dyn OperationControl,
    stage: &'static str,
    message: String,
    from: u8,
    to: u8,
}

impl<'a> Meter<'a> {
    pub(crate) fn new(
        control: &'a dyn OperationControl,
        stage: &'static str,
        message: impl Into<String>,
        (from, to): (u8, u8),
    ) -> Result<Self> {
        let meter = Self {
            control,
            stage,
            message: message.into(),
            from,
            to,
        };
        meter.check()?;
        meter.send(meter.message.clone(), from);
        Ok(meter)
    }

    fn send(&self, message: String, percent: u8) {
        self.control.report(OperationProgress {
            stage: self.stage.into(),
            message,
            percent,
            finished: false,
            error: None,
        });
    }

    fn check(&self) -> Result<()> {
        if self.control.cancelled() {
            Err(Error::Interrupted("the operation was cancelled".into()))
        } else {
            Ok(())
        }
    }

    fn percent(&self, part: f64) -> u8 {
        let span = f64::from(self.to.saturating_sub(self.from));
        self.from + (part.clamp(0.0, 1.0) * span) as u8
    }

    fn bytes(&self, done: u64, total: u64) -> Result<()> {
        self.check()?;
        let part = if total == 0 {
            1.0
        } else {
            done as f64 / total as f64
        };
        self.send(
            format!(
                "{} ({} of {})",
                self.message,
                format_bytes(done),
                format_bytes(total)
            ),
            self.percent(part),
        );
        Ok(())
    }
}

fn io_error(what: &str, path: &Path, error: &std::io::Error) -> Error {
    let text = format!("could not {what} {}: {error}", path.display());
    match error.raw_os_error() {
        Some(libc::EACCES | libc::EPERM) => Error::PermissionDenied(text),
        Some(libc::ENOSPC | libc::EDQUOT) => Error::InvalidConfig(format!(
            "there is not enough free space for {}",
            path.display()
        )),
        Some(libc::EFBIG) => Error::InvalidConfig(format!(
            "the file system of {} cannot store a file this large; FAT32 ends at 4 GiB. Choose a folder on another file system, such as ext4, Btrfs, or NTFS",
            path.display()
        )),
        _ => Error::Hypervisor(text),
    }
}

/// The name of a file while it is written.
pub(crate) fn part_of(dest: &Path) -> PathBuf {
    let mut name = dest.file_name().unwrap_or_default().to_os_string();
    name.push(".part");
    dest.with_file_name(name)
}

/// Write `dest` completely or not at all. `write` gets the temporary name.
fn whole(dest: &Path, write: impl FnOnce(&Path) -> Result<()>) -> Result<()> {
    if dest.symlink_metadata().is_ok() {
        return Err(Error::AlreadyExists(format!(
            "destination already exists: {}",
            dest.display()
        )));
    }
    let part = part_of(dest);
    // Left over from an operation that was ended from outside.
    let _ = fs::remove_file(&part);
    let result = write(&part)
        .and_then(|()| fs::rename(&part, dest).map_err(|error| io_error("finish", dest, &error)));
    if result.is_err() {
        let _ = fs::remove_file(&part);
    }
    result
}

/// Bytes that a file occupies, which is less than its length if it is sparse.
pub(crate) fn allocated(path: &Path) -> u64 {
    fs::metadata(path).map_or(0, |facts| (facts.blocks() * 512).min(facts.len().max(512)))
}

/// Bytes this user can still write below `dir`, or its nearest existing parent.
pub(crate) fn free_space(dir: &Path) -> Option<u64> {
    let place = dir.ancestors().find(|place| place.exists())?;
    let path = CString::new(place.as_os_str().as_bytes()).ok()?;
    let mut facts = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: the path is terminated, and `facts` is read only after success.
    let facts = unsafe {
        if libc::statvfs(path.as_ptr(), facts.as_mut_ptr()) != 0 {
            return None;
        }
        facts.assume_init()
    };
    Some(facts.f_bavail as u64 * facts.f_frsize as u64)
}

/// Whether copies in `dir` may share blocks with their source.
pub(crate) fn may_share_blocks(source: &Path, dir: &Path) -> bool {
    const BTRFS: i64 = 0x9123_683e;
    const XFS: i64 = 0x5846_5342;
    let kind = |path: &Path| -> Option<i64> {
        let place = path.ancestors().find(|place| place.exists())?;
        let path = CString::new(place.as_os_str().as_bytes()).ok()?;
        let mut facts = std::mem::MaybeUninit::<libc::statfs>::uninit();
        // SAFETY: as in `free_space`.
        unsafe {
            (libc::statfs(path.as_ptr(), facts.as_mut_ptr()) == 0)
                .then(|| facts.assume_init().f_type)
        }
    };
    matches!((kind(source), kind(dir)), (Some(one), Some(other)) if one == other && (one == BTRFS || one == XFS))
}

/// Copy a file. Returns whether the copy shares its blocks with the source.
pub(crate) fn copy_file(source: &Path, dest: &Path, meter: &Meter) -> Result<bool> {
    let mut shared = false;
    whole(dest, |part| {
        let input = File::open(source).map_err(|error| io_error("read", source, &error))?;
        let output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(part)
            .map_err(|error| io_error("create", dest, &error))?;
        // SAFETY: both files are open for the whole call.
        if unsafe { libc::ioctl(output.as_raw_fd(), FICLONE, input.as_raw_fd()) } == 0 {
            shared = true;
        } else {
            copy_data(&input, &output, source, dest, meter)?;
        }
        output
            .sync_all()
            .map_err(|error| io_error("write", dest, &error))
    })?;
    Ok(shared)
}

fn copy_data(input: &File, output: &File, source: &Path, dest: &Path, meter: &Meter) -> Result<()> {
    let length = input
        .metadata()
        .map_err(|error| io_error("read", source, &error))?
        .len();
    let total = allocated(source).min(length);
    if let Some(free) = free_space(dest.parent().unwrap_or(dest)) {
        if free < total {
            return Err(Error::InvalidConfig(format!(
                "there is not enough free space for {}: {} are needed and {} are free",
                dest.display(),
                format_bytes(total),
                format_bytes(free)
            )));
        }
    }
    output
        .set_len(length)
        .map_err(|error| io_error("write", dest, &error))?;
    let seek = |from: u64, whence| -> Option<u64> {
        // SAFETY: the file is open. A negative result is an error.
        let found = unsafe { libc::lseek(input.as_raw_fd(), from as libc::off_t, whence) };
        u64::try_from(found).ok()
    };
    let mut buffer = vec![0; BLOCK];
    let (mut offset, mut done) = (0, 0);
    while offset < length {
        // Without support for holes, the whole file counts as data.
        let start = match seek(offset, libc::SEEK_DATA) {
            Some(start) => start,
            None if std::io::Error::last_os_error().raw_os_error() == Some(libc::ENXIO) => break,
            None => offset,
        };
        let end = seek(start, libc::SEEK_HOLE).unwrap_or(length).min(length);
        offset = start;
        while offset < end {
            let want = usize::try_from(end - offset).map_or(BLOCK, |left| left.min(BLOCK));
            let count = input
                .read_at(&mut buffer[..want], offset)
                .map_err(|error| io_error("read", source, &error))?;
            if count == 0 {
                return Err(Error::Hypervisor(format!(
                    "{} became shorter while it was copied",
                    source.display()
                )));
            }
            output
                .write_all_at(&buffer[..count], offset)
                .map_err(|error| io_error("write", dest, &error))?;
            offset += count as u64;
            done += count as u64;
            meter.bytes(done.min(total), total)?;
        }
    }
    Ok(())
}

/// SHA-256 of a file, as `sha256sum` prints it.
pub(crate) fn sha256(path: &Path, meter: &Meter) -> Result<String> {
    let mut file = File::open(path).map_err(|error| io_error("read", path, &error))?;
    let total = file.metadata().map_or(0, |facts| facts.len());
    let mut hash = Sha256::new();
    let mut buffer = vec![0; BLOCK];
    let mut done = 0;
    loop {
        let count = file
            .read(&mut buffer)
            .map_err(|error| io_error("read", path, &error))?;
        if count == 0 {
            break;
        }
        hash.update(&buffer[..count]);
        done += count as u64;
        meter.bytes(done, total)?;
    }
    Ok(hex(&hash.finalize()))
}

pub(crate) fn sha256_text(text: &str) -> String {
    hex(&Sha256::digest(text.as_bytes()))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Convert an image with qemu-img, which also flattens backing files.
pub(crate) fn convert_image(
    source: &Path,
    source_format: Option<&str>,
    dest: &Path,
    dest_format: &str,
    meter: &Meter,
) -> Result<()> {
    whole(dest, |part| {
        let mut command = Command::new("qemu-img");
        command.args(["convert", "-p"]);
        if let Some(format) = source_format {
            command.args(["-f", format]);
        }
        command
            .args(["-O", dest_format, "--"])
            .arg(source)
            .arg(part);
        let mut child = command
            .env("LC_ALL", "C")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|error| Error::Hypervisor(format!("could not run qemu-img: {error}")))?;
        // qemu-img prints "    (12.34/100%)" again and again.
        let seen = Arc::new(AtomicU32::new(0));
        let reader = child.stdout.take().map(|mut output| {
            let seen = Arc::clone(&seen);
            std::thread::spawn(move || {
                let (mut text, mut buffer) = (String::new(), [0; 256]);
                while let Ok(count @ 1..) = output.read(&mut buffer) {
                    text.push_str(&String::from_utf8_lossy(&buffer[..count]));
                    if let Some(value) = last_percent(&text) {
                        seen.store((value * 100.0) as u32, Ordering::Relaxed);
                    }
                    if text.len() > 512 {
                        text = text
                            .chars()
                            .rev()
                            .take(64)
                            .collect::<Vec<_>>()
                            .into_iter()
                            .rev()
                            .collect();
                    }
                }
            })
        });
        let status = loop {
            if let Err(cancelled) = meter.check() {
                let _ = child.kill();
                let _ = child.wait();
                return Err(cancelled);
            }
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) => std::thread::sleep(std::time::Duration::from_millis(50)),
                Err(error) => return Err(Error::Hypervisor(error.to_string())),
            }
            let part = f64::from(seen.load(Ordering::Relaxed)) / 10_000.0;
            meter.send(
                format!("{} ({:.0}%)", meter.message, part * 100.0),
                meter.percent(part),
            );
        };
        if let Some(reader) = reader {
            let _ = reader.join();
        }
        if status.success() {
            return File::open(part)
                .and_then(|file| file.sync_all())
                .map_err(|error| io_error("write", dest, &error));
        }
        let mut detail = String::new();
        if let Some(mut errors) = child.stderr.take() {
            let _ = errors.read_to_string(&mut detail);
        }
        Err(Error::Hypervisor(format!(
            "could not copy disk {}: {}",
            source.display(),
            detail.trim()
        )))
    })
}

fn last_percent(text: &str) -> Option<f64> {
    let end = text.rfind("/100%")?;
    let start = text[..end].rfind('(')?;
    text[start + 1..end].trim().parse().ok()
}

pub(crate) fn is_readable(path: &Path) -> bool {
    File::open(path).is_ok()
}

/// An active storage pool for a folder.
///
/// libvirt reads and writes only files that are in a pool, and accepts only
/// one pool for each folder. The one that exists is used. A folder without one,
/// such as libvirt's own for firmware variables, gets a temporary pool, which
/// changes nothing in the folder and is stopped again.
struct Folder {
    pool: virt::storage_pool::StoragePool,
    temporary: bool,
}

impl Folder {
    fn open(conn: &Connect, folder: &Path) -> Result<Self> {
        let failed =
            |error| map_virt_error(error, &format!("open the folder {}", folder.display()));
        if let Some(pool) = Self::existing(conn, folder)? {
            let stopped = !pool.is_active().map_err(failed)?;
            if stopped {
                pool.create(0).map_err(failed)?;
            }
            return Ok(Self {
                pool,
                temporary: stopped,
            });
        }
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let xml = format!(
            "<pool type='dir'><name>veyron-read-{}-{}</name><target><path>{}</path></target></pool>",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed),
            escape(&folder.display().to_string())
        );
        Ok(Self {
            pool: conn.create_storage_pool_xml(&xml, 0).map_err(failed)?,
            temporary: true,
        })
    }

    /// The pool that somebody set up for this folder.
    fn existing(conn: &Connect, folder: &Path) -> Result<Option<virt::storage_pool::StoragePool>> {
        let pools = conn
            .list_all_storage_pools(0)
            .map_err(|error| map_virt_error(error, "list the storage pools"))?;
        let real = |path: &Path| path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        let wanted = real(folder);
        Ok(pools.into_iter().find(|pool| {
            pool.xml_desc(0).is_ok_and(|xml: String| {
                crate::settings_xml::first_element(&xml, "target")
                    .and_then(|target| crate::settings_xml::first_element(target, "path"))
                    .and_then(|path| path.strip_prefix("<path>")?.strip_suffix("</path>"))
                    .is_some_and(|path| {
                        real(Path::new(&crate::host_fit::unescape(path.trim()))) == wanted
                    })
            })
        }))
    }

    fn volume(&self, path: &Path) -> Result<StorageVol> {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        // A pool lists what was there when it was last read. The variables of
        // a machine appear at its first start, without the pool noticing.
        let refreshed = self.pool.refresh(0);
        if_absent(|| self.pool.lookup_storage_vol_by_name(&name)).map_err(|error| {
            map_virt_error(
                refreshed.err().unwrap_or(error),
                &format!("find {}", path.display()),
            )
        })
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        if self.temporary {
            let _ = self.pool.destroy();
        }
    }
}

/// A storage volume for a file, also where no pool lists it yet.
struct Volume {
    volume: StorageVol,
    _folder: Option<Folder>,
}

impl Volume {
    fn find(conn: &Connect, path: &Path) -> Result<Self> {
        let text = path.display().to_string();
        if let Ok(volume) = if_absent(|| conn.lookup_storage_vol_by_path(&text)) {
            return Ok(Self {
                volume,
                _folder: None,
            });
        }
        let folder = Folder::open(conn, path.parent().unwrap_or(path))?;
        Ok(Self {
            volume: folder.volume(path)?,
            _folder: Some(folder),
        })
    }
}

/// Read a small file through libvirt, up to `limit` bytes.
///
/// `look` only uses pools that run already, so that showing something never
/// starts one.
pub(crate) fn read_small(conn: &Connect, path: &Path, limit: u64, look: bool) -> Result<Vec<u8>> {
    if look {
        let pool = Folder::existing(conn, path.parent().unwrap_or(path))?;
        if !pool.is_some_and(|pool| pool.is_active().unwrap_or(false)) {
            return Err(Error::PermissionDenied(format!(
                "{} is in no active storage pool",
                path.display()
            )));
        }
    }
    let found = Volume::find(conn, path)?;
    read_volume(conn, &found.volume, path, limit)
}

fn read_volume(conn: &Connect, volume: &StorageVol, path: &Path, limit: u64) -> Result<Vec<u8>> {
    let failed = |error| map_virt_error(error, &format!("read {}", path.display()));
    let stream = Stream::new(conn, 0).map_err(failed)?;
    // One byte more shows that the file is too large.
    volume.download(&stream, 0, limit + 1, 0).map_err(failed)?;
    let mut contents = Vec::new();
    let mut buffer = vec![0; 256 * 1024];
    loop {
        match stream.recv(&mut buffer) {
            Ok(0) => break,
            Ok(count) => contents.extend_from_slice(&buffer[..count as usize]),
            Err(error) => {
                let _ = stream.abort();
                return Err(failed(error));
            }
        }
    }
    stream.finish().map_err(failed)?;
    if contents.len() as u64 > limit {
        return Err(Error::InvalidConfig(format!(
            "{} is larger than expected",
            path.display()
        )));
    }
    Ok(contents)
}

/// A file that was just created through libvirt. It is deleted again unless
/// it is kept, so a failure at any later point leaves nothing behind.
pub(crate) struct NewFile {
    volume: StorageVol,
    keep: bool,
    _folder: Folder,
}

impl NewFile {
    /// Create a private file for the account `owner`, or for the account of
    /// libvirt itself, and verify what was stored.
    ///
    /// libvirt creates the file, so this works in folders of root without a
    /// password or a change of the folder. An existing file is an error.
    pub(crate) fn create(
        conn: &Connect,
        path: &Path,
        contents: &[u8],
        owner: Option<(u32, u32)>,
    ) -> Result<Self> {
        let failed = |error| map_virt_error(error, &format!("create {}", path.display()));
        let folder = Folder::open(conn, path.parent().unwrap_or(path))?;
        if path.symlink_metadata().is_ok() || folder.volume(path).is_ok() {
            return Err(Error::AlreadyExists(format!(
                "{} already exists and is not overwritten",
                path.display()
            )));
        }
        let owner = owner
            .map(|(user, group)| format!("<owner>{user}</owner><group>{group}</group>"))
            .unwrap_or_default();
        let xml = format!(
            "<volume><name>{}</name><capacity unit='bytes'>{length}</capacity>\
             <allocation unit='bytes'>{length}</allocation><target><format type='raw'/>\
             <permissions><mode>0600</mode>{owner}</permissions></target></volume>",
            escape(&path.file_name().unwrap_or_default().to_string_lossy()),
            length = contents.len(),
        );
        let file = Self {
            volume: StorageVol::create_xml(&folder.pool, &xml, 0).map_err(failed)?,
            keep: false,
            _folder: folder,
        };
        let stream = Stream::new(conn, 0).map_err(failed)?;
        file.volume
            .upload(&stream, 0, contents.len() as u64, 0)
            .map_err(failed)?;
        let mut rest = contents;
        while !rest.is_empty() {
            match stream.send(&rest[..rest.len().min(256 * 1024)]) {
                Ok(sent) if sent > 0 => rest = &rest[sent as usize..],
                sent => {
                    let _ = stream.abort();
                    return Err(match sent {
                        Err(error) => failed(error),
                        Ok(_) => {
                            Error::Hypervisor(format!("libvirt stopped writing {}", path.display()))
                        }
                    });
                }
            }
        }
        stream.finish().map_err(failed)?;
        if read_volume(conn, &file.volume, path, contents.len() as u64)? != contents {
            return Err(Error::Hypervisor(format!(
                "{} was not stored correctly",
                path.display()
            )));
        }
        Ok(file)
    }

    pub(crate) fn keep(mut self) {
        self.keep = true;
    }
}

impl Drop for NewFile {
    fn drop(&mut self) {
        if !self.keep {
            let _ = self.volume.delete(0);
        }
    }
}

/// Copy a file that only libvirt may read, by asking libvirt for its contents.
pub(crate) fn download(conn: &Connect, source: &Path, dest: &Path, meter: &Meter) -> Result<()> {
    let found = Volume::find(conn, source)?;
    let failed = |error| map_virt_error(error, &format!("read {}", source.display()));
    let total = found.volume.info().map_err(failed)?.allocation;
    whole(dest, |part| {
        let mut output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(part)
            .map_err(|error| io_error("create", dest, &error))?;
        let stream = Stream::new(conn, 0).map_err(failed)?;
        found.volume.download(&stream, 0, 0, 0).map_err(failed)?;
        let mut buffer = vec![0; 256 * 1024];
        let mut length = 0_u64;
        loop {
            let count = match stream.recv(&mut buffer) {
                Ok(0) => break,
                Ok(count) => count as usize,
                Err(error) => {
                    let _ = stream.abort();
                    return Err(failed(error));
                }
            };
            // Leave holes where the disk is empty.
            let written = if buffer[..count].iter().all(|byte| *byte == 0) {
                output.seek(SeekFrom::Current(count as i64)).map(|_| ())
            } else {
                output.write_all(&buffer[..count])
            };
            length += count as u64;
            if let Err(error) = written.map_err(|error| io_error("write", dest, &error)) {
                let _ = stream.abort();
                return Err(error);
            }
            if let Err(cancelled) = meter.bytes(length, total.max(length)) {
                let _ = stream.abort();
                return Err(cancelled);
            }
        }
        stream.finish().map_err(failed)?;
        output
            .set_len(length)
            .and_then(|()| output.sync_all())
            .map_err(|error| io_error("write", dest, &error))
    })
}

/// Copy a file directly, or through libvirt if this user may not read it.
pub(crate) fn fetch(conn: &Connect, source: &Path, dest: &Path, meter: &Meter) -> Result<()> {
    if is_readable(source) {
        return copy_file(source, dest, meter).map(|_| ());
    }
    download(conn, source, dest, meter).map_err(|error| match error {
        Error::Interrupted(_) => error,
        error => Error::PermissionDenied(format!(
            "{} cannot be read by your user, and libvirt could not read it either ({error})",
            source.display()
        )),
    })
}

/// Create a folder inside a storage pool through libvirt, owned by this user.
///
/// The folders of `qemu:///system` belong to root, so a program of the desktop
/// user cannot create anything in them. libvirt can, and gives the new folder
/// to this user. No password or change of existing permissions is needed.
pub(crate) fn create_pool_folder(pool: &virt::storage_pool::StoragePool, name: &str) -> Result<()> {
    // SAFETY: these calls have no arguments and cannot fail.
    let (user, group) = unsafe { (libc::getuid(), libc::getgid()) };
    let xml = format!(
        "<volume type='dir'><name>{}</name><capacity>0</capacity><target><format type='dir'/>\
         <permissions><mode>0711</mode><owner>{user}</owner><group>{group}</group></permissions>\
         </target></volume>",
        escape(name)
    );
    StorageVol::create_xml(pool, &xml, 0 as sys::virStorageVolCreateFlags)
        .map(|_| ())
        .map_err(|error| map_virt_error(error, &format!("create the folder {name}")))
}

/// Whether this user can create files in a folder. Creates nothing.
pub(crate) fn is_writable_folder(dir: &Path) -> bool {
    let Ok(path) = CString::new(dir.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: the path is terminated.
    dir.is_dir() && unsafe { libc::access(path.as_ptr(), libc::W_OK | libc::X_OK) } == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use veyron_core::portability::{CancelAfter, NoopControl};

    fn folder(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("veyron-transfer-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn meter(control: &dyn OperationControl) -> Meter<'_> {
        Meter {
            control,
            stage: "copy",
            message: "Copying".into(),
            from: 0,
            to: 100,
        }
    }

    #[test]
    fn a_copy_keeps_contents_and_holes() {
        let dir = folder("holes");
        let source = dir.join("disk");
        let file = File::create(&source).unwrap();
        file.set_len(64 << 20).unwrap();
        file.write_all_at(&vec![7; 100_000], 10 << 20).unwrap();
        file.write_all_at(b"end", (64 << 20) - 3).unwrap();
        file.sync_all().unwrap();
        // Copy the data itself, whatever the file system could share.
        let copy = dir.join("copy");
        let output = File::create(&copy).unwrap();
        copy_data(
            &file_for(&source),
            &output,
            &source,
            &copy,
            &meter(&NoopControl),
        )
        .unwrap();
        output.sync_all().unwrap();
        assert_eq!(fs::read(&source).unwrap(), fs::read(&copy).unwrap());
        assert!(allocated(&copy) < 8 << 20, "{}", allocated(&copy));
        copy_file(&source, &dir.join("other"), &meter(&NoopControl)).unwrap();
        assert_eq!(
            sha256(&source, &meter(&NoopControl)).unwrap(),
            sha256(&dir.join("other"), &meter(&NoopControl)).unwrap()
        );
        assert!(copy_file(&source, &copy, &meter(&NoopControl)).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    fn file_for(path: &Path) -> File {
        File::open(path).unwrap()
    }

    #[test]
    fn a_cancelled_copy_leaves_no_file() {
        let dir = folder("cancel");
        let source = dir.join("disk");
        fs::write(&source, vec![1; 3 * BLOCK]).unwrap();
        let control = CancelAfter::new(1);
        let result = whole(&dir.join("copy"), |part| {
            let output = File::create(part).unwrap();
            copy_data(&file_for(&source), &output, &source, part, &meter(&control))
        });
        assert!(matches!(result, Err(Error::Interrupted(_))));
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn checksums_are_those_of_sha256sum() {
        assert_eq!(
            sha256_text("abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            last_percent("    (1.00/100%)\r    (12.34/100%)\r"),
            Some(12.34)
        );
        assert_eq!(last_percent("nothing"), None);
    }

    #[test]
    fn unreadable_files_are_named() {
        let error = io_error(
            "read",
            Path::new("/x"),
            &std::io::Error::from_raw_os_error(libc::EACCES),
        );
        assert!(matches!(error, Error::PermissionDenied(_)), "{error}");
        let error = io_error(
            "write",
            Path::new("/x"),
            &std::io::Error::from_raw_os_error(libc::ENOSPC),
        );
        assert!(error.to_string().contains("free space"), "{error}");
    }
}
