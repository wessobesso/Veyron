use std::collections::HashSet;
use std::fs;
use std::path::{Component, Path, PathBuf};

use crate::error::{Error, Result};
use crate::ids::VmId;
use crate::vm::state::VmPowerState;

const MAX_MOUNT_TAG: usize = 36;
const MAX_SHARED_FOLDERS: usize = 16;

/// How a host directory is presented to the guest.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SharedFolderTransport {
    VirtioFs,
    SpiceWebDav,
}

impl SharedFolderTransport {
    pub fn label(self) -> &'static str {
        match self {
            Self::VirtioFs => "VirtIO-FS",
            Self::SpiceWebDav => "SPICE WebDAV",
        }
    }

    pub fn from_index(index: i32) -> Self {
        if index == 1 {
            Self::SpiceWebDav
        } else {
            Self::VirtioFs
        }
    }

    pub fn index(self) -> i32 {
        match self {
            Self::VirtioFs => 0,
            Self::SpiceWebDav => 1,
        }
    }

    pub fn guest_requirement(self) -> &'static str {
        match self {
            Self::VirtioFs => {
                "The guest must mount the VirtIO-FS tag, for example: mount -t virtiofs TAG /mnt/share"
            }
            Self::SpiceWebDav => {
                "The guest needs spice-webdavd, and a SPICE client must share the host directory"
            }
        }
    }
}

/// Access granted to a shared host directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SharedFolderAccess {
    ReadOnly,
    ReadWrite,
}

impl SharedFolderAccess {
    pub fn label(self) -> &'static str {
        match self {
            Self::ReadOnly => "read-only",
            Self::ReadWrite => "read-write",
        }
    }

    pub fn from_index(index: i32) -> Self {
        if index == 1 {
            Self::ReadWrite
        } else {
            Self::ReadOnly
        }
    }

    pub fn index(self) -> i32 {
        match self {
            Self::ReadOnly => 0,
            Self::ReadWrite => 1,
        }
    }

    pub fn readonly(self) -> bool {
        matches!(self, Self::ReadOnly)
    }
}

/// One host directory mapped into a guest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedFolderMapping {
    pub id: String,
    pub host_path: String,
    pub mount_tag: String,
    pub access: SharedFolderAccess,
    pub transport: SharedFolderTransport,
    pub enabled: bool,
}

impl SharedFolderMapping {
    pub fn label(&self) -> String {
        let state = if self.enabled { "enabled" } else { "disabled" };
        format!(
            "{} → {} ({}, {}, {state})",
            self.host_path,
            self.mount_tag,
            self.transport.label(),
            self.access.label()
        )
    }
}

/// Offline guest-integration configuration stored with a VM definition.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GuestIntegrationSettings {
    pub shared_folders: Vec<SharedFolderMapping>,
    pub clipboard_enabled: bool,
    pub guest_agent_channel: bool,
    pub spice_agent_channel: bool,
    pub time_sync: bool,
}

impl GuestIntegrationSettings {
    pub fn validate(&self, spice_display: bool) -> Result<()> {
        if self.shared_folders.len() > MAX_SHARED_FOLDERS {
            return Err(Error::InvalidConfig(format!(
                "a virtual machine can have at most {MAX_SHARED_FOLDERS} shared folders"
            )));
        }
        if self.clipboard_enabled && !spice_display {
            return Err(Error::InvalidConfig(
                "clipboard sharing requires a SPICE display and the SPICE guest agent".into(),
            ));
        }
        if self.spice_agent_channel && !spice_display {
            return Err(Error::InvalidConfig(
                "the SPICE agent channel requires a SPICE display".into(),
            ));
        }
        let mut tags = HashSet::new();
        let mut ids = HashSet::new();
        for folder in &self.shared_folders {
            validate_shared_folder(folder)?;
            if !ids.insert(folder.id.trim().to_string()) {
                return Err(Error::InvalidConfig(
                    "shared-folder identifiers must be unique".into(),
                ));
            }
            if folder.enabled && !tags.insert(folder.mount_tag.trim().to_string()) {
                return Err(Error::InvalidConfig(format!(
                    "guest mount tag {} is already used by another enabled shared folder",
                    folder.mount_tag
                )));
            }
            if folder.transport == SharedFolderTransport::SpiceWebDav && !spice_display {
                return Err(Error::InvalidConfig(
                    "SPICE WebDAV sharing requires a SPICE display".into(),
                ));
            }
        }
        Ok(())
    }

