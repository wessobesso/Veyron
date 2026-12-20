//! Secret redaction for logs, notifications, and diagnostic exports.
//!
//! Veyron never stores console passwords or libvirt secrets. This helper still
//! strips common secret-bearing fields so accidental copies of XML, URIs, or
//! environment values do not leak into logs.

const SENSITIVE_KEYS: &[&str] = &[
    "password",
    "passwd",
    "secret",
    "credential",
    "token",
    "auth",
    "private",
    "nvram",
    "tpmstate",
];

/// Return a copy of `input` with secret-bearing values replaced.
pub fn redact_text(input: &str) -> String {
    let mut output = String::with_capacity(input.len());
    for (index, line) in input.lines().enumerate() {
        if index > 0 {
            output.push('\n');
        }
        output.push_str(&redact_line(line));
    }
    if input.ends_with('\n') {
        output.push('\n');
    }
    output
}

fn redact_line(line: &str) -> String {
    let lower = line.to_ascii_lowercase();
    if SENSITIVE_KEYS.iter().any(|key| lower.contains(key)) {
        if let Some((prefix, _)) = split_assignment(line) {
            return format!("{prefix}=<redacted>");
        }
        return "<redacted>".into();
    }
    redact_uri_userinfo(line)
}

fn split_assignment(line: &str) -> Option<(&str, &str)> {
    line.split_once('=')
        .or_else(|| line.split_once(':'))
        .map(|(left, right)| (left.trim_end(), right))
}

fn redact_uri_userinfo(line: &str) -> String {
    let Some(scheme) = line.find("://") else {
        return line.to_string();
    };
    let rest = &line[scheme + 3..];
    let Some(at) = rest.find('@') else {
        return line.to_string();
    };
    if rest[..at].contains('/') {
        return line.to_string();
    }
    format!("{}://<redacted>@{}", &line[..scheme], &rest[at + 1..])
}

/// True when `input` still appears to contain a secret-bearing value.
pub fn contains_secret(input: &str) -> bool {
    let redacted = redact_text(input);
    redacted != input
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_passwords_and_uri_userinfo() {
        let text = "graphics passwd='guest-secret'\nspice://user:hidden@127.0.0.1\nplain status";
        let redacted = redact_text(text);
        assert!(!redacted.contains("guest-secret"));
        assert!(!redacted.contains("hidden"));
        assert!(redacted.contains("plain status"));
        assert!(redacted.contains("<redacted>"));
    }

    #[test]
    fn leaves_ordinary_status_unchanged() {
        let text = "Connected to qemu:///session. 2 virtual machine(s).";
        assert_eq!(redact_text(text), text);
        assert!(!contains_secret(text));
    }
}
