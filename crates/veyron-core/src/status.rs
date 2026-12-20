use std::fmt;

/// Identifies a Veyron subsystem in status and error messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackendKind {
    Virtualization,
    Gpu,
    DynamicGpu,
}

impl fmt::Display for BackendKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Virtualization => write!(f, "virtualization backend"),
            Self::Gpu => write!(f, "GPU manager"),
            Self::DynamicGpu => write!(f, "DynamicGPU"),
        }
    }
}

/// Readiness of a backend without performing VM or GPU operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackendReadiness {
    Ready,
    NotConnected { reason: String },
    Unavailable { reason: String },
}

impl BackendReadiness {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Ready => "ready",
            Self::NotConnected { .. } => "not connected",
            Self::Unavailable { .. } => "unavailable",
        }
    }

    pub fn detail(&self) -> &str {
        match self {
            Self::Ready => "ready",
            Self::NotConnected { reason } | Self::Unavailable { reason } => reason,
        }
    }
}

/// Snapshot of application backends used by the desktop shell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppStatus {
    pub virtualization: BackendReadiness,
    pub gpu: BackendReadiness,
    pub dynamic_gpu: BackendReadiness,
}

impl AppStatus {
    pub fn summary_line(&self) -> String {
        format!(
            "Hypervisor: {}  ·  GPU: {}  ·  DynamicGPU: {}",
            self.virtualization.label(),
            self.gpu.label(),
            self.dynamic_gpu.label()
        )
    }
}