    pub fn enabled_virtiofs(&self) -> impl Iterator<Item = &SharedFolderMapping> {
        self.shared_folders
            .iter()
            .filter(|folder| folder.enabled && folder.transport == SharedFolderTransport::VirtioFs)
    }

    pub fn enabled_webdav(&self) -> impl Iterator<Item = &SharedFolderMapping> {
        self.shared_folders.iter().filter(|folder| {
            folder.enabled && folder.transport == SharedFolderTransport::SpiceWebDav
        })
    }

    pub fn summary(&self) -> String {
        // Include the host paths in the settings review. A count alone is not
        // sufficient for a user to confirm which directories will be exposed
        // to the guest.
        let folders = self
            .shared_folders
            .iter()
            .map(|folder| {
                format!(
                    "{} → {} ({}, {}, {})",
                    folder.host_path,
                    folder.mount_tag,
                    folder.transport.label(),
                    folder.access.label(),
                    if folder.enabled {
                        "enabled"
                    } else {
                        "disabled"
                    }
                )
            })
            .collect::<Vec<_>>();
        format!(
            "Shared folders: {}; clipboard {}; guest agent channel {}; SPICE agent channel {}",
            if folders.is_empty() {
                "none".into()
            } else {
                folders.join("; ")
            },
            if self.clipboard_enabled {
                "enabled"
            } else {
                "disabled"
            },
            if self.guest_agent_channel {
                "present"
            } else {
                "absent"
            },
            if self.spice_agent_channel {
                "present"
            } else {
                "absent"
            }
        )
    }
}

/// Host-side capabilities discovered without talking to a guest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuestIntegrationCapabilities {
    pub virtiofs_available: bool,
    pub virtiofs_reason: String,
    pub spice_webdav_available: bool,
    pub spice_webdav_reason: String,
}

impl GuestIntegrationCapabilities {
    pub fn detect() -> Self {
        let virtiofsd = virtiofsd_path();
        let virtiofs_available = virtiofsd.is_some();
        Self {
            virtiofs_available,
            virtiofs_reason: if let Some(path) = virtiofsd {
                format!("virtiofsd found at {path}")
            } else {
                "virtiofsd is not installed; VirtIO-FS shares cannot start until it is available"
                    .into()
            },
            spice_webdav_available: true,
            spice_webdav_reason:
                "SPICE WebDAV uses the SPICE client shared-directory path and spice-webdavd in the guest"
                    .into(),
        }
    }
}

/// Connection health of a guest-side agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentHealth {
    NotConfigured,
    Unavailable,
    Unresponsive,
    Connected,
}

impl AgentHealth {
    pub fn label(self) -> &'static str {
        match self {
            Self::NotConfigured => "not configured",
            Self::Unavailable => "unavailable",
            Self::Unresponsive => "unresponsive",
            Self::Connected => "connected",
        }
    }
}

/// Guest operating-system identity reported by the QEMU guest agent.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GuestOsInfo {
    pub name: String,
    pub pretty_name: String,
    pub version: String,
    pub kernel: String,
    pub machine: String,
    pub id: String,
}

impl GuestOsInfo {
    pub fn label(&self) -> String {
        let name = if !self.pretty_name.trim().is_empty() {
            self.pretty_name.trim()
        } else if !self.name.trim().is_empty() {
            self.name.trim()
        } else {
            "Unknown guest OS"
        };
        if self.version.trim().is_empty() {
            name.to_string()
        } else {
            format!("{name} {}", self.version.trim())
        }
    }
}

