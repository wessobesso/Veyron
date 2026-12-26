//! Search, filter, and sort helpers for the virtual machine inventory.

use crate::error::Result;
use crate::validate::validate_search_query;
use crate::vm::state::{VmPowerState, VmSummary};

/// Sort orders offered by the manager inventory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VmSortKey {
    #[default]
    Name,
    State,
    NameDescending,
}

impl VmSortKey {
    pub fn from_index(index: i32) -> Self {
        match index {
            1 => Self::State,
            2 => Self::NameDescending,
            _ => Self::Name,
        }
    }

    pub fn index(self) -> i32 {
        match self {
            Self::Name => 0,
            Self::State => 1,
            Self::NameDescending => 2,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Name => "Name",
            Self::State => "State",
            Self::NameDescending => "Name (Z–A)",
        }
    }
}

/// Power-state filters offered by the manager inventory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VmStateFilter {
    #[default]
    All,
    Running,
    Paused,
    ShutOff,
    Saved,
    Crashed,
}

impl VmStateFilter {
    pub fn from_index(index: i32) -> Self {
        match index {
            1 => Self::Running,
            2 => Self::Paused,
            3 => Self::ShutOff,
            4 => Self::Saved,
            5 => Self::Crashed,
            _ => Self::All,
        }
    }

    pub fn index(self) -> i32 {
        match self {
            Self::All => 0,
            Self::Running => 1,
            Self::Paused => 2,
            Self::ShutOff => 3,
            Self::Saved => 4,
            Self::Crashed => 5,
        }
    }

    pub fn matches(self, state: VmPowerState) -> bool {
        match self {
            Self::All => true,
            Self::Running => state == VmPowerState::Running,
            Self::Paused => matches!(state, VmPowerState::Paused | VmPowerState::Asleep),
            Self::ShutOff => matches!(state, VmPowerState::ShutOff | VmPowerState::Undefined),
            Self::Saved => state == VmPowerState::Saved,
            Self::Crashed => state == VmPowerState::Crashed,
        }
    }
}

/// Inventory view options applied after a hypervisor refresh.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct InventoryQuery {
    pub search: String,
    pub filter: VmStateFilter,
    pub sort: VmSortKey,
}

impl InventoryQuery {
    pub fn validate(&self) -> Result<()> {
        validate_search_query(&self.search)
    }
}

/// Filter and sort VM summaries. The returned indices refer to `vms`.
pub fn visible_vm_indices(vms: &[VmSummary], query: &InventoryQuery) -> Vec<usize> {
    let needle = query.search.trim().to_ascii_lowercase();
    let mut indices: Vec<usize> = vms
        .iter()
        .enumerate()
        .filter(|(_, vm)| query.filter.matches(vm.state))
        .filter(|(_, vm)| {
            needle.is_empty()
                || vm.name.to_ascii_lowercase().contains(&needle)
                || vm.id.as_str().to_ascii_lowercase().contains(&needle)
        })
        .map(|(index, _)| index)
        .collect();
    indices.sort_by(|left, right| compare_vms(&vms[*left], &vms[*right], query.sort));
    indices
}

fn compare_vms(left: &VmSummary, right: &VmSummary, sort: VmSortKey) -> std::cmp::Ordering {
    match sort {
        VmSortKey::Name => left
            .name
            .to_lowercase()
            .cmp(&right.name.to_lowercase())
            .then_with(|| left.id.as_str().cmp(right.id.as_str())),
        VmSortKey::NameDescending => right
            .name
            .to_lowercase()
            .cmp(&left.name.to_lowercase())
            .then_with(|| left.id.as_str().cmp(right.id.as_str())),
        VmSortKey::State => state_rank(left.state)
            .cmp(&state_rank(right.state))
            .then_with(|| left.name.to_lowercase().cmp(&right.name.to_lowercase())),
    }
}

fn state_rank(state: VmPowerState) -> u8 {
    match state {
        VmPowerState::Running => 0,
        VmPowerState::Paused | VmPowerState::Asleep => 1,
        VmPowerState::Saved => 2,
        VmPowerState::Crashed => 3,
        VmPowerState::ShutOff => 4,
        VmPowerState::Undefined => 5,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::VmId;

    fn vm(id: &str, name: &str, state: VmPowerState) -> VmSummary {
        VmSummary {
            id: VmId::new(id),
            name: name.into(),
            state,
            reason: Default::default(),
        }
    }

    #[test]
    fn search_and_state_filter_combine() {
        let vms = vec![
            vm("1", "windows", VmPowerState::Running),
            vm("2", "fedora", VmPowerState::ShutOff),
            vm("3", "debian", VmPowerState::Running),
        ];
        let query = InventoryQuery {
            search: "deb".into(),
            filter: VmStateFilter::Running,
            sort: VmSortKey::Name,
        };
        let visible = visible_vm_indices(&vms, &query);
        assert_eq!(visible, vec![2]);
    }

    #[test]
    fn sorting_by_state_keeps_running_first() {
        let vms = vec![
            vm("1", "zeta", VmPowerState::ShutOff),
            vm("2", "alpha", VmPowerState::Running),
        ];
        let query = InventoryQuery {
            search: String::new(),
            filter: VmStateFilter::All,
            sort: VmSortKey::State,
        };
        let visible = visible_vm_indices(&vms, &query);
        assert_eq!(visible, vec![1, 0]);
    }
}
