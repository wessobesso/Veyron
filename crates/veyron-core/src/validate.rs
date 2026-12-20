//! Shared validation for user-provided paths and text.

use std::path::{Component, Path};

use crate::error::{Error, Result};

const MAX_PATH_LEN: usize = 4096;
const MAX_TEXT_LEN: usize = 1024;

/// Reject empty, relative, or traversal-prone filesystem paths.
pub fn validate_absolute_path(path: &str, label: &str) -> Result<()> {
    let path = path.trim();
    if path.is_empty() {
        return Err(Error::InvalidConfig(format!("{label} must not be empty")));
    }
    if path.len() > MAX_PATH_LEN {
        return Err(Error::InvalidConfig(format!(
            "{label} is longer than {MAX_PATH_LEN} characters"
        )));
    }
    if path.contains('\0') || path.chars().any(|ch| ch.is_control()) {
        return Err(Error::InvalidConfig(format!(
            "{label} contains invalid characters"
        )));
    }
    let parsed = Path::new(path);
    if !parsed.is_absolute() {
        return Err(Error::InvalidConfig(format!(
            "{label} must be an absolute path"
        )));
    }
    if parsed
        .components()
        .any(|component| matches!(component, Component::ParentDir))
    {
        return Err(Error::InvalidConfig(format!(
            "{label} must not contain parent-directory segments"
        )));
    }
    Ok(())
}

/// Validate an existing regular file path supplied by the user.
pub fn validate_existing_file(path: &str, label: &str) -> Result<()> {
    validate_absolute_path(path, label)?;
    if !Path::new(path.trim()).is_file() {
        return Err(Error::InvalidConfig(format!(
            "{label} was not found: {}",
            path.trim()
        )));
    }
    Ok(())
}

/// Reject control characters and overlong free-form text.
pub fn validate_user_text(value: &str, label: &str, max_len: usize) -> Result<()> {
    let value = value.trim();
    if value.len() > max_len {
        return Err(Error::InvalidConfig(format!(
            "{label} must be {max_len} characters or fewer"
        )));
    }
    if value
        .chars()
        .any(|ch| ch.is_control() && ch != '\n' && ch != '\t')
    {
        return Err(Error::InvalidConfig(format!(
            "{label} contains invalid control characters"
        )));
    }
    Ok(())
}

/// Conservative search query validation. Empty queries are allowed.
pub fn validate_search_query(query: &str) -> Result<()> {
    validate_user_text(query, "search query", MAX_TEXT_LEN)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_and_parent_paths_are_rejected() {
        assert!(validate_absolute_path("relative.iso", "ISO path").is_err());
        assert!(validate_absolute_path("/tmp/../etc/passwd", "ISO path").is_err());
        assert!(validate_absolute_path("/tmp/guest.iso", "ISO path").is_ok());
    }

    #[test]
    fn missing_files_are_reported() {
        let error =
            validate_existing_file("/definitely/missing/veyron.iso", "ISO path").unwrap_err();
        assert!(error.to_string().contains("was not found"));
    }

    #[test]
    fn control_characters_are_rejected_in_text() {
        assert!(validate_user_text("ok", "name", 64).is_ok());
        assert!(validate_user_text("bad\u{0007}name", "name", 64).is_err());
    }
}