/// One guest network address reported by the guest agent or libvirt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuestIpAddress {
    pub interface: String,
    pub mac_address: String,
    pub address: String,
    pub prefix: u32,
    pub family: String,
}

impl GuestIpAddress {
    pub fn label(&self) -> String {
        format!(
            "{} {}/{} ({})",
            self.interface, self.address, self.prefix, self.family
        )
    }
}

/// One mounted guest filesystem.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuestFilesystemInfo {
    pub mountpoint: String,
    pub name: String,
    pub fstype: String,
    pub total_bytes: u64,
    pub used_bytes: u64,
}

impl GuestFilesystemInfo {
    pub fn label(&self) -> String {
        format!(
            "{} ({}, {}) {} / {} bytes",
            self.mountpoint, self.name, self.fstype, self.used_bytes, self.total_bytes
        )
    }
}

/// Live guest-agent query result. Missing agents produce a structured status, not a crash.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuestAgentStatus {
    pub configured: bool,
    pub health: AgentHealth,
    pub version: String,
    pub supported_commands: Vec<String>,
    pub message: String,
}

impl GuestAgentStatus {
    pub fn unavailable(configured: bool, message: impl Into<String>) -> Self {
        Self {
            configured,
            health: if configured {
                AgentHealth::Unavailable
            } else {
                AgentHealth::NotConfigured
            },
            version: String::new(),
            supported_commands: Vec::new(),
            message: message.into(),
        }
    }
}

/// Live SPICE agent status. Display resize and clipboard depend on this agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpiceAgentStatus {
    pub configured: bool,
    pub health: AgentHealth,
    pub clipboard_configured: bool,
    pub display_resize_supported: bool,
    pub message: String,
}

/// Combined guest information shown in the details panel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuestInformation {
    pub vm_id: VmId,
    pub state: VmPowerState,
    pub guest_agent: GuestAgentStatus,
    pub spice_agent: SpiceAgentStatus,
    pub os: GuestOsInfo,
    pub hostname: String,
    pub addresses: Vec<GuestIpAddress>,
    pub filesystems: Vec<GuestFilesystemInfo>,
    pub applications: Vec<String>,
    pub integration: GuestIntegrationSettings,
    pub requirements: Vec<String>,
}

impl GuestInformation {
    pub fn powered_off(vm_id: VmId, integration: GuestIntegrationSettings) -> Self {
        Self {
            vm_id,
            state: VmPowerState::ShutOff,
            guest_agent: GuestAgentStatus::unavailable(
                integration.guest_agent_channel,
                "guest information is available after the virtual machine is running and qemu-guest-agent is installed in the guest",
            ),
            spice_agent: SpiceAgentStatus {
                configured: integration.spice_agent_channel,
                health: if integration.spice_agent_channel {
                    AgentHealth::Unavailable
                } else {
                    AgentHealth::NotConfigured
                },
                clipboard_configured: integration.clipboard_enabled,
                display_resize_supported: integration.spice_agent_channel,
                message: "SPICE agent status is available while the guest is running".into(),
            },
            os: GuestOsInfo::default(),
            hostname: String::new(),
            addresses: Vec::new(),
            filesystems: Vec::new(),
            applications: Vec::new(),
            requirements: guest_requirements(&integration),
            integration,
        }
    }
}

/// User-initiated guest integration session. Clipboard contents are inaccessible without one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuestIntegrationSession {
    pub vm_id: VmId,
    pub clipboard_enabled: bool,
    pub active: bool,
}

impl GuestIntegrationSession {
    pub fn start(vm_id: VmId, clipboard_enabled: bool, state: VmPowerState) -> Result<Self> {
        require_running_guest(state, "start a guest integration session")?;
        Ok(Self {
            vm_id,
            clipboard_enabled,
            active: true,
        })
    }

