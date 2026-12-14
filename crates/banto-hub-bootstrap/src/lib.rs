//! `banto-hub-bootstrap` (#332): zero-config banto-hub client bootstrap.
//!
//! A Banto app that wants to read tags from banto-hub has to get an API key
//! from somewhere. Until now that meant an operator opening the Hub's admin
//! screen, issuing a key, and copy-pasting it into the app. This crate
//! automates exactly that, and nothing more:
//!
//! ```text
//! GET /api/local-admin/status          -> still in local_admin?
//!   yes -> POST /api/auth/grant/localAdmin     -> admin grant bearer (loopback only)
//!          POST /api/api-keys  (scopes: [], under the grant) -> plaintext key, once
//!          POST /api/auth/logout (the grant)       -> the grant is dropped
//!          KeyStore::set                           -> OS keyring
//!          GET /api/v1/tags (via banto-tagclient)  -> proof it works
//!   no  -> HubStatus::NeedsPairing (an administrator hands over a key)
//! ```
//!
//! Every endpoint above is banto-hub's own, with exactly these semantics
//! (pinned by `apps/banto-hub/core/tests/client_bootstrap.rs`): the
//! local_admin status route is deliberately unauthenticated; since banto
//! v3.0.0 (ADR-0017, 2026-10-04) the admin router no longer bypasses bearer
//! auth while local_admin is open - instead the Hub hands a **loopback**
//! caller the local_admin grant (a short-lived bearer of the synthetic
//! `admin` identity), which this crate takes for the issue and logs out right
//! after; `GET /api/v1/tags` answers `200 {"tags": []}` on a Hub with no tags
//! yet.
//!
//! # 境界
//!
//! * **The keyring and the settings store are the app's**, behind the
//!   [`KeyStore`] and [`BootstrapState`] traits - the same boundary
//!   `banto-tagclient` draws ("keyring / Tauri はこの crate の外"). This
//!   crate has no OS, database, or Tauri dependency.
//! * **The catalog is `banto-tagclient`'s.** The connection check calls
//!   [`RestClient::fetch_catalog`](banto_tagclient::RestClient::fetch_catalog);
//!   this crate never parses a catalog body. The only requests it makes
//!   itself are the two admin endpoints above and a status-only probe used
//!   to tell `401` from `403` (see [`Bootstrapper`]'s `verify`).
//! * **Subscribing is not this crate's job.** `TagClientHandle`/`start` is
//!   never called here. [`Bootstrapper::rest_client`] hands out an
//!   authenticated client so the app can own one subscription generation,
//!   but the generation itself - when to start it, when it is still the same
//!   one, when to stop it - belongs to the app (#383 段階1:
//!   `chronogazer_core::hub`).
//!
//! # 固定していること
//!
//! * Issuing is whitelisted to [`ISSUABLE_SCOPES`] (empty; published writable tags can be written). `admin` and
//!   every `write:` form are refused in code, before any network call - a
//!   self-issued `admin` key would outlive lockdown through the MCP surface
//!   and amount to a permanent bypass of it.
//! * A stored key is reused; a key is not minted per launch.
//! * A key name is `{app_id}-{installation_id}-{unix seconds}`, so a
//!   re-bootstrap after keyring loss cannot collide with the old, now
//!   unrecoverable key (banto-hub's `api_keys.name` is UNIQUE and the
//!   plaintext is returned only once).
//! * Revocation happens **only** by an id this installation issued and
//!   recorded. Keys are never listed and matched by name - that would take
//!   another machine's credential away.
//! * [`Bootstrapper::disconnect`] clears local state only; it never revokes.
//! * Lockdown is never undone, worked around, or re-probed for a way in: a
//!   locked-down Hub with no usable key is [`HubStatus::NeedsPairing`], full
//!   stop.
//!
//! # TLS とピン（#644）
//!
//! The Hub is reached either over plain `http` (today's default) or over
//! `https` with a certificate pin (a `banto_tagclient::PinnedHubTls`). The
//! rule is **pin set <=> `https` endpoint**, enforced in one place before any
//! network call: a pin with an `http` endpoint, and an `https` endpoint
//! without a pin, are both [`ErrorKind::InvalidEndpoint`]. Nothing falls back
//! from https to http or from pinned to unpinned, so a process that took the
//! Hub's loopback port while it was stopped never sees the local_admin
//! request or an API key; a pin mismatch is [`UnreachableCause::Transport`].
//!
//! Where the pin comes from is the app's call, made **per endpoint and per
//! operation** through a [`HubTlsSource`]
//! ([`Bootstrapper::with_hub_tls_source`]): one bootstrapper can require a
//! pinned `https` loopback Hub and still reach a LAN Hub over `http`, and a
//! renewed certificate is read again on the next operation.
//! [`Bootstrapper::with_hub_tls`] is the fixed-pin shorthand. The source is
//! asked once per operation, before any network call, and every request of
//! that operation (admin and catalog) uses that one answer. A source that
//! refuses the endpoint or cannot read the pin fails the operation with
//! [`ErrorKind::HubTls`] and its reason; nothing is sent. The pin is held by
//! the app; it is never stored in [`HubRecord`] or the settings store.
//!
//! # 同一 PC 限定
//!
//! banto-hub refuses to start on a non-loopback bind while local_admin is
//! open (`enforce_loopback_when_local_admin`, tag-server-design.md §5.6),
//! and the local_admin grant is issued only to a loopback peer
//! (`require_loopback_peer`, ADR-0017). Self-issuing is therefore limited to
//! an app running on the same machine as the Hub - a third party on the LAN
//! cannot reach the open window at all. An app on another machine uses
//! [`Bootstrapper::adopt_manual_key`] with a key an administrator issued.

mod admin;
mod bootstrap;
pub mod error;
pub mod scopes;
pub mod state;
pub mod status;
#[cfg(test)]
mod test_support;

pub use bootstrap::{Bootstrapper, HubTlsSource};
pub use error::{Error, ErrorKind, Result};
/// The normalized base URL a [`HubTlsSource`] is asked about.
pub use reqwest::Url;
pub use scopes::{validate_issue_scopes, DEFAULT_SCOPES, ISSUABLE_SCOPES};
pub use state::{BootstrapState, HubRecord, KeyStore};
pub use status::{CredentialIdentity, HubConnection, HubStatus, UnreachableCause};
