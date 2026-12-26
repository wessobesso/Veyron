//! Give an imported machine a GPU again.
//!
//! A PCI address says nothing on another computer, and not even on the same
//! one after a card was moved. An export therefore records what each assigned
//! device is, and an import looks for exactly one GPU that consists of the same
//! devices. Everything else is explained and left to the user.

use serde::{Deserialize, Serialize};

use super::device::GpuInventory;
use super::passthrough::AssignmentMode;
use crate::ids::PciAddress;

/// A PCI device that was assigned to a machine when it was exported.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PassthroughRecord {
    pub address: String,
    /// Missing in packages that did not record what the device is.
    #[serde(default)]
    pub vendor_id: Option<u16>,
    #[serde(default)]
    pub device_id: Option<u16>,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub kind: String,
    /// Address of the GPU that the device is a part of. Empty for others.
    #[serde(default)]
    pub gpu: String,
    /// DynamicGPU moved it at every start, instead of a permanent assignment.
    #[serde(default)]
    pub runtime: bool,
    #[serde(default)]
    pub managed: bool,
}

impl PassthroughRecord {
    fn ids(&self) -> Option<(u16, u16)> {
        Some((self.vendor_id?, self.device_id?))
    }

    pub fn label(&self) -> String {
        let name = if self.name.is_empty() {
            "PCI device"
        } else {
            &self.name
        };
        match self.ids() {
            Some((vendor, device)) => format!("{name} ({vendor:04x}:{device:04x})"),
            None => format!("{name} at {}", self.address),
        }
    }
}

/// Add what this computer knows about the assigned devices.
pub fn describe(records: &mut [PassthroughRecord], host: &GpuInventory) {
    for record in records {
        let Ok(address) = PciAddress::parse(&record.address) else {
            continue;
        };
        for gpu in &host.gpus {
            if let Some(function) = gpu.functions.iter().find(|item| item.address == address) {
                record.vendor_id = Some(function.vendor_id);
                record.device_id = Some(function.device_id);
                record.name = if function.address == gpu.pci_address {
                    gpu.title()
                } else {
                    function.name.clone()
                };
                record.kind = function.kind.label().into();
                record.gpu = gpu.pci_address.to_string();
            }
        }
    }
}

/// What an import does about the GPU of the original machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GpuRestore {
    /// The machine had no assigned devices.
    Nothing,
    /// This computer has exactly one matching GPU, which can be used in this
    /// mode. It is assigned if every check for an assignment passes.
    Assign {
        gpu: PciAddress,
        name: String,
        mode: AssignmentMode,
    },
    /// Nothing is assigned. The text says why, and what to do.
    Manual(String),
}

const ASSIGN_LATER: &str =
    "To use a GPU, open the GPU window after the import and assign one to the machine.";

/// Look for the GPU. `can_move` says whether DynamicGPU can move one here.
pub fn plan(
    records: &[PassthroughRecord],
    host: &GpuInventory,
    can_move: impl Fn(&PciAddress) -> bool,
) -> GpuRestore {
    if records.is_empty() {
        return GpuRestore::Nothing;
    }
    let names = records
        .iter()
        .map(PassthroughRecord::label)
        .collect::<Vec<_>>()
        .join(", ");
    if records.iter().any(|record| record.ids().is_none()) {
        return GpuRestore::Manual(format!(
            "The machine used PCI devices of its original computer ({names}). The package does not say what kind of devices they were, so none is assigned. {ASSIGN_LATER}"
        ));
    }
    let first = &records[0].gpu;
    if first.is_empty() || records.iter().any(|record| record.gpu != *first) {
        return GpuRestore::Manual(format!(
            "The machine used {names}. Only a single GPU can be assigned again automatically, so none is assigned. {ASSIGN_LATER} Add other PCI devices in the machine's definition."
        ));
    }
    let mut wanted: Vec<_> = records.iter().filter_map(PassthroughRecord::ids).collect();
    wanted.sort_unstable();
    let matching: Vec<_> = host
        .gpus
        .iter()
        // The GPU inside a processor cannot be the card of another computer.
        .filter(|gpu| !gpu.integrated)
        .filter(|gpu| {
            let mut found: Vec<_> = gpu
                .passthrough_functions()
                .iter()
                .map(|function| (function.vendor_id, function.device_id))
                .collect();
            found.sort_unstable();
            found == wanted
        })
        .collect();
    match matching.as_slice() {
        [gpu] => {
            // Permanent only if the GPU is already set aside for machines.
            // Anything else would need changes to how this computer boots.
            let reserved = gpu.is_ready_for_passthrough();
            let mode = if reserved && !records[0].runtime {
                AssignmentMode::Permanent
            } else if can_move(&gpu.pci_address) {
                AssignmentMode::Runtime
            } else if reserved {
                AssignmentMode::Permanent
            } else {
                return GpuRestore::Manual(format!(
                    "This computer has the same GPU, {} at {}, but Linux uses it and DynamicGPU cannot move it now, so it is not assigned. The System Check says what DynamicGPU needs. {ASSIGN_LATER}",
                    gpu.title(),
                    gpu.pci_address
                ));
            };
            GpuRestore::Assign {
                gpu: gpu.pci_address.clone(),
                name: gpu.title(),
                mode,
            }
        }
        [] => GpuRestore::Manual(format!(
            "The machine used {names}. This computer has no such GPU, and another model could fail with the drivers inside the machine, so none is assigned. {ASSIGN_LATER}"
        )),
        several => GpuRestore::Manual(format!(
            "The machine used {names}. This computer has {} of them ({}), so Veyron does not choose. {ASSIGN_LATER}",
            several.len(),
            several
                .iter()
                .map(|gpu| gpu.pci_address.to_string())
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

impl GpuRestore {
    /// What the import review shows before anything is changed.
    pub fn describe(&self) -> String {
        match self {
            Self::Nothing => "The machine has no assigned GPU.".into(),
            Self::Assign { gpu, name, .. } => format!(
                "This computer has the same GPU: {name} at {gpu}. It is assigned after the import if every safety check passes."
            ),
            Self::Manual(text) => text.clone(),
        }
    }
}