    pub fn require_clipboard_access(&self, vm_id: &VmId) -> Result<()> {
        if !self.active {
            return Err(Error::InvalidState(
                "clipboard contents are available only during an active guest integration session"
                    .into(),
            ));
        }
        if self.vm_id.as_str() != vm_id.as_str() {
            return Err(Error::InvalidState(
                "the guest integration session belongs to a different virtual machine".into(),
            ));
        }
        if !self.clipboard_enabled {
            return Err(Error::InvalidConfig(
                "clipboard sharing is disabled for this virtual machine".into(),
            ));
        }
        Ok(())
    }
}

/// Confirmed request to copy a host file into the guest through the guest agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuestFileTransferRequest {
    pub vm_id: VmId,
    pub host_path: String,
    pub guest_path: String,
    pub confirmed: bool,
}

impl GuestFileTransferRequest {
    pub fn validate(&self) -> Result<()> {
        if !self.confirmed {
            return Err(Error::GuestFileTransferConfirmationRequired);
        }
        validate_host_file(&self.host_path)?;
        validate_guest_file_path(&self.guest_path)?;
        Ok(())
    }
}

pub fn guest_requirements(settings: &GuestIntegrationSettings) -> Vec<String> {
    let mut items = vec![
        "QEMU Guest Agent features require qemu-guest-agent installed and running in the guest. Veyron never installs guest software.".into(),
        "SPICE clipboard, display resizing, and WebDAV sharing require spice-vdagent or spice-webdavd in the guest.".into(),
        "Clipboard contents are read only after you start a guest integration session.".into(),
    ];
    if settings.guest_agent_channel {
        items.push(
            "The guest agent channel is present. Install qemu-guest-agent in the guest to use it."
                .into(),
        );
    } else {
        items.push(
            "Enable the guest agent channel in VM Settings before guest-agent queries can succeed."
                .into(),
        );
    }
    for folder in &settings.shared_folders {
        if folder.enabled {
            items.push(format!(
                "{} ({}): {}",
                folder.mount_tag,
                folder.transport.label(),
                folder.transport.guest_requirement()
            ));
        }
    }
    items
}

pub fn validate_shared_folder(folder: &SharedFolderMapping) -> Result<()> {
    if folder.id.trim().is_empty() {
        return Err(Error::InvalidConfig(
            "shared-folder identifier must not be empty".into(),
        ));
    }
    validate_mount_tag(&folder.mount_tag)?;
    validate_host_directory(&folder.host_path, folder.access)?;
    Ok(())
}

pub fn validate_mount_tag(tag: &str) -> Result<()> {
    let tag = tag.trim();
    if tag.is_empty() {
        return Err(Error::InvalidConfig(
            "guest mount tag must not be empty".into(),
        ));
    }
    if tag.len() > MAX_MOUNT_TAG {
        return Err(Error::InvalidConfig(format!(
            "guest mount tag must be at most {MAX_MOUNT_TAG} characters"
        )));
    }
    if !tag
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' || ch == '.')
    {
        return Err(Error::InvalidConfig(
            "guest mount tag may contain only letters, digits, '.', '-' and '_'".into(),
        ));
    }
    if tag == "." || tag == ".." {
        return Err(Error::InvalidConfig(
            "guest mount tag is not a valid name".into(),
        ));
    }
    Ok(())
}

