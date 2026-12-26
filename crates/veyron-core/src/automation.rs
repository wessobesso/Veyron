use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::store::{config_dir, write_atomic};
use crate::vm::create::validate_machine_name;

const HOOK_TIMEOUT: Duration = Duration::from_secs(30);

/// Manager-wide and per-VM automation preferences.
///
/// Automation is optional and disabled by default.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutomationStore {
    pub enabled: bool,
    pub last_status: String,
    pub last_error: String,
    pub vms: Vec<VmAutomation>,
}

impl Default for AutomationStore {
    fn default() -> Self {
        Self {
            enabled: false,
            last_status: "Automation is disabled.".into(),
            last_error: String::new(),
            vms: Vec::new(),
        }
    }
}

/// Per-VM startup, shutdown, ordering, and hook preferences.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VmAutomation {
    pub uri: String,
    pub vm_id: String,
    pub vm_name: String,
    pub autostart: bool,
    pub autoshutdown: bool,
    pub start_order: i32,
    pub start_delay_secs: u32,
    pub start_hook: String,
    pub stop_hook: String,
}

impl Default for VmAutomation {
    fn default() -> Self {
        Self {
            uri: "qemu:///session".into(),
            vm_id: String::new(),
            vm_name: String::new(),
            autostart: false,
            autoshutdown: false,
            start_order: 100,
            start_delay_secs: 0,
            start_hook: String::new(),
            stop_hook: String::new(),
        }
    }
}

impl VmAutomation {
    pub fn validate(&self) -> Result<()> {
        if self.vm_id.trim().is_empty() {
            return Err(Error::InvalidConfig(
                "automation settings require a virtual machine id".into(),
            ));
        }
        if !self.vm_name.trim().is_empty() {
            validate_machine_name(&self.vm_name)?;
        }
        if self.start_delay_secs > 3600 {
            return Err(Error::InvalidConfig(
                "startup delay must be 3600 seconds or fewer".into(),
            ));
        }
        if !self.start_hook.trim().is_empty() {
            validate_hook_path(&self.start_hook)?;
        }
        if !self.stop_hook.trim().is_empty() {
            validate_hook_path(&self.stop_hook)?;
        }
        Ok(())
    }
}

/// Visible status for one automation action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutomationEvent {
    pub vm_id: String,
    pub vm_name: String,
    pub action: String,
    pub ok: bool,
    pub message: String,
}

pub fn automation_path() -> Result<std::path::PathBuf> {
    Ok(config_dir()?.join("automation.json"))
}

pub fn load_automation() -> Result<AutomationStore> {
    let path = automation_path()?;
    if !path.is_file() {
        return Ok(AutomationStore::default());
    }
    let text = crate::store::read_to_string(&path)?;
    serde_json::from_str(&text)
        .map_err(|err| Error::InvalidConfig(format!("automation settings are not valid: {err}")))
}

pub fn save_automation(store: &AutomationStore) -> Result<()> {
    for vm in &store.vms {
        vm.validate()?;
    }
    let json = serde_json::to_string_pretty(store).map_err(|err| {
        Error::InvalidConfig(format!("could not serialize automation settings: {err}"))
    })?;
    write_atomic(&automation_path()?, &json)
}

pub fn vm_automation<'a>(
    store: &'a AutomationStore,
    uri: &str,
    vm_id: &str,
) -> Option<&'a VmAutomation> {
    store
        .vms
        .iter()
        .find(|item| item.uri == uri && item.vm_id == vm_id)
}

pub fn upsert_vm_automation(store: &mut AutomationStore, entry: VmAutomation) -> Result<()> {
    entry.validate()?;
    if let Some(existing) = store
        .vms
        .iter_mut()
        .find(|item| item.uri == entry.uri && item.vm_id == entry.vm_id)
    {
        *existing = entry;
    } else {
        store.vms.push(entry);
    }
    Ok(())
}

pub fn startup_plan(store: &AutomationStore, uri: &str) -> Vec<VmAutomation> {
    if !store.enabled {
        return Vec::new();
    }
    let mut plan: Vec<VmAutomation> = store
        .vms
        .iter()
        .filter(|item| item.uri == uri && item.autostart)
        .cloned()
        .collect();
    plan.sort_by(|left, right| {
        left.start_order.cmp(&right.start_order).then(
            left.vm_name
                .to_lowercase()
                .cmp(&right.vm_name.to_lowercase()),
        )
    });
    plan
}

pub fn shutdown_plan(store: &AutomationStore, uri: &str) -> Vec<VmAutomation> {
    if !store.enabled {
        return Vec::new();
    }
    let mut plan: Vec<VmAutomation> = store
        .vms
        .iter()
        .filter(|item| item.uri == uri && item.autoshutdown)
        .cloned()
        .collect();
    plan.sort_by(|left, right| {
        right.start_order.cmp(&left.start_order).then(
            left.vm_name
                .to_lowercase()
                .cmp(&right.vm_name.to_lowercase()),
        )
    });
    plan
}

