//! The issue whitelist: what this crate is allowed to ask banto-hub to mint.
//!
//! Issue #332 (2026-09-08 owner comment) turned "`admin` は原則として自動発行
//! しない" into a prohibition, because a self-issued `admin` key survives
//! lockdown through the MCP surface and would be a permanent bypass of it.
//! `write:*` is refused for the same reason in the other direction: nothing
//! that can move a PLC output may be handed out without a human deciding it.
//!
//! The rule is a **whitelist**, not a blacklist, so a future banto-hub scope
//! verb is refused by default until someone deliberately adds it here. It is
//! checked before any network call, so a refused request never reaches the
//! Hub at all.

use crate::error::{Error, ErrorKind, Result};

/// The only scopes this crate will ever ask banto-hub to issue.
///
/// Published Hub keys carry no value scopes. They can write published writable tags.
/// Administrative and ingest permissions are never requested by this client.
pub const ISSUABLE_SCOPES: &[&str] = &[];
pub const DEFAULT_SCOPES: &[&str] = &[];

/// Reject extra permissions and obsolete read/write scopes before any network call.
pub fn validate_issue_scopes(scopes: &[&str]) -> Result<()> {
    for scope in scopes {
        if !ISSUABLE_SCOPES.contains(scope) {
            // The scope string is caller-supplied configuration, never a
            // secret, so echoing it back is safe and makes the refusal
            // actionable.
            return Err(Error::with_detail(ErrorKind::ForbiddenScope, *scope));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn admin_is_never_issuable() {
        for scope in ["admin", "ADMIN", "admin:all", " admin"] {
            let error = validate_issue_scopes(&[scope]).unwrap_err();
            assert_eq!(error.kind(), ErrorKind::ForbiddenScope);
        }
        // Also when smuggled in alongside an allowed scope.
        assert_eq!(
            validate_issue_scopes(&["read", "admin"])
                .unwrap_err()
                .kind(),
            ErrorKind::ForbiddenScope
        );
    }

    #[test]
    fn write_scopes_are_never_issuable() {
        for scope in [
            "write:line1.fast.temp01",
            "write:line1.fast.*",
            "write",
            "Write:line1.fast.temp01",
        ] {
            assert_eq!(
                validate_issue_scopes(&[scope]).unwrap_err().kind(),
                ErrorKind::ForbiddenScope,
                "{scope} must be refused"
            );
        }
    }

    #[test]
    fn only_empty_scopes_pass() {
        validate_issue_scopes(&[]).unwrap();
        for scope in ["read", "read:a.b.*", "ingest:#1"] {
            assert_eq!(
                validate_issue_scopes(&[scope]).unwrap_err().kind(),
                ErrorKind::ForbiddenScope
            );
        }
    }
}