pub fn validate_host_directory(path: &str, access: SharedFolderAccess) -> Result<PathBuf> {
    let raw = path.trim();
    if raw.is_empty() {
        return Err(Error::InvalidConfig(
            "shared-folder host path must not be empty".into(),
        ));
    }
    let path = Path::new(raw);
    if !path.is_absolute() {
        return Err(Error::InvalidConfig(
            "shared-folder host path must be an absolute directory".into(),
        ));
    }
    if path
        .components()
        .any(|component| matches!(component, Component::ParentDir))
    {
        return Err(Error::InvalidConfig(
            "shared-folder host path must not contain parent-directory segments".into(),
        ));
    }
    let canonical = fs::canonicalize(path).map_err(|err| {
        Error::InvalidConfig(format!(
            "shared-folder host path {} is not usable: {err}",
            path.display()
        ))
    })?;
    if !canonical.is_dir() {
        return Err(Error::InvalidConfig(format!(
            "shared-folder host path {} is not a directory",
            canonical.display()
        )));
    }
    refuse_sensitive_share(&canonical)?;
    let metadata = fs::metadata(&canonical).map_err(|err| {
        Error::InvalidConfig(format!(
            "shared-folder permissions could not be read for {}: {err}",
            canonical.display()
        ))
    })?;
    if metadata.permissions().readonly() && access == SharedFolderAccess::ReadWrite {
        return Err(Error::PermissionDenied(format!(
            "shared folder {} is not writable",
            canonical.display()
        )));
    }
    fs::read_dir(&canonical).map_err(|err| {
        Error::PermissionDenied(format!(
            "shared folder {} is not readable: {err}",
            canonical.display()
        ))
    })?;
    if access == SharedFolderAccess::ReadWrite {
        let probe = canonical.join(".veyron-share-write-probe");
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&probe)
        {
            Ok(_) => {
                let _ = fs::remove_file(&probe);
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(err) => {
                return Err(Error::PermissionDenied(format!(
                    "shared folder {} is not writable: {err}",
                    canonical.display()
                )));
            }
        }
    }
    Ok(canonical)
}

pub fn validate_host_file(path: &str) -> Result<PathBuf> {
    let raw = path.trim();
    if raw.is_empty() {
        return Err(Error::InvalidConfig(
            "host file path must not be empty".into(),
        ));
    }
    let path = Path::new(raw);
    if !path.is_absolute() {
        return Err(Error::InvalidConfig(
            "host file path must be absolute".into(),
        ));
    }
    let canonical = fs::canonicalize(path).map_err(|err| {
        Error::InvalidConfig(format!("host file {} is not usable: {err}", path.display()))
    })?;
    if !canonical.is_file() {
        return Err(Error::InvalidConfig(format!(
            "host path {} is not a file",
            canonical.display()
        )));
    }
    refuse_sensitive_share(&canonical)?;
    fs::File::open(&canonical).map_err(|err| {
        Error::PermissionDenied(format!(
            "host file {} is not readable: {err}",
            canonical.display()
        ))
    })?;
    Ok(canonical)
}

pub fn validate_guest_file_path(path: &str) -> Result<()> {
    let path = path.trim();
    if path.is_empty() {
        return Err(Error::InvalidConfig(
            "guest destination path must not be empty".into(),
        ));
    }
    if !path.starts_with('/') && !path.chars().nth(1).is_some_and(|ch| ch == ':') {
        return Err(Error::InvalidConfig(
            "guest destination path must be absolute".into(),
        ));
    }
    if path.contains('\0') {
        return Err(Error::InvalidConfig(
            "guest destination path is invalid".into(),
        ));
    }
    Ok(())
}

pub fn require_running_guest(state: VmPowerState, action: &str) -> Result<()> {
    if matches!(state, VmPowerState::Running | VmPowerState::Paused) {
        Ok(())
    } else {
        Err(Error::InvalidState(format!(
            "cannot {action} unless the virtual machine is running or paused"
        )))
    }
}

pub fn require_offline_guest_integration(state: VmPowerState) -> Result<()> {
    if matches!(state, VmPowerState::ShutOff) {
        Ok(())
    } else {
        Err(Error::InvalidState(
            "guest integration settings can be changed only while the virtual machine is powered off"
                .into(),
        ))
    }
}

pub fn next_shared_folder_id(existing: &[SharedFolderMapping]) -> String {
    let mut index = existing.len() + 1;
    loop {
        let candidate = format!("share-{index}");
        if existing.iter().all(|folder| folder.id != candidate) {
            return candidate;
        }
        index += 1;
    }
}

