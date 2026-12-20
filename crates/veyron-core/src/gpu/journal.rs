//! Lock and record for GPU transfers.
//!
//! The record survives a crash of Veyron, so an unfinished transfer is never
//! forgotten. The lock is inherited by the DynamicGPU process and stays taken
//! until that process ends.

use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::ids::PciAddress;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TransferStage {
    ToGuest,
    WithGuest,
    ToHost,
    /// The last transfer ended in a state that Veyron could not verify.
    Attention,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordedFunction {
    pub address: String,
    /// The host driver before the transfer.
    pub driver: String,
}

/// A GPU that left the host, or may have.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferRecord {
    pub operation: String,
    /// Identifies the start of the computer. Drivers are bound anew after it.
    pub boot: String,
    pub vm_id: String,
    pub vm_name: String,
    pub connection: String,
    pub gpu: String,
    pub functions: Vec<RecordedFunction>,
    pub stage: TransferStage,
    pub detail: String,
}

impl TransferRecord {
    pub fn devices(&self) -> Result<Vec<PciAddress>> {
        self.functions
            .iter()
            .map(|function| PciAddress::parse(&function.address))
            .collect()
    }

    pub fn concerns(&self, devices: &[PciAddress]) -> bool {
        devices.iter().any(|device| {
            let address = device.to_string();
            self.functions.iter().any(|item| item.address == address)
        })
    }
}

/// Held while a transfer is prepared or runs.
#[derive(Debug)]
pub struct TransferLock {
    file: File,
    output: PathBuf,
}

impl TransferLock {
    /// A handle that keeps the lock taken until it is closed as well.
    pub fn share(&self) -> std::io::Result<File> {
        self.file.try_clone()
    }

    /// Where the DynamicGPU process writes its output.
    pub fn output_path(&self) -> &Path {
        &self.output
    }
}

#[derive(Debug, Clone)]
pub struct TransferJournal {
    folder: PathBuf,
    boot: String,
}

impl TransferJournal {
    pub fn new(folder: impl Into<PathBuf>) -> Self {
        let boot = fs::read_to_string("/proc/sys/kernel/random/boot_id")
            .map(|text| text.trim().to_string())
            .unwrap_or_default();
        Self {
            folder: folder.into(),
            boot,
        }
    }

    /// The folder in the user's state directory.
    pub fn default_folder(name: &str) -> Option<PathBuf> {
        let set = |key: &str| std::env::var_os(key).filter(|value| !value.is_empty());
        let state = set("XDG_STATE_HOME")
            .map(PathBuf::from)
            .or_else(|| Some(PathBuf::from(set("HOME")?).join(".local/state")))?;
        Some(state.join("veyron").join(name))
    }

    pub fn boot(&self) -> &str {
        &self.boot
    }

    fn open_lock(&self) -> Result<File> {
        self.create_folder()?;
        OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(self.folder.join("lock"))
            .map_err(|error| self.failed("open", error))
    }

    /// Whether a transfer, or the DynamicGPU process of one, is running.
    pub fn is_locked(&self) -> Result<bool> {
        match self.open_lock()?.try_lock_shared() {
            Ok(()) => Ok(false),
            Err(TryLockError::WouldBlock) => Ok(true),
            Err(TryLockError::Error(error)) => Err(self.failed("lock", error)),
        }
    }

    /// Take the lock. Waits a moment for `is_locked` in another thread.
    pub fn lock(&self) -> Result<TransferLock> {
        let file = self.open_lock()?;
        for _ in 0..20 {
            match file.try_lock() {
                Ok(()) => {
                    return Ok(TransferLock {
                        file,
                        output: self.folder.join("last-output"),
                    })
                }
                Err(TryLockError::WouldBlock) => {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                Err(TryLockError::Error(error)) => return Err(self.failed("lock", error)),
            }
        }
        Err(Error::GpuTransfer(
            "another GPU transfer is still running; nothing was changed".into(),
        ))
    }

    /// An unreadable record is an error, because it may describe a GPU that
    /// left the host.
    pub fn load(&self) -> Result<Option<TransferRecord>> {
        let text = match fs::read_to_string(self.record_path()) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(self.failed("read", error)),
        };
        serde_json::from_str(&text).map(Some).map_err(|error| {
            Error::GpuTransfer(format!(
                "the transfer record {} is damaged ({error}); check the GPU drivers before you delete it",
                self.record_path().display()
            ))
        })
    }

    /// Write the record so that a crash leaves the old or the new one.
    pub fn store(&self, record: &TransferRecord) -> Result<()> {
        self.create_folder()?;
        let text = serde_json::to_string_pretty(record)
            .map_err(|error| Error::GpuTransfer(error.to_string()))?;
        let temporary = self.folder.join("record.new");
        let write = || -> std::io::Result<()> {
            let mut file = File::create(&temporary)?;
            file.write_all(text.as_bytes())?;
            file.sync_all()?;
            fs::rename(&temporary, self.record_path())?;
            File::open(&self.folder)?.sync_all()
        };
        write().map_err(|error| self.failed("write", error))
    }

    pub fn clear(&self) -> Result<()> {
        match fs::remove_file(self.record_path()) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                Err(self.failed("delete", error))
            }
            _ => Ok(()),
        }
    }

    fn record_path(&self) -> PathBuf {
        self.folder.join("record.json")
    }

    fn create_folder(&self) -> Result<()> {
        fs::create_dir_all(&self.folder).map_err(|error| self.failed("create", error))
    }

    fn failed(&self, action: &str, error: std::io::Error) -> Error {
        Error::GpuTransfer(format!(
            "could not {action} the transfer record in {}: {error}",
            self.folder.display()
        ))
    }
}
