//! Whether QEMU can open the files of a machine.

/// What stands between QEMU and the files of a machine. Empty if nothing does.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FileAccessReview {
    /// The account that QEMU runs as.
    pub account: String,
    /// What Veyron will allow this account, such as "enter /home/someone".
    pub grants: Vec<String>,
    /// An administrator has to agree to a part of it.
    pub administrator: bool,
    /// Why access cannot be granted.
    pub problems: Vec<String>,
    /// What the user's account may not look at.
    pub unseen: Vec<String>,
}