fn refuse_sensitive_share(path: &Path) -> Result<()> {
    let text = path.to_string_lossy();
    const BLOCKED: &[&str] = &[
        "/", "/boot", "/dev", "/etc", "/proc", "/root", "/run", "/sys", "/usr", "/var", "/bin",
        "/sbin", "/lib", "/lib64",
    ];
    if BLOCKED.iter().any(|blocked| text == *blocked) {
        return Err(Error::InvalidConfig(format!(
            "refusing to share host path {text}; choose an explicit directory instead of a system root"
        )));
    }
    Ok(())
}

fn virtiofsd_path() -> Option<String> {
    for candidate in [
        "/usr/lib/virtiofsd",
        "/usr/libexec/virtiofsd",
        "/usr/bin/virtiofsd",
        "/usr/lib/qemu/virtiofsd",
    ] {
        if Path::new(candidate).is_file() {
            return Some(candidate.into());
        }
    }
    None
}

/// Extract a JSON string field without requiring a full guest-agent schema.
pub fn json_string_field(json: &str, key: &str) -> Option<String> {
    let pattern = format!("\"{key}\"");
    let start = json.find(&pattern)?;
    let rest = json[start + pattern.len()..].trim_start();
    let rest = rest.strip_prefix(':')?.trim_start();
    if rest.starts_with("null") {
        return None;
    }
    let rest = rest.strip_prefix('"')?;
    let mut value = String::new();
    let mut chars = rest.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '"' => return Some(value),
            '\\' => match chars.next() {
                Some('"') => value.push('"'),
                Some('\\') => value.push('\\'),
                Some('/') => value.push('/'),
                Some('n') => value.push('\n'),
                Some('t') => value.push('\t'),
                Some(other) => value.push(other),
                None => break,
            },
            other => value.push(other),
        }
    }
    None
}

pub fn parse_guest_osinfo(json: &str) -> GuestOsInfo {
    GuestOsInfo {
        name: json_string_field(json, "name").unwrap_or_default(),
        pretty_name: json_string_field(json, "pretty-name").unwrap_or_default(),
        version: json_string_field(json, "version")
            .or_else(|| json_string_field(json, "version-id"))
            .unwrap_or_default(),
        kernel: json_string_field(json, "kernel-release").unwrap_or_default(),
        machine: json_string_field(json, "machine").unwrap_or_default(),
        id: json_string_field(json, "id").unwrap_or_default(),
    }
}

