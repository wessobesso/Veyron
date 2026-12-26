//! What happens to machines while nobody looks.
//!
//! libvirt keeps only the present state, and forgets why a machine stopped once
//! it is forced off. Every change is therefore written to the log of Veyron
//! with its time and reason. Nothing here acts on a machine.

use std::time::Duration;

use veyron_core::vm::{StateReason, VmPowerState, VmSummary};

pub const INTERVAL: Duration = Duration::from_secs(5);

/// The machines of a connection when they were last read.
#[derive(Default)]
pub struct Seen {
    uri: String,
    machines: Vec<VmSummary>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Change {
    pub name: String,
    from: Option<VmPowerState>,
    to: VmPowerState,
    reason: StateReason,
}

impl Seen {
    /// What changed since the last time. On the first look at a connection,
    /// only machines that are active count.
    pub fn update(&mut self, uri: &str, machines: &[VmSummary]) -> Vec<Change> {
        if self.uri != uri {
            self.uri = uri.to_string();
            self.machines.clear();
        }
        let changes = machines
            .iter()
            .filter_map(|machine| {
                let before = self.machines.iter().find(|before| before.id == machine.id);
                let changed = match before {
                    Some(before) => {
                        (before.state, before.reason) != (machine.state, machine.reason)
                    }
                    None => machine.state.is_active(),
                };
                changed.then(|| Change {
                    name: machine.name.clone(),
                    from: before.map(|before| before.state),
                    to: machine.state,
                    reason: machine.reason,
                })
            })
            .collect();
        self.machines = machines.to_vec();
        changes
    }
}

impl Change {
    /// For the log.
    pub fn line(&self) -> String {
        let label = |state| crate::session::power_state_label(state).to_lowercase();
        let from = self
            .from
            .map(|from| format!("{} -> ", label(from)))
            .unwrap_or_default();
        format!(
            "machine {}: {from}{} ({:?}) {}",
            self.name,
            label(self.to),
            self.reason,
            self.reason.describe()
        )
        .trim_end()
        .to_string()
    }

    /// Whether the machine stopped although nobody asked for it.
    pub fn needs_attention(&self) -> bool {
        self.to == VmPowerState::Asleep
            || self.to != VmPowerState::Running && self.reason.is_problem()
    }

    /// For the user.
    pub fn message(&self) -> String {
        format!(
            "{} is {}. {}",
            self.name,
            crate::session::power_state_label(self.to).to_lowercase(),
            self.reason.describe()
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use veyron_core::ids::VmId;

    fn machine(state: VmPowerState, reason: StateReason) -> Vec<VmSummary> {
        vec![VmSummary {
            id: VmId::new("a"),
            name: "guest".into(),
            state,
            reason,
        }]
    }

    #[test]
    fn a_machine_that_keeps_running_is_left_alone() {
        let mut seen = Seen::default();
        let running = machine(VmPowerState::Running, StateReason::Ordinary);
        assert_eq!(seen.update("system", &running).len(), 1);
        // Days without input, a console, or a visible window look like this.
        for _ in 0..10_000 {
            assert!(seen.update("system", &running).is_empty());
        }
    }

    #[test]
    fn every_step_of_a_failed_sleep_is_recorded_with_its_reason() {
        let mut seen = Seen::default();
        seen.update(
            "system",
            &machine(VmPowerState::Running, StateReason::Ordinary),
        );
        let step = |seen: &mut Seen, state, reason| {
            let mut changes = seen.update("system", &machine(state, reason));
            assert_eq!(changes.len(), 1);
            changes.remove(0)
        };
        let asleep = step(&mut seen, VmPowerState::Asleep, StateReason::GuestSleeps);
        assert!(asleep.needs_attention());
        assert!(asleep.line().contains("running -> asleep (GuestSleeps)"));
        let awake = step(&mut seen, VmPowerState::Running, StateReason::WokeUp);
        assert!(!awake.needs_attention());
        let stopped = step(&mut seen, VmPowerState::Paused, StateReason::Unexplained);
        assert!(stopped.needs_attention());
        assert!(stopped
            .message()
            .contains("guest is paused. QEMU stopped it"));
        let off = step(&mut seen, VmPowerState::ShutOff, StateReason::ForcedOff);
        assert!(!off.needs_attention());
        assert!(off.line().contains("paused -> powered off (ForcedOff)"));
    }

    #[test]
    fn a_pause_on_request_is_no_alarm() {
        let mut seen = Seen::default();
        let changes = seen.update(
            "system",
            &machine(VmPowerState::Paused, StateReason::PausedByUser),
        );
        assert!(!changes[0].needs_attention());
    }

    #[test]
    fn another_connection_starts_anew() {
        let mut seen = Seen::default();
        seen.update(
            "system",
            &machine(VmPowerState::Running, StateReason::Ordinary),
        );
        let off = machine(VmPowerState::ShutOff, StateReason::Ordinary);
        assert!(seen.update("session", &off).is_empty());
    }
}