pub fn validate_hook_path(path: &str) -> Result<()> {
    let path = path.trim();
    if path.is_empty() {
        return Ok(());
    }
    let hook = Path::new(path);
    if !hook.is_absolute() {
        return Err(Error::InvalidConfig(
            "automation hooks must use an absolute path".into(),
        ));
    }
    if !hook.is_file() {
        return Err(Error::InvalidConfig(format!(
            "automation hook was not found: {path}"
        )));
    }
    let metadata = fs::metadata(hook)
        .map_err(|err| Error::InvalidConfig(format!("could not inspect automation hook: {err}")))?;
    let mode = metadata.permissions().mode();
    if mode & 0o111 == 0 {
        return Err(Error::InvalidConfig(
            "automation hooks must be executable".into(),
        ));
    }
    if mode & 0o022 != 0 {
        return Err(Error::InvalidConfig(
            "automation hooks must not be writable by group or others".into(),
        ));
    }
    Ok(())
}

pub fn run_hook(path: &str, uri: &str, vm_id: &str, vm_name: &str, action: &str) -> Result<()> {
    if path.trim().is_empty() {
        return Ok(());
    }
    validate_hook_path(path)?;
    let mut child = Command::new(path.trim())
        .env("VEYRON_URI", uri)
        .env("VEYRON_VM_ID", vm_id)
        .env("VEYRON_VM_NAME", vm_name)
        .env("VEYRON_HOOK", action)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| Error::InvalidConfig(format!("could not start automation hook: {err}")))?;
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if status.success() {
                    return Ok(());
                }
                return Err(Error::InvalidConfig(format!(
                    "automation hook exited with {status}"
                )));
            }
            Ok(None) if started.elapsed() > HOOK_TIMEOUT => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(Error::InvalidConfig(
                    "automation hook timed out after 30 seconds".into(),
                ));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(err) => {
                return Err(Error::InvalidConfig(format!(
                    "could not wait for automation hook: {err}"
                )))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prefs::tests::with_temp_config;

    #[test]
    fn automation_is_disabled_by_default() {
        let store = AutomationStore::default();
        assert!(!store.enabled);
        assert!(startup_plan(&store, "qemu:///session").is_empty());
        assert!(shutdown_plan(&store, "qemu:///session").is_empty());
    }

    #[test]
    fn startup_plan_honors_order_and_uri() {
        let mut store = AutomationStore {
            enabled: true,
            ..AutomationStore::default()
        };
        upsert_vm_automation(
            &mut store,
            VmAutomation {
                uri: "qemu:///session".into(),
                vm_id: "b".into(),
                vm_name: "beta".into(),
                autostart: true,
                start_order: 20,
                ..VmAutomation::default()
            },
        )
        .unwrap();
        upsert_vm_automation(
            &mut store,
            VmAutomation {
                uri: "qemu:///session".into(),
                vm_id: "a".into(),
                vm_name: "alpha".into(),
                autostart: true,
                start_order: 10,
                ..VmAutomation::default()
            },
        )
        .unwrap();
        upsert_vm_automation(
            &mut store,
            VmAutomation {
                uri: "qemu:///system".into(),
                vm_id: "c".into(),
                vm_name: "system-guest".into(),
                autostart: true,
                start_order: 1,
                ..VmAutomation::default()
            },
        )
        .unwrap();
        let plan = startup_plan(&store, "qemu:///session");
        assert_eq!(plan.len(), 2);
        assert_eq!(plan[0].vm_name, "alpha");
        assert_eq!(plan[1].vm_name, "beta");
    }

    #[test]
    fn automation_round_trip_and_hook_validation() {
        with_temp_config(|| {
            let mut store = AutomationStore::default();
            store.enabled = true;
            upsert_vm_automation(
                &mut store,
                VmAutomation {
                    vm_id: "vm-1".into(),
                    vm_name: "guest-1".into(),
                    autostart: true,
                    start_delay_secs: 2,
                    ..VmAutomation::default()
                },
            )
            .unwrap();
            save_automation(&store).unwrap();
            let loaded = load_automation().unwrap();
            assert!(loaded.enabled);
            assert_eq!(loaded.vms[0].start_delay_secs, 2);
        });
        assert!(validate_hook_path("relative.sh").is_err());
        assert!(validate_hook_path("/no/such/hook.sh").is_err());
    }

    #[test]
    fn successful_and_failing_hooks_are_reported() {
        let _alone = crate::tests::handoff::without_transfers();
        let dir = std::env::temp_dir().join(format!("veyron-hook-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let ok = dir.join("ok.sh");
        let bad = dir.join("bad.sh");
        fs::write(&ok, "#!/bin/sh\nexit 0\n").unwrap();
        fs::write(&bad, "#!/bin/sh\nexit 7\n").unwrap();
        let mut perms = fs::metadata(&ok).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&ok, perms.clone()).unwrap();
        fs::set_permissions(&bad, perms).unwrap();
        run_hook(
            ok.to_str().unwrap(),
            "qemu:///session",
            "id",
            "guest",
            "start",
        )
        .unwrap();
        assert!(run_hook(
            bad.to_str().unwrap(),
            "qemu:///session",
            "id",
            "guest",
            "stop"
        )
        .is_err());
        let _ = fs::remove_dir_all(&dir);
    }
}