pub fn parse_guest_agent_info(json: &str) -> (String, Vec<String>) {
    let version = json_string_field(json, "version").unwrap_or_default();
    let mut commands = Vec::new();
    if let Some(start) = json.find("\"supported_commands\"") {
        let rest = &json[start..];
        for chunk in rest.split("\"name\"") {
            if let Some(name) = json_string_field(&format!("\"name\"{chunk}"), "name") {
                if name.starts_with("guest-") && !commands.contains(&name) {
                    commands.push(name);
                }
            }
        }
    }
    (version, commands)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn temp_dir(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!("veyron-guest-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn mount_tags_and_system_roots_are_validated() {
        validate_mount_tag("shared_docs").unwrap();
        assert!(validate_mount_tag("").is_err());
        assert!(validate_mount_tag("bad tag").is_err());
        assert!(validate_host_directory("/", SharedFolderAccess::ReadOnly).is_err());
        assert!(validate_host_directory("relative", SharedFolderAccess::ReadOnly).is_err());
        assert!(validate_host_directory(
            "/definitely-missing-veyron-share",
            SharedFolderAccess::ReadOnly
        )
        .is_err());
    }

    #[test]
    fn directory_permissions_are_checked_before_sharing() {
        let dir = temp_dir("perms");
        validate_host_directory(dir.to_str().unwrap(), SharedFolderAccess::ReadWrite).unwrap();
        let mut permissions = fs::metadata(&dir).unwrap().permissions();
        permissions.set_mode(0o555);
        fs::set_permissions(&dir, permissions).unwrap();
        let write = validate_host_directory(dir.to_str().unwrap(), SharedFolderAccess::ReadWrite);
        assert!(write.is_err());
        validate_host_directory(dir.to_str().unwrap(), SharedFolderAccess::ReadOnly).unwrap();
        let mut restore = fs::metadata(&dir).unwrap().permissions();
        restore.set_mode(0o755);
        fs::set_permissions(&dir, restore).unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn clipboard_stays_disabled_until_explicitly_enabled() {
        let settings = GuestIntegrationSettings::default();
        assert!(!settings.clipboard_enabled);
        settings.validate(true).unwrap();
        let mut enabled = settings.clone();
        enabled.clipboard_enabled = true;
        assert!(enabled.validate(false).is_err());
        enabled.validate(true).unwrap();
    }

    #[test]
    fn spice_agent_channel_requires_spice_display_even_without_clipboard() {
        let mut settings = GuestIntegrationSettings::default();
        settings.spice_agent_channel = true;
        assert!(settings.validate(false).is_err());
        assert!(settings.validate(true).is_ok());
    }

    #[test]
    fn clipboard_contents_require_an_active_user_session() {
        let id = VmId::new("guest-1");
        assert!(GuestIntegrationSession::start(id.clone(), true, VmPowerState::ShutOff).is_err());
        let session =
            GuestIntegrationSession::start(id.clone(), true, VmPowerState::Running).unwrap();
        session.require_clipboard_access(&id).unwrap();
        let disabled =
            GuestIntegrationSession::start(id.clone(), false, VmPowerState::Running).unwrap();
        assert!(disabled.require_clipboard_access(&id).is_err());
        let idle = GuestIntegrationSession {
            vm_id: id.clone(),
            clipboard_enabled: true,
            active: false,
        };
        assert!(idle.require_clipboard_access(&id).is_err());
    }

    #[test]
    fn guest_osinfo_and_agent_info_are_parsed() {
        let os = parse_guest_osinfo(
            r#"{"return":{"name":"Fedora Linux","pretty-name":"Fedora Linux 41","version":"41","kernel-release":"6.12.0","machine":"x86_64","id":"fedora"}}"#,
        );
        assert_eq!(os.pretty_name, "Fedora Linux 41");
        assert_eq!(os.kernel, "6.12.0");
        let (version, commands) = parse_guest_agent_info(
            r#"{"return":{"version":"8.2.0","supported_commands":[{"name":"guest-info","enabled":true},{"name":"guest-ping","enabled":true}]}}"#,
        );
        assert_eq!(version, "8.2.0");
        assert!(commands.iter().any(|item| item == "guest-info"));
        assert!(commands.iter().any(|item| item == "guest-ping"));
    }

    #[test]
    fn file_transfer_requires_confirmation_and_absolute_paths() {
        let request = GuestFileTransferRequest {
            vm_id: VmId::new("guest-1"),
            host_path: "/tmp".into(),
            guest_path: "/tmp/out".into(),
            confirmed: false,
        };
        assert!(matches!(
            request.validate(),
            Err(Error::GuestFileTransferConfirmationRequired)
        ));
    }

    #[test]
    fn enabled_mount_tags_must_be_unique() {
        let dir = temp_dir("unique");
        let folder = SharedFolderMapping {
            id: "share-1".into(),
            host_path: dir.display().to_string(),
            mount_tag: "docs".into(),
            access: SharedFolderAccess::ReadOnly,
            transport: SharedFolderTransport::VirtioFs,
            enabled: true,
        };
        let settings = GuestIntegrationSettings {
            shared_folders: vec![
                folder.clone(),
                SharedFolderMapping {
                    id: "share-2".into(),
                    ..folder
                },
            ],
            ..GuestIntegrationSettings::default()
        };
        assert!(settings.validate(true).is_err());
        let _ = fs::remove_dir_all(&dir);
    }
}
