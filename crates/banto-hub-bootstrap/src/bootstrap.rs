//! [`Bootstrapper`]: the whole "zero-config" flow, app-independent.
//!
//! Reuse an already-issued key if there is one; otherwise ask the Hub
//! whether it is still in local_admin mode and, only then, take the
//! local_admin grant (`POST /api/auth/grant/localAdmin`, banto v3.0.0
//! ADR-0017), mint one published key with no extra scopes for this installation under it,
//! log the grant out, hand the plaintext straight to the [`KeyStore`], and
//! prove the result by reading the catalog through `banto-tagclient`.

use std::hash::{BuildHasher, RandomState};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use banto_tagclient::{
    Endpoint, ErrorKind as TagErrorKind, PinnedHubTls, RestClient, SecretApiKey,
};
use reqwest::Url;
use zeroize::Zeroizing;

use crate::admin::{
    base_url, keyring_account, AdminClient, GrantOutcome, IssueOutcome, ProbedStatus,
};
use crate::error::{Error, ErrorKind, Result};
use crate::scopes::{validate_issue_scopes, DEFAULT_SCOPES};
use crate::state::{BootstrapState, HubRecord, KeyStore};
use crate::status::{CredentialIdentity, HubConnection, HubStatus, UnreachableCause};

/// One app's Hub bootstrap.
///
/// Cheap to build and safe to share (`Arc` inside); it holds no connection
/// and no credential of its own - the key always comes from, and goes back
/// to, the [`KeyStore`].
pub struct Bootstrapper {
    app_id: String,
    installation_id: String,
    keys: Arc<dyn KeyStore>,
    state: Arc<dyn BootstrapState>,
    /// Seed for [`CredentialIdentity`] (#446). Random per bootstrapper, so an
    /// identity means nothing outside this process.
    identity_seed: RandomState,
    /// Where the certificate pin for an endpoint comes from (#644). Asked
    /// once per operation; see [`HubTlsSource`] and
    /// [`with_hub_tls_source`](Self::with_hub_tls_source).
    hub_tls: Arc<dyn HubTlsSource>,
}

/// Decides, per endpoint, whether the Hub is reached over `https` with a
/// certificate pin or over plain `http` (#644).
///
/// [`Bootstrapper`] asks this **once per operation**, before any network
/// call, with the normalized base URL of the endpoint the operation is about
/// (the saved one for `status`/`refresh_catalog`/`rest_client`, the given
/// one for `connect`/`adopt_manual_key`). Everything that operation sends -
/// the admin requests and the catalog read - uses the one answer, so a pin
/// is never read twice within one operation. Because it is asked again on
/// the next operation, a renewed Hub certificate is picked up without
/// rebuilding the bootstrapper.
///
/// * `Ok(Some(pins))` - the endpoint must be `https`, and only the pinned
///   certificate is trusted.
/// * `Ok(None)` - the endpoint must be plain `http`.
/// * `Err(error)` - the app refuses this endpoint (for example a loopback
///   `http` endpoint where the app requires TLS) or cannot supply its pin
///   (the Hub's certificate could not be read). Use
///   [`ErrorKind::HubTls`] with a short reason the settings screen can show
///   as is; the operation fails with that error and nothing is sent. The
///   reason must not contain a key or an endpoint path prefix.
///
/// The answer is still checked against the endpoint's scheme ("pin set <=>
/// `https`", [`ErrorKind::InvalidEndpoint`] otherwise), so a source cannot
/// make the bootstrapper send an `https` request unpinned or a pinned
/// request over `http`.
pub trait HubTlsSource: Send + Sync {
    fn pins_for(&self, base: &Url) -> Result<Option<PinnedHubTls>>;
}

/// The default source: no pin, so every endpoint must be plain `http`.
struct PlainHttp;

impl HubTlsSource for PlainHttp {
    fn pins_for(&self, _base: &Url) -> Result<Option<PinnedHubTls>> {
        Ok(None)
    }
}

/// [`Bootstrapper::with_hub_tls`]: the same pin for every endpoint.
struct FixedPin(PinnedHubTls);

impl HubTlsSource for FixedPin {
    fn pins_for(&self, _base: &Url) -> Result<Option<PinnedHubTls>> {
        Ok(Some(self.0.clone()))
    }
}

/// One operation's endpoint: the normalized base and the pin the
/// [`HubTlsSource`] gave for it, already checked against each other.
struct Resolved {
    base: Url,
    pins: Option<PinnedHubTls>,
}

impl Bootstrapper {
    /// `app_id` is the short, stable app name that prefixes every key this
    /// installation issues (`chronogazer`, `relay-wright`, ...).
    ///
    /// `installation_id` is generated and persisted **by the app** (a UUID
    /// v4 or equivalent 128-bit random value): this crate has no storage of
    /// its own to keep it in, and the app already owns the settings store
    /// where it belongs. It appears in both the issued key's name (so the
    /// Hub's audit trail can tell two installations apart - the actor is
    /// always the synthetic `ローカル管理モード` identity) and the keyring
    /// account.
    pub fn new(
        app_id: impl Into<String>,
        installation_id: impl Into<String>,
        keys: Arc<dyn KeyStore>,
        state: Arc<dyn BootstrapState>,
    ) -> Self {
        Self {
            app_id: app_id.into(),
            installation_id: installation_id.into(),
            keys,
            state,
            identity_seed: RandomState::new(),
            hub_tls: Arc::new(PlainHttp),
        }
    }

    /// Talk to the Hub over TLS, trusting only the pinned certificate (#644).
    ///
    /// With a pin the endpoint must be `https`; without one it must be
    /// `http` (today's behaviour). The two never mix: a pin with an `http`
    /// endpoint, or an `https` endpoint without a pin, is
    /// [`ErrorKind::InvalidEndpoint`] before any network call, and nothing
    /// falls back from https to http or from pinned to unpinned. A pin that
    /// does not match the server surfaces as
    /// [`UnreachableCause::Transport`]: nothing trusted answered, and no
    /// credential was sent.
    ///
    /// The same pin for every endpoint (a [`HubTlsSource`] that always
    /// answers `Some(pins)`); an app that reaches some Hubs over `http` and
    /// others over pinned `https` uses
    /// [`with_hub_tls_source`](Self::with_hub_tls_source) instead.
    #[must_use]
    pub fn with_hub_tls(self, pins: PinnedHubTls) -> Self {
        self.with_hub_tls_source(Arc::new(FixedPin(pins)))
    }

    /// Decide the pin per endpoint and per operation (#644). See
    /// [`HubTlsSource`]: the source is asked once per operation before any
    /// network call, its error fails the operation as is, and its answer
    /// still has to agree with the endpoint's scheme.
    #[must_use]
    pub fn with_hub_tls_source(mut self, source: Arc<dyn HubTlsSource>) -> Self {
        self.hub_tls = source;
        self
    }

    /// The one place the "pin set <=> `https`" rule is enforced. Parses the
    /// endpoint, asks the [`HubTlsSource`] once, and checks the rule before
    /// any client is built.
    fn resolve(&self, endpoint: &str) -> Result<Resolved> {
        let base = base_url(endpoint)?;
        let pins = self.hub_tls.pins_for(&base)?;
        if pins.is_some() != (base.scheme() == "https") {
            return Err(Error::new(ErrorKind::InvalidEndpoint));
        }
        Ok(Resolved { base, pins })
    }

    fn admin_for(&self, endpoint: &str) -> Result<AdminClient> {
        let Resolved { base, pins } = self.resolve(endpoint)?;
        AdminClient::new(base, pins)
    }

    /// A catalog/subscription client for `endpoint` with the pin this
    /// operation already resolved (`pins` comes from [`Self::resolve`], so
    /// the rule was checked there and the source is not asked again).
    fn rest_client_with(
        endpoint: &str,
        pins: Option<&PinnedHubTls>,
        key: &Zeroizing<String>,
    ) -> Result<RestClient> {
        let tag_endpoint =
            Endpoint::new(endpoint).map_err(|_| Error::new(ErrorKind::InvalidEndpoint))?;
        let secret =
            SecretApiKey::new(key.to_string()).map_err(|_| Error::new(ErrorKind::InvalidKey))?;
        match pins {
            Some(pins) => RestClient::new_pinned(tag_endpoint, secret, pins.clone()),
            None => RestClient::new(tag_endpoint, secret),
        }
        .map_err(|_| Error::new(ErrorKind::InvalidEndpoint))
    }

    /// #446: the identity of the credential stored **now** (saved endpoint +
    /// the key in the [`KeyStore`]), or `None` when nothing usable is stored.
    /// Reads the record and the keyring only - no network. See
    /// [`CredentialIdentity`] for what it is (and is not).
    pub fn stored_credential(&self) -> Result<Option<CredentialIdentity>> {
        let Some(record) = self.state.load()? else {
            return Ok(None);
        };
        let Some(stored) = self.stored_key(&record.keyring_account)? else {
            return Ok(None);
        };
        Ok(Some(self.identity(&record.endpoint, &stored)))
    }

    fn identity(&self, endpoint: &str, key: &str) -> CredentialIdentity {
        CredentialIdentity(self.identity_seed.hash_one((endpoint, key)))
    }

    /// Connect to the saved Hub. At initial setup, the new key can read published tags
    /// and write published writable tags. For a configured Hub, only an explicit
    /// settings action via [Self::reconnect] may replace a missing or rejected key.
    ///
    /// Reusing an existing key is the first thing tried, so restarting the
    /// app does not mint a key per launch. A key is only ever issued when
    /// the Hub reports it is still in local_admin mode; a locked-down Hub
    /// yields [`HubStatus::NeedsPairing`] and nothing else is attempted.
    ///
    /// Pointing this at a different `endpoint` than the saved one starts from
    /// scratch for that Hub: nothing from the old record (`key_id`,
    /// `key_name`, tag selection) is carried over, and nothing is revoked on
    /// either side - see [`previous_for`](Self::previous_for).
    pub async fn connect(&self, endpoint: &str) -> Result<HubConnection> {
        self.connect_with_scopes(endpoint, DEFAULT_SCOPES).await
    }

    /// [`connect`](Self::connect) with an explicit scope request.
    ///
    /// Only the empty scope list is accepted. New keys still have access to published
    /// values, including writes to writable tags. Admin and ingest are never requested.
    pub async fn connect_with_scopes(
        &self,
        endpoint: &str,
        scopes: &[&str],
    ) -> Result<HubConnection> {
        self.connect_inner(endpoint, scopes, false).await
    }

    /// An explicit settings reset by the user may replace a missing or unusable key.
    /// The new key can write to published writable tags. Never call on startup or retry.
    pub async fn reconnect(&self, endpoint: &str) -> Result<HubConnection> {
        self.connect_inner(endpoint, DEFAULT_SCOPES, true).await
    }

    async fn connect_inner(
        &self,
        endpoint: &str,
        scopes: &[&str],
        replace: bool,
    ) -> Result<HubConnection> {
        validate_issue_scopes(scopes)?;
        let admin = self.admin_for(endpoint)?;
        // Only a record for THIS endpoint may contribute a `key_id` (see
        // `previous_for`): ids are per-Hub row ids, so carrying one across a
        // switch would revoke an unrelated key on the new Hub.
        let previous = self.previous_for(admin.base())?;
        let account = self.account_for(admin.base(), previous.as_ref());

        // 1. Reuse. A stored key that still authenticates means no issue
        //    request at all.
        if let Some(stored) = self.stored_key(&account)? {
            let connection = self.verify(&admin, endpoint, &stored).await?;
            match connection.status {
                HubStatus::Connected { .. } => {
                    self.save_record(
                        endpoint,
                        &account,
                        previous.as_ref(),
                        previous.as_ref().and_then(|record| record.key_id),
                        previous.as_ref().and_then(|record| record.key_name.clone()),
                    )?;
                    return Ok(connection);
                }
                // Nothing answered: do not escalate to issuing a second key
                // against a Hub we cannot even talk to.
                HubStatus::Unreachable { .. } => return Ok(connection),
                // #446: a tripped key is still this installation's key - an
                // administrator clears the trip and it works again. Revoking
                // it and issuing another would throw away exactly what the
                // screen tells the operator to keep.
                HubStatus::KeyTripped => return Ok(connection),
                // Authentication failures and legacy read restrictions never trigger
                // a silent replacement with a broader key.
                _ if !replace => return Ok(connection),
                _ => {}
            }
        } else if previous.is_some() && !replace {
            return Ok(HubConnection::failed(HubStatus::AuthFailed));
        }

        // 2. LocalAdmin gate. An unknown answer is never treated as
        //    "not locked down".
        match admin.locked_down().await {
            Ok(true) => return Ok(HubConnection::failed(HubStatus::NeedsPairing)),
            Ok(false) => {}
            Err(cause) => return Ok(HubConnection::failed(HubStatus::unreachable(cause))),
        }

        // 3. The local_admin grant (banto v3.0.0 ADR-0017): the admin
        //    router takes no request without a bearer, and this is the one
        //    bearer a credential-less, same-machine caller can get. Refused
        //    (locked down meanwhile, not loopback, no such grant) is "needs
        //    pairing" - exactly like a locked-down status.
        let grant = match admin.grant().await {
            GrantOutcome::Granted(grant) => grant,
            GrantOutcome::Refused => return Ok(HubConnection::failed(HubStatus::NeedsPairing)),
            GrantOutcome::Failed(cause) => {
                return Ok(HubConnection::failed(HubStatus::unreachable(cause)))
            }
        };

        // 4.-7. Everything that needs the grant, then the grant is logged out
        //    on EVERY path (success, refusal, keyring failure) before the
        //    result is acted on - an admin-equivalent token must not outlive
        //    the few requests it was taken for.
        let issued = self
            .issue_under_grant(
                &admin,
                endpoint,
                scopes,
                previous.as_ref(),
                &account,
                &grant,
            )
            .await;
        admin.logout(&grant).await;
        drop(grant);
        let key = match issued? {
            IssuedUnderGrant::Key(key) => key,
            IssuedUnderGrant::Failed(connection) => return Ok(connection),
        };

        // 8. Prove it. Reachability alone is not "authenticated".
        self.verify(&admin, endpoint, &key).await
    }

    /// Steps 4-7 of [`connect_with_scopes`](Self::connect_with_scopes) - the
    /// part that runs under the local_admin grant. Returns the plaintext
    /// of the new key (already in the keyring, record saved) or the failed
    /// connection to report; `Err` only for a keyring failure (the key is
    /// revoked again first). Split out so the caller can log the grant out
    /// on every path with one statement.
    async fn issue_under_grant(
        &self,
        admin: &AdminClient,
        endpoint: &str,
        scopes: &[&str],
        previous: Option<&HubRecord>,
        account: &str,
        grant: &str,
    ) -> Result<IssuedUnderGrant> {
        // 4. Revoke the key this installation issued last time **against this
        //    same Hub**, if any. Best effort, and only ever by id (see
        //    `AdminClient::revoke` and `previous_for`).
        if let Some(previous_id) = previous.and_then(|record| record.key_id) {
            if !admin.revoke(previous_id, grant).await {
                tracing::info!(
                    "the previously issued banto-hub API key could not be revoked; continuing"
                );
            }
        }

        // 5. Issue, retrying once with a later timestamp if the name clashed.
        let issued = match self.issue_with_retry(admin, scopes, grant).await {
            IssueResult::Issued(issued) => issued,
            IssueResult::NeedsPairing => {
                return Ok(IssuedUnderGrant::Failed(HubConnection::failed(
                    HubStatus::NeedsPairing,
                )))
            }
            IssueResult::Failed(cause) => {
                return Ok(IssuedUnderGrant::Failed(HubConnection::failed(
                    HubStatus::unreachable(cause),
                )))
            }
        };

        // 6. The plaintext goes straight to the keyring. If it cannot be
        //    kept, the key is revoked again rather than left dangling on the
        //    Hub with nobody holding it.
        if let Err(error) = self.keys.set(account, &issued.key) {
            admin.revoke(issued.id, grant).await;
            return Err(error);
        }

        // 7. Persist the non-secret record.
        self.save_record(
            endpoint,
            account,
            previous,
            Some(issued.id),
            Some(issued.name.clone()),
        )?;
        Ok(IssuedUnderGrant::Key(issued.key))
    }

    /// Adopt a key an administrator issued by hand - the way out of
    /// [`HubStatus::NeedsPairing`] on an already locked-down Hub.
    ///
    /// The key is checked against the catalog first and only stored once it
    /// works, so a typo never replaces a working credential. `key_id` stays
    /// `None`: a pasted key does not come with the Hub-assigned id, and this
    /// crate refuses to go looking for one by name.
    pub async fn adopt_manual_key(&self, endpoint: &str, key: String) -> Result<HubConnection> {
        let admin = self.admin_for(endpoint)?;
        let previous = self.previous_for(admin.base())?;
        let account = self.account_for(admin.base(), previous.as_ref());
        let key = Zeroizing::new(key);
        let connection = self.verify(&admin, endpoint, &key).await?;
        if !connection.status.is_connected() {
            return Ok(connection);
        }
        self.keys.set(&account, &key)?;
        self.save_record(endpoint, &account, previous.as_ref(), None, None)?;
        Ok(connection)
    }

    /// Check the saved connection without issuing anything.
    ///
    /// Distinct from [`connect`](Self::connect) on purpose: opening the
    /// settings screen must never mint a key as a side effect.
    pub async fn status(&self) -> Result<HubStatus> {
        let Some(record) = self.state.load()? else {
            return Ok(HubStatus::NotConfigured);
        };
        let admin = self.admin_for(&record.endpoint)?;
        let Some(stored) = self.stored_key(&record.keyring_account)? else {
            // The record survived but the keyring entry did not (a new
            // Windows user, a cleared store, a reinstall). Reconnecting
            // re-issues while the Hub is still in local_admin mode, which
            // is exactly what `AuthFailed` tells the operator to do.
            return Ok(HubStatus::AuthFailed);
        };
        Ok(self.verify(&admin, &record.endpoint, &stored).await?.status)
    }

    /// Re-read the catalog with the saved connection. Never issues.
    ///
    /// Returns the full [`HubConnection`] rather than a bare
    /// [`CatalogSnapshot`] so a refresh that fails can still be shown as one
    /// of the six states instead of a generic error - the same reason
    /// `catalog` is `None` (not an empty snapshot) on failure.
    pub async fn refresh_catalog(&self) -> Result<HubConnection> {
        let Some(record) = self.state.load()? else {
            return Err(Error::new(ErrorKind::NotConfigured));
        };
        let admin = self.admin_for(&record.endpoint)?;
        let Some(stored) = self.stored_key(&record.keyring_account)? else {
            return Ok(HubConnection::failed(HubStatus::AuthFailed));
        };
        self.verify(&admin, &record.endpoint, &stored).await
    }

    /// The saved record, if any (endpoint, key name, tag selection).
    pub fn record(&self) -> Result<Option<HubRecord>> {
        self.state.load()
    }

    /// An authenticated [`RestClient`] built from the saved endpoint and the
    /// key kept in the [`KeyStore`].
    ///
    /// `Ok(None)` means "no client can be built": either nothing is
    /// configured yet, or the keyring holds no entry for the saved account
    /// (a cleared store, a new Windows user, or a runtime with no keyring at
    /// all such as `banto-serve`'s `UnavailableKeyStore`). It is deliberately
    /// **not** an error and carries no verdict about the Hub: telling
    /// `AuthFailed` apart from `Forbidden` is [`status`](Self::status)'s job,
    /// and duplicating that classification here would give callers a second,
    /// divergent source of truth for the six states.
    ///
    /// The returned client is meant to be handed to
    /// [`RestClient::start`](banto_tagclient::RestClient::start) so the
    /// application can own one subscription generation. The `Bootstrapper`
    /// does **not** own that generation - starting, fingerprinting and
    /// shutting it down is the application's work (see
    /// `chronogazer_core::hub`'s `reconcile`).
    ///
    /// The plaintext key never leaves this crate: it lives in a
    /// `Zeroizing<String>` just long enough to move into the opaque
    /// [`SecretApiKey`], and there is deliberately no accessor that hands a
    /// `String` back out.
    pub fn rest_client(&self) -> Result<Option<RestClient>> {
        let Some(record) = self.state.load()? else {
            return Ok(None);
        };
        let Some(stored) = self.stored_key(&record.keyring_account)? else {
            return Ok(None);
        };
        let Resolved { pins, .. } = self.resolve(&record.endpoint)?;
        Ok(Some(Self::rest_client_with(
            &record.endpoint,
            pins.as_ref(),
            &stored,
        )?))
    }

    /// Persist the operator's tag selection. An empty selection is valid.
    pub fn set_selected_tags(&self, tags: Vec<String>) -> Result<()> {
        let mut record = self
            .state
            .load()?
            .ok_or_else(|| Error::new(ErrorKind::NotConfigured))?;
        record.selected_tags = tags;
        self.state.save(&record)
    }

    /// Forget this Hub locally: drop the stored key and the saved record.
    ///
    /// The Hub-side key is deliberately **not** revoked. Revocation is an
    /// administrator's decision about a shared server, and "I removed this
    /// app's local configuration" is not that decision; the key remains
    /// visible and revocable in the Hub's own API-key screen.
    pub fn disconnect(&self) -> Result<()> {
        if let Some(record) = self.state.load()? {
            // Best effort: a keyring that is already gone must not stop the
            // local configuration from being cleared.
            if let Err(error) = self.keys.delete(&record.keyring_account) {
                tracing::info!(
                    kind = error.kind().as_str(),
                    "the stored banto-hub key could not be deleted; clearing the record anyway"
                );
            }
        }
        self.state.clear()
    }

    fn stored_key(&self, account: &str) -> Result<Option<Zeroizing<String>>> {
        Ok(self.keys.get(account)?.map(Zeroizing::new))
    }

    /// The saved record, but **only if it belongs to `base`**.
    ///
    /// `key_id`, `key_name` and `keyring_account` are properties of one
    /// (endpoint, installation) pair, not of the installation alone: a
    /// banto-hub `api_keys.id` is a row id in *that* Hub's database, so two
    /// Hubs hand out the same small integers to completely unrelated keys.
    /// Reading a `key_id` saved against Hub A and revoking it on Hub B would
    /// take away a stranger's credential - exactly the failure mode the
    /// "revoke only ids we issued ourselves" rule exists to prevent. The
    /// same reasoning applies to reusing A's `key_name` in B's record.
    ///
    /// Endpoints are compared **normalized** (`base_url`, the same
    /// normalization `banto_tagclient::Endpoint::new` performs), so
    /// `http://host:3100`, `http://host:3100/` and a re-typed equivalent all
    /// count as the same Hub. A saved endpoint that no longer parses is
    /// treated as "not this one".
    ///
    /// `installation_id` is deliberately NOT endpoint-scoped: it identifies
    /// this installation, and stays the same wherever it connects.
    ///
    /// v1 keeps exactly one record, so switching to another Hub **forgets**
    /// the previous endpoint's `key_id`. Its key stays on that Hub and in the
    /// OS keyring under that Hub's own account; coming back later reuses the
    /// keyring entry if it still works, and otherwise issues a fresh key
    /// under a new name. Leaving the old key alone is the same principle as
    /// never touching another installation's key.
    /// Which [`KeyStore`] account this Hub's key is filed under.
    ///
    /// A record for this same endpoint is authoritative: it names the account
    /// the key was actually written to, which may have been spelled by an
    /// earlier version of [`keyring_account`] (the path prefix was added
    /// later). Honouring it means an upgrade does not orphan a working key
    /// and silently re-issue. Only a Hub with no record yet gets the current
    /// spelling.
    ///
    /// [`KeyStore`]: crate::KeyStore
    fn account_for(&self, base: &Url, previous: Option<&HubRecord>) -> String {
        previous
            .map(|record| record.keyring_account.clone())
            .unwrap_or_else(|| keyring_account(base, &self.installation_id))
    }

    fn previous_for(&self, base: &Url) -> Result<Option<HubRecord>> {
        Ok(self.state.load()?.filter(|record| {
            base_url(&record.endpoint).is_ok_and(|previous_base| &previous_base == base)
        }))
    }

    /// `{app_id}-{installation_id}-{unix seconds}`.
    ///
    /// The timestamp is what makes a re-bootstrap after keyring loss work:
    /// banto-hub's `api_keys.name` is UNIQUE and the plaintext of the old
    /// key is unrecoverable, so a fixed name would collide forever.
    fn key_name(&self, issued_at: u64) -> String {
        format!("{}-{}-{issued_at}", self.app_id, self.installation_id)
    }

    async fn issue_with_retry(
        &self,
        admin: &AdminClient,
        scopes: &[&str],
        grant: &str,
    ) -> IssueResult {
        let issued_at = unix_seconds();
        match admin.issue(&self.key_name(issued_at), scopes, grant).await {
            IssueOutcome::Issued(issued) => IssueResult::Issued(issued),
            IssueOutcome::Unauthenticated => IssueResult::NeedsPairing,
            IssueOutcome::Failed(cause) => IssueResult::Failed(cause),
            // A same-second re-bootstrap is the only realistic way to hit
            // this; one bumped-timestamp retry covers it without a loop
            // that could hammer the Hub.
            IssueOutcome::DuplicateName => {
                match admin
                    .issue(&self.key_name(issued_at + 1), scopes, grant)
                    .await
                {
                    IssueOutcome::Issued(issued) => IssueResult::Issued(issued),
                    IssueOutcome::Unauthenticated => IssueResult::NeedsPairing,
                    IssueOutcome::DuplicateName => {
                        IssueResult::Failed(UnreachableCause::ServerError)
                    }
                    IssueOutcome::Failed(cause) => IssueResult::Failed(cause),
                }
            }
        }
    }

    /// Read `GET /api/v1/tags` through `banto-tagclient` and classify the
    /// outcome into one of the six states.
    ///
    /// A `200` with zero tags is [`HubStatus::Connected`] with
    /// `tag_count: 0` - never an error, never an empty list standing in for
    /// one.
    async fn verify(
        &self,
        admin: &AdminClient,
        endpoint: &str,
        key: &Zeroizing<String>,
    ) -> Result<HubConnection> {
        // The pin this operation resolved for the admin client - not a second
        // answer from the source (see `HubTlsSource`).
        let client = Self::rest_client_with(endpoint, admin.pins(), key)?;
        let judged = self.identity(endpoint, key);

        let connection = match client.fetch_catalog().await {
            Ok(catalog) => HubConnection::connected(catalog),
            Err(error) => HubConnection::failed(match error.kind() {
                // `banto-tagclient` collapses 401 and 403 into one kind;
                // the split the UI needs is recovered with a status-only
                // probe (see `AdminClient::probe_tags_status`).
                TagErrorKind::Unauthorized => rejection_status(admin.probe_tags_status(key).await),
                TagErrorKind::CatalogUnavailable => {
                    HubStatus::unreachable(UnreachableCause::ServerError)
                }
                TagErrorKind::ProtocolError => HubStatus::unreachable(UnreachableCause::Protocol),
                TagErrorKind::InvalidEndpoint => {
                    HubStatus::unreachable(UnreachableCause::InvalidEndpoint)
                }
                _ => HubStatus::unreachable(UnreachableCause::Transport),
            }),
        };
        // #446: the verdict is about exactly this (endpoint, key) - which may
        // or may not be the stored one (see `HubConnection::judged`).
        Ok(connection.judging(judged))
    }

    fn save_record(
        &self,
        endpoint: &str,
        account: &str,
        previous: Option<&HubRecord>,
        key_id: Option<i64>,
        key_name: Option<String>,
    ) -> Result<()> {
        // The tag selection is the operator's, not the bootstrap's: carry it
        // across a re-issue against the same Hub. `previous` has already been
        // narrowed to this endpoint by `previous_for`, so a switch to another
        // Hub starts with an empty selection (the names would refer to a
        // different catalog) and with no `key_id`/`key_name` carried over.
        let selected_tags = previous
            .map(|record| record.selected_tags.clone())
            .unwrap_or_default();
        self.state.save(&HubRecord {
            endpoint: endpoint.to_owned(),
            installation_id: self.installation_id.clone(),
            key_id,
            key_name,
            keyring_account: account.to_owned(),
            selected_tags,
        })
    }
}

enum IssueResult {
    Issued(crate::admin::IssuedKey),
    NeedsPairing,
    Failed(UnreachableCause),
}

/// What [`Bootstrapper::issue_under_grant`] produced.
enum IssuedUnderGrant {
    /// A new key, already in the keyring and recorded.
    Key(Zeroizing<String>),
    /// The connection to report instead (needs pairing / unreachable).
    Failed(HubConnection),
}

/// The one place a [`RestClient`] is assembled: shared by
/// [`Bootstrapper::verify`] (which proves a key by reading the catalog) and
/// [`Bootstrapper::rest_client`] (which hands the same client to the
/// application for a subscription), so the two can never drift apart in how
/// the endpoint is normalized or the key is wrapped.
/// Which state a catalog rejection (`banto-tagclient`'s single
/// `Unauthorized` for 401 and 403) becomes, from the status-only probe
/// (pure, table-tested).
///
/// | probe | state |
/// | --- | --- |
/// | `403` + `{"error": "key_tripped"}` | [`HubStatus::KeyTripped`] (#446: the same key works again once an administrator clears the trip) |
/// | `403` otherwise | [`HubStatus::Forbidden`] (authenticates, no read scope) |
/// | `401`, anything else, or no answer | [`HubStatus::AuthFailed`] |
///
/// Revoked, expired, and unknown keys all answer the same `401` on REST
/// (banto-hub does not tell them apart there, by design), so they stay one
/// state; the reason only reaches a client through the stream's close frame
/// (`banto_tagclient::close`).
fn rejection_status(probe: Option<ProbedStatus>) -> HubStatus {
    match probe {
        Some(ProbedStatus {
            status: 403,
            key_tripped: true,
        }) => HubStatus::KeyTripped,
        Some(ProbedStatus { status: 403, .. }) => HubStatus::Forbidden,
        _ => HubStatus::AuthFailed,
    }
}

fn unix_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;
    use crate::state::memory::{MemoryKeyStore, MemoryState};
    use crate::test_support::{
        catalog_body, duplicate_name_body, grant_body, issued_body, local_admin_body, MockHub,
        Reply, TestCertificate,
    };

    const APP_ID: &str = "chronogazer";
    const INSTALLATION: &str = "11111111-2222-4333-8444-555555555555";
    const STATUS_ROUTE: &str = "GET /api/local-admin/status";
    const GRANT_ROUTE: &str = "POST /api/auth/grant/localAdmin";
    const LOGOUT_ROUTE: &str = "POST /api/auth/logout";
    const ISSUE_ROUTE: &str = "POST /api/api-keys";
    const TAGS_ROUTE: &str = "GET /api/v1/tags";
    /// The local_admin grant the scripted Hub hands out (see [`routes`]).
    const GRANT_TOKEN: &str = "grant-token-0001";

    fn key() -> String {
        ["bh", "_", "abcd1234", "_", "opaque-secret"].concat()
    }

    /// A route table. Unless a test scripts them itself, the local_admin
    /// grant (banto v3.0.0) is handed out and the logout is accepted, so the
    /// pre-v3 tests keep describing the issue/revoke/catalog turns they are
    /// about; the grant turns themselves are pinned by
    /// `a_fresh_install_issues_one_read_key_and_zero_tags_is_connected` and
    /// `a_refused_grant_is_needs_pairing_and_nothing_is_issued`.
    fn routes(pairs: Vec<(&str, Vec<Reply>)>) -> HashMap<String, Vec<Reply>> {
        let mut table: HashMap<String, Vec<Reply>> = pairs
            .into_iter()
            .map(|(route, replies)| (route.to_owned(), replies))
            .collect();
        table
            .entry(GRANT_ROUTE.to_owned())
            .or_insert_with(|| vec![(200, grant_body(GRANT_TOKEN))]);
        table
            .entry(LOGOUT_ROUTE.to_owned())
            .or_insert_with(|| vec![(200, String::from(r#"{"success":true}"#))]);
        table
    }

    fn harness(keys: Arc<MemoryKeyStore>, state: Arc<MemoryState>) -> Bootstrapper {
        Bootstrapper::new(APP_ID, INSTALLATION, keys, state)
    }

    fn account_for(hub: &MockHub) -> String {
        keyring_account(&base_url(&hub.endpoint()).unwrap(), INSTALLATION)
    }

    fn seeded_record(hub: &MockHub, key_id: Option<i64>) -> HubRecord {
        HubRecord {
            endpoint: hub.endpoint(),
            installation_id: INSTALLATION.to_owned(),
            key_id,
            key_name: Some(format!("{APP_ID}-{INSTALLATION}-1000")),
            keyring_account: account_for(hub),
            selected_tags: vec!["line1.fast.tag0".to_owned()],
        }
    }

    #[tokio::test]
    async fn a_stored_key_is_reused_without_issuing_anything() {
        let hub = MockHub::start(routes(vec![(TAGS_ROUTE, vec![(200, catalog_body(2))])]));
        let keys = Arc::new(MemoryKeyStore::new());
        keys.set(&account_for(&hub), &key()).unwrap();
        let state = Arc::new(MemoryState::seeded(seeded_record(&hub, Some(7))));
        let bootstrapper = harness(Arc::clone(&keys), Arc::clone(&state));

        let connection = bootstrapper.connect(&hub.endpoint()).await.unwrap();

        assert_eq!(connection.status, HubStatus::Connected { tag_count: 2 });
        assert_eq!(connection.catalog.unwrap().tags.len(), 2);
        assert_eq!(hub.hit_count(ISSUE_ROUTE), 0, "no key may be issued");
        assert_eq!(hub.hit_count(STATUS_ROUTE), 0);
        assert_eq!(hub.hit_count(GRANT_ROUTE), 0, "no grant is taken either");
        // The operator's selection survives a reconnect.
        assert_eq!(
            state.load().unwrap().unwrap().selected_tags,
            vec!["line1.fast.tag0".to_owned()]
        );
    }

    fn tls_harness(pem: &str) -> (Bootstrapper, Arc<MemoryKeyStore>, Arc<MemoryState>) {
        let keys = Arc::new(MemoryKeyStore::new());
        let state = Arc::new(MemoryState::new());
        let pins = PinnedHubTls::from_pem(&[pem.to_owned()]).unwrap();
        (
            harness(Arc::clone(&keys), Arc::clone(&state)).with_hub_tls(pins),
            keys,
            state,
        )
    }

    fn tls_routes() -> HashMap<String, Vec<Reply>> {
        routes(vec![
            (STATUS_ROUTE, vec![(200, local_admin_body(false))]),
            (ISSUE_ROUTE, vec![(201, issued_body(42, "n", &key()))]),
            (TAGS_ROUTE, vec![(200, catalog_body(1))]),
        ])
    }

    #[tokio::test]
    async fn a_pinned_https_hub_issues_and_reads_the_catalog_over_tls() {
        let cert = TestCertificate::generate();
        let hub = MockHub::start_tls(tls_routes(), Arc::clone(&cert.server));
        let (bootstrapper, keys, _state) = tls_harness(&cert.pem);

        let connection = bootstrapper.connect(&hub.endpoint()).await.unwrap();

        assert_eq!(connection.status, HubStatus::Connected { tag_count: 1 });
        // AdminClient (status, grant, issue, logout) and RestClient (catalog)
        // both went through the pinned TLS connection.
        for route in [
            STATUS_ROUTE,
            GRANT_ROUTE,
            ISSUE_ROUTE,
            LOGOUT_ROUTE,
            TAGS_ROUTE,
        ] {
            assert_eq!(hub.hit_count(route), 1, "{route}");
        }
        assert_eq!(keys.get(&account_for(&hub)).unwrap(), Some(key()));
        assert!(bootstrapper.rest_client().unwrap().is_some());
    }

    #[tokio::test]
    async fn a_wrong_pin_is_transport_and_nothing_reaches_the_listener() {
        let real = TestCertificate::generate();
        let other = TestCertificate::generate();
        let hub = MockHub::start_tls(tls_routes(), Arc::clone(&real.server));
        let (bootstrapper, keys, state) = tls_harness(&other.pem);

        // Fresh install: the admin client's first request is the one refused.
        let connection = bootstrapper.connect(&hub.endpoint()).await.unwrap();
        assert_eq!(
            connection.status,
            HubStatus::unreachable(UnreachableCause::Transport)
        );
        assert!(state.load().unwrap().is_none());

        // A stored key: the catalog request is the one refused, so the key
        // is never sent.
        keys.set(&account_for(&hub), &key()).unwrap();
        let connection = bootstrapper.connect(&hub.endpoint()).await.unwrap();
        assert_eq!(
            connection.status,
            HubStatus::unreachable(UnreachableCause::Transport)
        );

        assert!(
            hub.seen().is_empty(),
            "no request line or Authorization header may reach the listener: {:?}",
            hub.seen()
        );
    }

    #[tokio::test]
    async fn the_pin_and_the_endpoint_scheme_must_agree_before_any_connection() {
        let cert = TestCertificate::generate();
        let http_hub = MockHub::start(routes(vec![]));
        let https_hub = MockHub::start_tls(routes(vec![]), Arc::clone(&cert.server));
        let pins = PinnedHubTls::from_pem(std::slice::from_ref(&cert.pem)).unwrap();

        // Pin + http, and no pin + https: refused by `connect` ...
        let (pinned, _, _) = tls_harness(&cert.pem);
        let error = pinned.connect(&http_hub.endpoint()).await.unwrap_err();
        assert_eq!(error.kind(), ErrorKind::InvalidEndpoint);
        let unpinned = harness(
            Arc::new(MemoryKeyStore::new()),
            Arc::new(MemoryState::new()),
        );
        let error = unpinned.connect(&https_hub.endpoint()).await.unwrap_err();
        assert_eq!(error.kind(), ErrorKind::InvalidEndpoint);

        // ... and by `rest_client` for a saved record of the wrong scheme.
        for (hub, pin) in [(&http_hub, Some(pins)), (&https_hub, None)] {
            let keys = Arc::new(MemoryKeyStore::new());
            keys.set(&account_for(hub), &key()).unwrap();
            let state = Arc::new(MemoryState::seeded(seeded_record(hub, None)));
            let mut bootstrapper = harness(keys, state);
            if let Some(pin) = pin {
                bootstrapper = bootstrapper.with_hub_tls(pin);
            }
            assert_eq!(
                bootstrapper.rest_client().err().map(|error| error.kind()),
                Some(ErrorKind::InvalidEndpoint)
            );
        }

        assert!(http_hub.seen().is_empty());
        assert!(https_hub.seen().is_empty());
    }

    /// A [`HubTlsSource`] for the tests: a fixed answer per base URL, and a
    /// log of every base it was asked about.
    struct ScriptedSource {
        answers: Vec<(Url, Result<Option<PinnedHubTls>>)>,
        asked: std::sync::Mutex<Vec<Url>>,
    }

    impl ScriptedSource {
        fn new(answers: Vec<(String, Result<Option<PinnedHubTls>>)>) -> Arc<Self> {
            Arc::new(Self {
                answers: answers
                    .into_iter()
                    .map(|(endpoint, answer)| (base_url(&endpoint).unwrap(), answer))
                    .collect(),
                asked: std::sync::Mutex::new(Vec::new()),
            })
        }

        fn asked(&self) -> usize {
            self.asked.lock().unwrap().len()
        }
    }

    impl HubTlsSource for ScriptedSource {
        fn pins_for(&self, base: &Url) -> Result<Option<PinnedHubTls>> {
            self.asked.lock().unwrap().push(base.clone());
            self.answers
                .iter()
                .find(|(known, _)| known == base)
                .map(|(_, answer)| answer.clone())
                .expect("the source was asked about an unexpected base")
        }
    }

    fn sourced(
        source: &Arc<ScriptedSource>,
    ) -> (Bootstrapper, Arc<MemoryKeyStore>, Arc<MemoryState>) {
        let keys = Arc::new(MemoryKeyStore::new());
        let state = Arc::new(MemoryState::new());
        let bootstrapper = harness(Arc::clone(&keys), Arc::clone(&state))
            .with_hub_tls_source(Arc::clone(source) as Arc<dyn HubTlsSource>);
        (bootstrapper, keys, state)
    }

    #[tokio::test]
    async fn the_source_pins_one_endpoint_and_not_another_once_per_operation() {
        let cert = TestCertificate::generate();
        let pinned_hub = MockHub::start_tls(tls_routes(), Arc::clone(&cert.server));
        let plain_hub = MockHub::start(tls_routes());
        let pins = PinnedHubTls::from_pem(std::slice::from_ref(&cert.pem)).unwrap();
        let source = ScriptedSource::new(vec![
            (pinned_hub.endpoint(), Ok(Some(pins))),
            (plain_hub.endpoint(), Ok(None)),
        ]);
        let (bootstrapper, _keys, _state) = sourced(&source);

        // The pinned endpoint: admin requests and the catalog read all go
        // over TLS, with a single answer from the source.
        let connection = bootstrapper.connect(&pinned_hub.endpoint()).await.unwrap();
        assert_eq!(connection.status, HubStatus::Connected { tag_count: 1 });
        assert_eq!(source.asked(), 1, "one operation asks the source once");
        assert_eq!(pinned_hub.hit_count(TAGS_ROUTE), 1);

        // The saved record is the pinned one: `status` and `rest_client`
        // each ask again (a renewed certificate would be read here).
        assert_eq!(
            bootstrapper.status().await.unwrap(),
            HubStatus::Connected { tag_count: 1 }
        );
        assert_eq!(source.asked(), 2);
        assert!(bootstrapper.rest_client().unwrap().is_some());
        assert_eq!(source.asked(), 3);

        // The same bootstrapper reaches the other endpoint over plain http.
        let connection = bootstrapper.connect(&plain_hub.endpoint()).await.unwrap();
        assert_eq!(connection.status, HubStatus::Connected { tag_count: 1 });
        assert_eq!(source.asked(), 4);
        assert_eq!(plain_hub.hit_count(TAGS_ROUTE), 1);
    }

    #[tokio::test]
    async fn a_source_error_fails_the_operation_before_anything_is_sent() {
        let hub = MockHub::start(tls_routes());
        let refusal = || Error::with_detail(ErrorKind::HubTls, "use https for this Hub");
        let source = ScriptedSource::new(vec![(hub.endpoint(), Err(refusal()))]);
        let (bootstrapper, keys, state) = sourced(&source);

        // A typed endpoint: `connect` and `adopt_manual_key`.
        assert_eq!(
            bootstrapper.connect(&hub.endpoint()).await.unwrap_err(),
            refusal()
        );
        assert_eq!(
            bootstrapper
                .adopt_manual_key(&hub.endpoint(), key())
                .await
                .unwrap_err(),
            refusal()
        );
        assert!(state.load().unwrap().is_none(), "nothing is saved");

        // A saved record the source now refuses (an upgrade from a version
        // that accepted it): `status`, `refresh_catalog` and `rest_client`.
        keys.set(&account_for(&hub), &key()).unwrap();
        state.save(&seeded_record(&hub, Some(7))).unwrap();
        assert_eq!(bootstrapper.status().await.unwrap_err(), refusal());
        assert_eq!(bootstrapper.refresh_catalog().await.unwrap_err(), refusal());
        assert_eq!(bootstrapper.rest_client().unwrap_err(), refusal());
        assert_eq!(
            bootstrapper.connect(&hub.endpoint()).await.unwrap_err(),
            refusal()
        );
        // The key and the record are left alone.
        assert_eq!(keys.get(&account_for(&hub)).unwrap(), Some(key()));
        assert_eq!(state.load().unwrap().unwrap().key_id, Some(7));

        assert!(
            hub.seen().is_empty(),
            "no request may reach the listener: {:?}",
            hub.seen()
        );
    }

    #[tokio::test]
    async fn the_scheme_rule_also_holds_for_a_source_answer() {
        let cert = TestCertificate::generate();
        let http_hub = MockHub::start(tls_routes());
        let https_hub = MockHub::start_tls(tls_routes(), Arc::clone(&cert.server));
        let pins = PinnedHubTls::from_pem(std::slice::from_ref(&cert.pem)).unwrap();
        // A pin for the http endpoint, none for the https one: both wrong.
        let source = ScriptedSource::new(vec![
            (http_hub.endpoint(), Ok(Some(pins))),
            (https_hub.endpoint(), Ok(None)),
        ]);
        let (bootstrapper, keys, state) = sourced(&source);

        for hub in [&http_hub, &https_hub] {
            assert_eq!(
                bootstrapper
                    .connect(&hub.endpoint())
                    .await
                    .unwrap_err()
                    .kind(),
                ErrorKind::InvalidEndpoint
            );
            keys.set(&account_for(hub), &key()).unwrap();
            state.save(&seeded_record(hub, None)).unwrap();
            assert_eq!(
                bootstrapper.rest_client().err().map(|error| error.kind()),
                Some(ErrorKind::InvalidEndpoint)
            );
        }

        assert!(http_hub.seen().is_empty());
        assert!(https_hub.seen().is_empty());
    }

    #[tokio::test]
    async fn a_fresh_install_issues_one_read_key_and_zero_tags_is_connected() {
        let hub = MockHub::start(routes(vec![
            (STATUS_ROUTE, vec![(200, local_admin_body(false))]),
            (ISSUE_ROUTE, vec![(201, issued_body(42, "n", &key()))]),
            (TAGS_ROUTE, vec![(200, catalog_body(0))]),
        ]));
        let keys = Arc::new(MemoryKeyStore::new());
        let state = Arc::new(MemoryState::new());
        let bootstrapper = harness(Arc::clone(&keys), Arc::clone(&state));

        let connection = bootstrapper.connect(&hub.endpoint()).await.unwrap();

        assert_eq!(
            connection.status,
            HubStatus::Connected { tag_count: 0 },
            "an empty catalog is a successful connection, not a failure"
        );
        assert!(connection.catalog.unwrap().tags.is_empty());

        let issue = hub
            .seen()
            .into_iter()
            .find(|request| request.route() == ISSUE_ROUTE)
            .expect("the key must have been issued");
        assert!(issue.body.contains(r#""scopes":[]"#), "{}", issue.body);
        assert!(issue.body.contains(&format!("{APP_ID}-{INSTALLATION}-")));
        assert_eq!(issue.banto_client.as_deref(), Some("banto"));
        // banto v3.0.0: the issue runs under the local_admin grant's bearer
        // (status -> grant -> issue -> logout), and the grant is logged out
        // exactly once, after the issue.
        assert_eq!(
            issue.authorization.as_deref(),
            Some(&format!("Bearer {GRANT_TOKEN}")[..])
        );
        let grant = hub
            .seen()
            .into_iter()
            .find(|request| request.route() == GRANT_ROUTE)
            .expect("the grant must have been taken");
        assert_eq!(grant.authorization, None, "the grant needs no bearer");
        assert_eq!(grant.banto_client.as_deref(), Some("banto"));
        let order: Vec<String> = hub
            .routes_seen()
            .into_iter()
            .filter(|route| route != TAGS_ROUTE)
            .collect();
        assert_eq!(
            order,
            vec![STATUS_ROUTE, GRANT_ROUTE, ISSUE_ROUTE, LOGOUT_ROUTE]
        );
        let logout = hub
            .seen()
            .into_iter()
            .find(|request| request.route() == LOGOUT_ROUTE)
            .expect("the grant must have been logged out");
        assert_eq!(
            logout.authorization.as_deref(),
            Some(&format!("Bearer {GRANT_TOKEN}")[..])
        );

        // The plaintext went to the keyring and only to the keyring.
        assert_eq!(keys.len(), 1);
        let record = state.load().unwrap().unwrap();
        assert_eq!(record.key_id, Some(42));
        assert_eq!(record.keyring_account, account_for(&hub));
        assert!(!serde_json::to_string(&record).unwrap().contains(&key()));

        // `/api/v1/*` must NOT carry the admin CSRF marker.
        let catalog = hub
            .seen()
            .into_iter()
            .find(|request| request.route() == TAGS_ROUTE)
            .expect("the catalog must have been read");
        assert_eq!(catalog.banto_client, None);
        assert_eq!(
            catalog.authorization.as_deref(),
            Some(&format!("Bearer {}", key())[..])
        );
    }

    /// banto v3.0.0: the Hub reports local_admin but refuses the grant to
    /// this caller (`403` - locked down meanwhile, or the app is not on the
    /// Hub's machine; `404` - a Hub without the grant). That is "needs
    /// pairing": nothing is issued, nothing is logged out, nothing is stored.
    #[tokio::test]
    async fn a_refused_grant_is_needs_pairing_and_nothing_is_issued() {
        for status in [403_u16, 404] {
            let hub = MockHub::start(routes(vec![
                (STATUS_ROUTE, vec![(200, local_admin_body(false))]),
                (
                    GRANT_ROUTE,
                    vec![(status, String::from(r#"{"kind":"forbidden"}"#))],
                ),
                (ISSUE_ROUTE, vec![(201, issued_body(42, "n", &key()))]),
            ]));
            let keys = Arc::new(MemoryKeyStore::new());
            let state = Arc::new(MemoryState::new());
            let bootstrapper = harness(Arc::clone(&keys), Arc::clone(&state));

            let connection = bootstrapper.connect(&hub.endpoint()).await.unwrap();

            assert_eq!(connection.status, HubStatus::NeedsPairing, "grant {status}");
            assert_eq!(hub.hit_count(ISSUE_ROUTE), 0);
            assert_eq!(hub.hit_count(LOGOUT_ROUTE), 0);
            assert!(keys.is_empty());
            assert!(state.load().unwrap().is_none());
        }
    }

    #[tokio::test]
    async fn a_locked_down_hub_is_never_self_issued_against() {
        let hub = MockHub::start(routes(vec![(
            STATUS_ROUTE,
            vec![(200, local_admin_body(true))],
        )]));
        let keys = Arc::new(MemoryKeyStore::new());
        let state = Arc::new(MemoryState::new());
        let bootstrapper = harness(Arc::clone(&keys), Arc::clone(&state));

        let connection = bootstrapper.connect(&hub.endpoint()).await.unwrap();

        assert_eq!(connection.status, HubStatus::NeedsPairing);
        assert!(connection.catalog.is_none());
        assert_eq!(hub.hit_count(ISSUE_ROUTE), 0);
        assert!(keys.is_empty());
        assert!(state.load().unwrap().is_none());
    }

    /// #446: the probe's answer -> state, as a table.
    #[test]
    fn a_rejected_catalog_is_classified_by_the_probe() {
        let probe = |status, key_tripped| {
            Some(ProbedStatus {
                status,
                key_tripped,
            })
        };
        for (input, expected) in [
            (probe(403, true), HubStatus::KeyTripped),
            (probe(403, false), HubStatus::Forbidden),
            (probe(401, false), HubStatus::AuthFailed),
            // A `key_tripped` flag is only ever set for a 403; a 401 stays
            // "the key is not valid".
            (probe(401, true), HubStatus::AuthFailed),
            (probe(500, false), HubStatus::AuthFailed),
            (None, HubStatus::AuthFailed),
        ] {
            assert_eq!(rejection_status(input), expected, "{input:?}");
        }
    }

    #[test]
    fn only_the_hubs_key_tripped_body_counts_as_a_trip() {
        use crate::admin::is_key_tripped_body;
        assert!(is_key_tripped_body(br#"{"error":"key_tripped"}"#));
        assert!(is_key_tripped_body(
            br#"{ "error": "key_tripped", "extra": 1 }"#
        ));
        for body in [
            &br#"{"error":"forbidden"}"#[..],
            br#"{"kind":"forbidden","message":"key_tripped"}"#,
            br#"{"error":"KEY_TRIPPED"}"#,
            br#"{"error":null}"#,
            br#"{}"#,
            b"key_tripped",
            b"",
        ] {
            assert!(
                !is_key_tripped_body(body),
                "{}",
                String::from_utf8_lossy(body)
            );
        }
    }

    /// #449 review: every verdict says **which** credential it judged, and it
    /// is compared with the stored one rather than assumed.
    #[tokio::test]
    async fn a_verdict_names_the_credential_it_judged() {
        // The stored key: `refresh_catalog` judges exactly it.
        let hub = MockHub::start(routes(vec![
            (TAGS_ROUTE, vec![(401, String::from("{}"))]),
            (STATUS_ROUTE, vec![(200, local_admin_body(false))]),
            (
                ISSUE_ROUTE,
                vec![(201, issued_body(43, "n2", "bh_second0_other-secret"))],
            ),
        ]));
        let keys = Arc::new(MemoryKeyStore::new());
        keys.set(&account_for(&hub), &key()).unwrap();
        let state = Arc::new(MemoryState::seeded(seeded_record(&hub, None)));
        let bootstrapper = harness(Arc::clone(&keys), Arc::clone(&state));
        let k1 = bootstrapper.stored_credential().unwrap().unwrap();
        let refreshed = bootstrapper.refresh_catalog().await.unwrap();
        assert_eq!(refreshed.judged, Some(k1));

        // A rejected candidate: judged, but never stored.
        let candidate = bootstrapper
            .adopt_manual_key(&hub.endpoint(), "bh_cand0000_candidate".to_owned())
            .await
            .unwrap();
        assert_eq!(candidate.status, HubStatus::AuthFailed);
        assert!(candidate.judged.is_some());
        assert_ne!(candidate.judged, Some(k1));
        assert_eq!(bootstrapper.stored_credential().unwrap(), Some(k1));

        // `reconnect` re-issues (the stored key is rejected): the new key is
        // stored **before** its own check, and the verdict is about it even
        // though that check fails here.
        let connected = bootstrapper.reconnect(&hub.endpoint()).await.unwrap();
        assert_eq!(connected.status, HubStatus::AuthFailed);
        let k2 = bootstrapper.stored_credential().unwrap().unwrap();
        assert_ne!(k2, k1);
        assert_eq!(connected.judged, Some(k2));

        // No key stored: nothing to identify.
        bootstrapper.disconnect().unwrap();
        assert_eq!(bootstrapper.stored_credential().unwrap(), None);
    }

    #[test]
    fn a_credential_identity_does_not_print_its_value() {
        let keys = Arc::new(MemoryKeyStore::new());
        let hub_endpoint = "http://127.0.0.1:1";
        let state = Arc::new(MemoryState::seeded(HubRecord {
            endpoint: hub_endpoint.to_owned(),
            installation_id: INSTALLATION.to_owned(),
            key_id: None,
            key_name: None,
            keyring_account: "account".to_owned(),
            selected_tags: Vec::new(),
        }));
        keys.set("account", &key()).unwrap();
        let identity = harness(keys, state).stored_credential().unwrap().unwrap();
        assert_eq!(format!("{identity:?}"), "CredentialIdentity(..)");
    }

    /// #446: a stored key the Hub reports as tripped (`403 key_tripped`) is
    /// `KeyTripped` for `status`, and `connect` keeps it - no revoke, no
    /// issue, no local_admin check.
    #[tokio::test]
    async fn a_tripped_stored_key_is_key_tripped_and_connect_keeps_it() {
        let hub = MockHub::start(routes(vec![(
            TAGS_ROUTE,
            vec![(403, String::from(r#"{"error":"key_tripped"}"#))],
        )]));
        let keys = Arc::new(MemoryKeyStore::new());
        keys.set(&account_for(&hub), &key()).unwrap();
        let state = Arc::new(MemoryState::seeded(seeded_record(&hub, Some(7))));
        let bootstrapper = harness(Arc::clone(&keys), Arc::clone(&state));

        assert_eq!(bootstrapper.status().await.unwrap(), HubStatus::KeyTripped);
        let connection = bootstrapper.connect(&hub.endpoint()).await.unwrap();
        assert_eq!(connection.status, HubStatus::KeyTripped);
        assert!(connection.catalog.is_none());
        assert_eq!(hub.hit_count(ISSUE_ROUTE), 0, "no second key");
        assert!(
            !hub.routes_seen()
                .iter()
                .any(|route| route.contains("/revoke")),
            "the tripped key is not revoked"
        );
        assert_eq!(keys.get(&account_for(&hub)).unwrap(), Some(key()));
    }

    #[tokio::test]
    async fn an_invalid_stored_key_is_auth_failed_and_a_scopeless_one_is_forbidden() {
        for (status, expected) in [(401, HubStatus::AuthFailed), (403, HubStatus::Forbidden)] {
            let hub = MockHub::start(routes(vec![(
                TAGS_ROUTE,
                vec![(status, String::from("{}")); 2],
            )]));
            let keys = Arc::new(MemoryKeyStore::new());
            keys.set(&account_for(&hub), &key()).unwrap();
            let state = Arc::new(MemoryState::seeded(seeded_record(&hub, Some(7))));
            let bootstrapper = harness(keys, state);

            assert_eq!(bootstrapper.status().await.unwrap(), expected);
            assert_eq!(
                bootstrapper.connect(&hub.endpoint()).await.unwrap().status,
                expected
            );
            assert_eq!(hub.hit_count(ISSUE_ROUTE), 0);
        }
    }

    #[tokio::test]
    async fn an_unreachable_hub_is_unreachable_not_an_empty_catalog() {
        // Bind then drop, so the port is closed but well-formed.
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        drop(listener);

        let keys = Arc::new(MemoryKeyStore::new());
        let state = Arc::new(MemoryState::new());
        let bootstrapper = harness(Arc::clone(&keys), Arc::clone(&state));

        let connection = bootstrapper.connect(&endpoint).await.unwrap();
        assert_eq!(
            connection.status,
            HubStatus::unreachable(UnreachableCause::Transport)
        );
        assert!(connection.catalog.is_none());
        assert!(
            state.load().unwrap().is_none(),
            "a failed connect must not leave a configured record behind"
        );
    }

    #[tokio::test]
    async fn a_server_error_on_the_catalog_is_unreachable_not_forbidden() {
        let hub = MockHub::start(routes(vec![(TAGS_ROUTE, vec![(500, String::from("{}"))])]));
        let keys = Arc::new(MemoryKeyStore::new());
        keys.set(&account_for(&hub), &key()).unwrap();
        let state = Arc::new(MemoryState::seeded(seeded_record(&hub, Some(7))));
        let bootstrapper = harness(keys, state);

        assert_eq!(
            bootstrapper.status().await.unwrap(),
            HubStatus::unreachable(UnreachableCause::ServerError)
        );
    }

    #[tokio::test]
    async fn a_lost_keyring_revokes_the_old_id_and_re_issues_under_a_new_name() {
        let hub = MockHub::start(routes(vec![
            (STATUS_ROUTE, vec![(200, local_admin_body(false))]),
            (ISSUE_ROUTE, vec![(201, issued_body(99, "n", &key()))]),
            (TAGS_ROUTE, vec![(200, catalog_body(1))]),
            (
                "POST /api/api-keys/7/revoke",
                vec![(200, String::from("{}"))],
            ),
        ]));
        let keys = Arc::new(MemoryKeyStore::new());
        let previous = seeded_record(&hub, Some(7));
        let state = Arc::new(MemoryState::seeded(previous.clone()));
        let bootstrapper = harness(Arc::clone(&keys), Arc::clone(&state));

        assert_eq!(
            bootstrapper.connect(&hub.endpoint()).await.unwrap().status,
            HubStatus::AuthFailed
        );
        assert_eq!(hub.hit_count(ISSUE_ROUTE), 0);
        let connection = bootstrapper.reconnect(&hub.endpoint()).await.unwrap();

        assert_eq!(connection.status, HubStatus::Connected { tag_count: 1 });
        assert_eq!(
            hub.hit_count("POST /api/api-keys/7/revoke"),
            1,
            "the id this installation issued last time must be revoked"
        );
        // Never a list-and-guess-by-name revoke.
        assert_eq!(hub.hit_count("GET /api/api-keys"), 0);
        let record = state.load().unwrap().unwrap();
        assert_eq!(record.key_id, Some(99));
        assert_ne!(
            record.key_name, previous.key_name,
            "a new name, not the old one"
        );
        assert_eq!(record.selected_tags, previous.selected_tags);
    }

    /// A `key_id` belongs to one Hub. Pointing the app at a different Hub
    /// must not carry it across: ids are per-Hub row ids, so revoking "id 7"
    /// on the new Hub would take away somebody else's key.
    #[tokio::test]
    async fn switching_endpoints_never_revokes_the_other_hubs_id() {
        let hub_a = MockHub::start(routes(vec![(TAGS_ROUTE, vec![(200, catalog_body(1))])]));
        let keys = Arc::new(MemoryKeyStore::new());
        keys.set(&account_for(&hub_a), &key()).unwrap();
        // As if a previous run had issued id 7 against Hub A.
        let state = Arc::new(MemoryState::seeded(seeded_record(&hub_a, Some(7))));
        let bootstrapper = harness(Arc::clone(&keys), Arc::clone(&state));

        // Hub B: no key for it in the keyring, so it has to issue - and it
        // happens to hand out the same id 7 (row ids are per-Hub).
        let hub_b = MockHub::start(routes(vec![
            (STATUS_ROUTE, vec![(200, local_admin_body(false))]),
            (ISSUE_ROUTE, vec![(201, issued_body(7, "n", &key()))]),
            (TAGS_ROUTE, vec![(200, catalog_body(0))]),
            (
                "POST /api/api-keys/7/revoke",
                vec![(200, String::from("{}"))],
            ),
        ]));

        let connection = bootstrapper.connect(&hub_b.endpoint()).await.unwrap();

        assert_eq!(connection.status, HubStatus::Connected { tag_count: 0 });
        assert_eq!(
            hub_b.hit_count("POST /api/api-keys/7/revoke"),
            0,
            "Hub A's id must never be revoked on Hub B"
        );
        assert_eq!(hub_a.hit_count("POST /api/api-keys/7/revoke"), 0);
        let record = state.load().unwrap().unwrap();
        assert_eq!(record.endpoint, hub_b.endpoint());
        assert_eq!(record.key_id, Some(7), "the id B itself issued");
        assert_eq!(record.keyring_account, account_for(&hub_b));
        assert_ne!(record.keyring_account, account_for(&hub_a));
        assert!(
            record.selected_tags.is_empty(),
            "A's selection refers to A's catalog and must not follow"
        );
    }

    /// v1 keeps exactly one record, so coming back to the first Hub reuses
    /// its keyring entry (no issue request) but no longer knows the id it
    /// issued there - which is safe: a forgotten id is never revoked.
    #[tokio::test]
    async fn returning_to_the_first_endpoint_reuses_its_key_but_has_forgotten_its_id() {
        let hub_a = MockHub::start(routes(vec![(TAGS_ROUTE, vec![(200, catalog_body(1))])]));
        let hub_b = MockHub::start(routes(vec![
            (STATUS_ROUTE, vec![(200, local_admin_body(false))]),
            (ISSUE_ROUTE, vec![(201, issued_body(5, "n", &key()))]),
            (TAGS_ROUTE, vec![(200, catalog_body(0))]),
        ]));
        let keys = Arc::new(MemoryKeyStore::new());
        keys.set(&account_for(&hub_a), &key()).unwrap();
        let state = Arc::new(MemoryState::seeded(seeded_record(&hub_a, Some(7))));
        let bootstrapper = harness(Arc::clone(&keys), Arc::clone(&state));

        bootstrapper.connect(&hub_b.endpoint()).await.unwrap();
        let connection = bootstrapper.connect(&hub_a.endpoint()).await.unwrap();

        assert_eq!(connection.status, HubStatus::Connected { tag_count: 1 });
        assert_eq!(
            hub_a.hit_count(ISSUE_ROUTE),
            0,
            "A's keyring entry still works, so nothing is issued"
        );
        let record = state.load().unwrap().unwrap();
        assert_eq!(record.endpoint, hub_a.endpoint());
        assert_eq!(record.keyring_account, account_for(&hub_a));
        assert_eq!(
            record.key_id, None,
            "the id A issued was forgotten when the record moved to B"
        );
    }

    /// The account spelling gained the path prefix after the first release,
    /// so the record's own `keyring_account` has to win over a freshly
    /// computed one - otherwise an upgrade orphans a working key and
    /// silently issues a second one.
    #[tokio::test]
    async fn a_recorded_keyring_account_is_reused_even_when_its_spelling_is_older() {
        let hub = MockHub::start(routes(vec![
            (STATUS_ROUTE, vec![(200, local_admin_body(false))]),
            (ISSUE_ROUTE, vec![(201, issued_body(1, "n", &key()))]),
            (TAGS_ROUTE, vec![(200, catalog_body(1))]),
        ]));
        // The pre-#382 spelling: host and port only, no path prefix.
        let base = base_url(&hub.endpoint()).unwrap();
        let legacy_account = format!(
            "hub:{}:{}:{INSTALLATION}",
            base.host_str().unwrap(),
            base.port_or_known_default().unwrap()
        );
        assert_ne!(
            legacy_account,
            account_for(&hub),
            "the spelling really did change"
        );

        let keys = Arc::new(MemoryKeyStore::new());
        keys.set(&legacy_account, &key()).unwrap();
        let mut record = seeded_record(&hub, Some(7));
        record.keyring_account = legacy_account.clone();
        let state = Arc::new(MemoryState::seeded(record));
        let bootstrapper = harness(Arc::clone(&keys), Arc::clone(&state));

        let connection = bootstrapper.connect(&hub.endpoint()).await.unwrap();

        assert_eq!(connection.status, HubStatus::Connected { tag_count: 1 });
        assert_eq!(
            hub.hit_count(ISSUE_ROUTE),
            0,
            "the key stored under the old account still works"
        );
        assert_eq!(keys.len(), 1, "no duplicate entry under the new spelling");
        assert_eq!(
            state.load().unwrap().unwrap().keyring_account,
            legacy_account
        );
    }

    /// The endpoint comparison is normalized, not textual: a trailing slash
    /// is the same Hub, so a re-typed URL must not look like a switch.
    #[tokio::test]
    async fn a_differently_spelled_equal_endpoint_is_the_same_hub() {
        let hub = MockHub::start(routes(vec![
            (STATUS_ROUTE, vec![(200, local_admin_body(false))]),
            (ISSUE_ROUTE, vec![(201, issued_body(99, "n", &key()))]),
            (TAGS_ROUTE, vec![(200, catalog_body(1))]),
            (
                "POST /api/api-keys/7/revoke",
                vec![(200, String::from("{}"))],
            ),
        ]));
        // Keyring lost, so this re-issues - which is when the previous id
        // matters.
        let keys = Arc::new(MemoryKeyStore::new());
        let state = Arc::new(MemoryState::seeded(seeded_record(&hub, Some(7))));
        let bootstrapper = harness(keys, Arc::clone(&state));

        let connection = bootstrapper
            .reconnect(&format!("{}/", hub.endpoint()))
            .await
            .unwrap();

        assert_eq!(connection.status, HubStatus::Connected { tag_count: 1 });
        assert_eq!(
            hub.hit_count("POST /api/api-keys/7/revoke"),
            1,
            "a trailing slash must not read as a different Hub"
        );
        assert_eq!(
            state.load().unwrap().unwrap().selected_tags,
            vec!["line1.fast.tag0".to_owned()],
            "the operator's selection survives a re-issue against the same Hub"
        );
    }

    #[tokio::test]
    async fn a_duplicate_name_is_retried_once_with_a_later_timestamp() {
        let hub = MockHub::start(routes(vec![
            (STATUS_ROUTE, vec![(200, local_admin_body(false))]),
            (
                ISSUE_ROUTE,
                vec![
                    (422, duplicate_name_body()),
                    (201, issued_body(5, "n", &key())),
                ],
            ),
            (TAGS_ROUTE, vec![(200, catalog_body(0))]),
        ]));
        let keys = Arc::new(MemoryKeyStore::new());
        let state = Arc::new(MemoryState::new());
        let bootstrapper = harness(Arc::clone(&keys), Arc::clone(&state));

        let connection = bootstrapper.connect(&hub.endpoint()).await.unwrap();

        assert_eq!(connection.status, HubStatus::Connected { tag_count: 0 });
        assert_eq!(hub.hit_count(ISSUE_ROUTE), 2, "exactly one retry");
        let issues: Vec<String> = hub
            .seen()
            .into_iter()
            .filter(|request| request.route() == ISSUE_ROUTE)
            .map(|request| request.body)
            .collect();
        assert_ne!(issues[0], issues[1], "the retry must use a different name");
    }

    #[tokio::test]
    async fn issuing_is_refused_for_admin_and_write_scopes_before_any_request() {
        let hub = MockHub::start(routes(vec![
            (STATUS_ROUTE, vec![(200, local_admin_body(false))]),
            (ISSUE_ROUTE, vec![(201, issued_body(1, "n", &key()))]),
        ]));
        let bootstrapper = harness(
            Arc::new(MemoryKeyStore::new()),
            Arc::new(MemoryState::new()),
        );

        for scopes in [
            vec!["admin"],
            vec!["read"],
            vec!["ingest:#1"],
            vec!["write:line1.fast.temp01"],
            vec!["read", "admin"],
        ] {
            let error = bootstrapper
                .connect_with_scopes(&hub.endpoint(), &scopes)
                .await
                .unwrap_err();
            assert_eq!(error.kind(), ErrorKind::ForbiddenScope);
        }
        assert!(
            hub.seen().is_empty(),
            "the whitelist must fail closed before any network call"
        );
    }

    #[tokio::test]
    async fn disconnect_clears_local_state_without_revoking_on_the_hub() {
        let hub = MockHub::start(routes(vec![]));
        let keys = Arc::new(MemoryKeyStore::new());
        keys.set(&account_for(&hub), &key()).unwrap();
        let state = Arc::new(MemoryState::seeded(seeded_record(&hub, Some(7))));
        let bootstrapper = harness(Arc::clone(&keys), Arc::clone(&state));

        bootstrapper.disconnect().unwrap();

        assert!(keys.is_empty());
        assert!(state.load().unwrap().is_none());
        assert!(
            hub.seen().is_empty(),
            "disconnect must not talk to the Hub at all"
        );
    }

    #[tokio::test]
    async fn a_manual_key_is_verified_before_it_is_stored() {
        // Rejected first: nothing is stored.
        let rejecting = MockHub::start(routes(vec![(TAGS_ROUTE, vec![(401, String::from("{}"))])]));
        let keys = Arc::new(MemoryKeyStore::new());
        let state = Arc::new(MemoryState::new());
        let bootstrapper = harness(Arc::clone(&keys), Arc::clone(&state));

        let connection = bootstrapper
            .adopt_manual_key(&rejecting.endpoint(), key())
            .await
            .unwrap();
        assert_eq!(connection.status, HubStatus::AuthFailed);
        assert!(keys.is_empty());
        assert!(state.load().unwrap().is_none());

        // Accepted: the plaintext goes to the keyring, the record carries a
        // reference only and no issued id.
        let accepting = MockHub::start(routes(vec![(TAGS_ROUTE, vec![(200, catalog_body(3))])]));
        let connection = bootstrapper
            .adopt_manual_key(&accepting.endpoint(), key())
            .await
            .unwrap();
        assert_eq!(connection.status, HubStatus::Connected { tag_count: 3 });
        assert_eq!(keys.len(), 1);
        let record = state.load().unwrap().unwrap();
        assert_eq!(record.key_id, None);
        assert_eq!(record.keyring_account, account_for(&accepting));
        assert!(!serde_json::to_string(&record).unwrap().contains(&key()));
        assert_eq!(accepting.hit_count(ISSUE_ROUTE), 0);
    }

    #[tokio::test]
    async fn status_is_not_configured_before_anything_is_saved_and_selection_needs_a_record() {
        let bootstrapper = harness(
            Arc::new(MemoryKeyStore::new()),
            Arc::new(MemoryState::new()),
        );
        assert_eq!(
            bootstrapper.status().await.unwrap(),
            HubStatus::NotConfigured
        );
        assert_eq!(
            bootstrapper.set_selected_tags(vec![]).unwrap_err().kind(),
            ErrorKind::NotConfigured
        );
        assert_eq!(
            bootstrapper.refresh_catalog().await.unwrap_err().kind(),
            ErrorKind::NotConfigured
        );
    }

    #[tokio::test]
    async fn an_empty_selection_can_be_saved() {
        let hub = MockHub::start(routes(vec![]));
        let state = Arc::new(MemoryState::seeded(seeded_record(&hub, Some(7))));
        let bootstrapper = harness(Arc::new(MemoryKeyStore::new()), Arc::clone(&state));

        bootstrapper.set_selected_tags(vec![]).unwrap();
        assert!(state.load().unwrap().unwrap().selected_tags.is_empty());

        bootstrapper
            .set_selected_tags(vec!["line1.fast.tag0".to_owned()])
            .unwrap();
        assert_eq!(
            state.load().unwrap().unwrap().selected_tags,
            vec!["line1.fast.tag0".to_owned()]
        );
    }

    /// `rest_client()` is the application's way into a subscription, so its
    /// three answers have to stay distinct: nothing configured and no
    /// keyring entry are both "cannot subscribe" (`None`, not an error, and
    /// not a verdict about the Hub), while a record plus a stored key yields
    /// a client. No network is involved - building the client performs no
    /// I/O.
    #[tokio::test]
    async fn rest_client_is_none_until_both_a_record_and_a_stored_key_exist() {
        let hub = MockHub::start(routes(vec![]));

        // 1. Nothing configured at all.
        let keys = Arc::new(MemoryKeyStore::new());
        let state = Arc::new(MemoryState::new());
        let bootstrapper = harness(Arc::clone(&keys), Arc::clone(&state));
        assert!(bootstrapper.rest_client().unwrap().is_none());

        // 2. A record survives but the keyring entry does not.
        let state = Arc::new(MemoryState::seeded(seeded_record(&hub, Some(7))));
        let bootstrapper = harness(Arc::clone(&keys), Arc::clone(&state));
        assert!(
            bootstrapper.rest_client().unwrap().is_none(),
            "a missing keyring entry is 'cannot subscribe', not an error"
        );

        // 3. Both present.
        keys.set(&account_for(&hub), &key()).unwrap();
        let bootstrapper = harness(keys, state);
        assert!(bootstrapper.rest_client().unwrap().is_some());
        assert!(
            hub.seen().is_empty(),
            "building a client must not talk to the Hub"
        );
    }

    #[tokio::test]
    async fn an_invalid_endpoint_is_refused_before_any_request() {
        let bootstrapper = harness(
            Arc::new(MemoryKeyStore::new()),
            Arc::new(MemoryState::new()),
        );
        for endpoint in [
            "https://example.test",
            "http://user@example.test",
            "nonsense",
        ] {
            assert_eq!(
                bootstrapper.connect(endpoint).await.unwrap_err().kind(),
                ErrorKind::InvalidEndpoint
            );
        }
    }
    // ---- #644 受入条件 4: 1 つのポートが Hub の一生を通す場面 ----
    //
    // `SwitchPort` は 127.0.0.1 のポートを試験の間ずっと持ち、Hub の停止・先取り・
    // 復帰・証明書の更新を、同じ URL（= 同じ keyring の口座名）のまま再現する。

    use banto_hub_squat_harness::{Mode, ModeKind, SwitchPort, TestIdentity};

    const SQUAT_KEY: &str = "bh_squatdummy.6f1c2a9e0d4b7381";

    fn squat_routes() -> HashMap<String, Vec<Reply>> {
        routes(vec![
            (STATUS_ROUTE, vec![(200, local_admin_body(false))]),
            (ISSUE_ROUTE, vec![(201, issued_body(42, "n", SQUAT_KEY))]),
            (TAGS_ROUTE, vec![(200, catalog_body(1))]),
        ])
    }

    /// `SwitchPort` の URL を endpoint にしたときの keyring の口座名。
    fn squat_account(port: &SwitchPort) -> String {
        keyring_account(&base_url(&port.https_url()).unwrap(), INSTALLATION)
    }

    async fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
        let waited = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            while !done() {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await;
        assert!(waited.is_ok(), "timed out waiting for {what}");
    }

    fn pinned_to(
        identity: &TestIdentity,
        keys: &Arc<MemoryKeyStore>,
        state: &Arc<MemoryState>,
    ) -> Bootstrapper {
        harness(Arc::clone(keys), Arc::clone(state))
            .with_hub_tls(PinnedHubTls::from_pem(&[identity.pem()]).unwrap())
    }

    #[tokio::test]
    async fn a_squatted_port_gets_nothing_on_a_fresh_install() {
        let identity = TestIdentity::generate();
        let squatter = TestIdentity::generate();
        let port = SwitchPort::start().await;
        let keys = Arc::new(MemoryKeyStore::new());
        let state = Arc::new(MemoryState::new());
        let bootstrapper = pinned_to(&identity, &keys, &state);

        for mode in [
            Mode::SquatTls(squatter.server_config()),
            Mode::SquatPlain,
            Mode::Down,
        ] {
            port.set(mode);
            // 入れ替わりを何度繰り返しても同じ。
            for _ in 0..3 {
                let connection = bootstrapper.connect(&port.https_url()).await.unwrap();
                assert_eq!(
                    connection.status,
                    HubStatus::unreachable(UnreachableCause::Transport)
                );
            }
        }

        // 実際に先取り側へ掛けにいき、先取り側がその接続を読み終えてから記録を調べる。
        port.settle(ModeKind::SquatTls, 3).await;
        port.settle(ModeKind::SquatPlain, 3).await;
        // 何も発行・保存されず、先取りした側には HTTP の要求が 1 バイトも届かない。
        assert!(state.load().unwrap().is_none());
        assert!(keys.get(&squat_account(&port)).unwrap().is_none());
        port.assert_secret_absent(SQUAT_KEY);
        assert_eq!(port.squat_tls_handshakes(), 0);
        assert!(port.squat_tls_bytes().is_empty());
        let plain = String::from_utf8_lossy(&port.squat_bytes()).to_ascii_lowercase();
        assert!(!plain.contains("http/1.") && !plain.contains("authorization"));
    }

    #[tokio::test]
    async fn a_squatted_port_never_receives_a_stored_key() {
        let identity = TestIdentity::generate();
        let squatter = TestIdentity::generate();
        let port = SwitchPort::start().await;
        let keys = Arc::new(MemoryKeyStore::new());
        let state = Arc::new(MemoryState::new());
        keys.set(&squat_account(&port), SQUAT_KEY).unwrap();
        let bootstrapper = pinned_to(&identity, &keys, &state);

        for mode in [Mode::SquatTls(squatter.server_config()), Mode::SquatPlain] {
            port.set(mode);
            for _ in 0..3 {
                let connection = bootstrapper.connect(&port.https_url()).await.unwrap();
                assert_eq!(
                    connection.status,
                    HubStatus::unreachable(UnreachableCause::Transport)
                );
            }
        }

        // 実際に先取り側へ掛けにいき（掛けにいっていなければ「届いていない」は何も
        // 示さない）、先取り側がその接続を読み終えてから記録を調べる。
        port.settle(ModeKind::SquatTls, 3).await;
        port.settle(ModeKind::SquatPlain, 3).await;
        // 届かなかっただけで、保存済みのキーは消されも再発行もされない。
        assert_eq!(
            keys.get(&squat_account(&port)).unwrap().as_deref(),
            Some(SQUAT_KEY)
        );
        assert!(state.load().unwrap().is_none());
        assert_squatter_got_nothing(&port);
        port.assert_secret_absent(SQUAT_KEY);
    }

    #[tokio::test]
    async fn a_connected_hub_that_is_swapped_for_a_squatter_then_returns_with_a_renewed_certificate(
    ) {
        let identity_a = TestIdentity::generate();
        let identity_b = TestIdentity::generate();
        let squatter = TestIdentity::generate();
        let hub_a = MockHub::start_tls(squat_routes(), identity_a.server_config());
        let hub_b = MockHub::start_tls(squat_routes(), identity_b.server_config());
        let port = SwitchPort::start().await;
        let keys = Arc::new(MemoryKeyStore::new());
        let state = Arc::new(MemoryState::new());
        let pinned_a = pinned_to(&identity_a, &keys, &state);
        let relay = |hub: &MockHub| {
            let address = hub.endpoint();
            address
                .strip_prefix("https://")
                .unwrap()
                .parse::<std::net::SocketAddr>()
                .unwrap()
        };

        // 本物の Hub A につながり、初回は 1 本だけ発行して保存する。
        port.set(Mode::Relay(relay(&hub_a)));
        let connection = pinned_a.connect(&port.https_url()).await.unwrap();
        assert_eq!(connection.status, HubStatus::Connected { tag_count: 1 });
        assert_eq!(hub_a.hit_count(ISSUE_ROUTE), 1);
        assert_eq!(
            keys.get(&squat_account(&port)).unwrap().as_deref(),
            Some(SQUAT_KEY)
        );

        // Hub が死んで別プロセスが先取り。つなぎ直しても何も届かない。
        port.set(Mode::SquatTls(squatter.server_config()));
        for _ in 0..3 {
            let connection = pinned_a.connect(&port.https_url()).await.unwrap();
            assert_eq!(
                connection.status,
                HubStatus::unreachable(UnreachableCause::Transport)
            );
        }
        port.settle(ModeKind::SquatTls, 3).await;
        port.assert_secret_absent(SQUAT_KEY);
        assert_eq!(port.squat_tls_handshakes(), 0);
        assert!(port.squat_tls_bytes().is_empty());
        assert_eq!(
            keys.get(&squat_account(&port)).unwrap().as_deref(),
            Some(SQUAT_KEY),
            "an unreachable Hub must not cost the stored key"
        );

        // 証明書が更新された Hub B が戻った。古い pin（A）のままでは本物にも送らない。
        let relayed_before = port.accepts(ModeKind::Relay);
        port.set(Mode::Relay(relay(&hub_b)));
        let connection = pinned_a.connect(&port.https_url()).await.unwrap();
        assert_eq!(
            connection.status,
            HubStatus::unreachable(UnreachableCause::Transport)
        );
        // 古い pin のまま実際に Hub B へ掛けにいき、その接続が終わってから確かめる。
        let relayed = port.settle(ModeKind::Relay, relayed_before + 1).await;
        wait_until("Hub B to finish the refused connection", || {
            hub_b.connections_served() >= relayed - relayed_before
        })
        .await;
        assert!(hub_b.seen().is_empty(), "{:?}", hub_b.seen());

        // 新しい pin（B）に張り直せば同じキーで戻る。再発行も失効もしない。
        let pinned_b = pinned_to(&identity_b, &keys, &state);
        let connection = pinned_b.connect(&port.https_url()).await.unwrap();
        assert_eq!(connection.status, HubStatus::Connected { tag_count: 1 });
        assert_eq!(hub_b.hit_count(ISSUE_ROUTE), 0, "the stored key is reused");
        assert_eq!(hub_b.hit_count(TAGS_ROUTE), 1);
        assert_eq!(
            keys.get(&squat_account(&port)).unwrap().as_deref(),
            Some(SQUAT_KEY)
        );
    }

    fn relay_addr(hub: &MockHub) -> std::net::SocketAddr {
        hub.endpoint()
            .strip_prefix("http://")
            .unwrap()
            .parse::<std::net::SocketAddr>()
            .unwrap()
    }

    fn squat_modes(squatter: &TestIdentity) -> [(Mode, ModeKind); 2] {
        [
            (Mode::SquatTls(squatter.server_config()), ModeKind::SquatTls),
            (Mode::SquatPlain, ModeKind::SquatPlain),
        ]
    }

    fn assert_squatter_got_nothing(port: &SwitchPort) {
        port.assert_squat_secret_absent(SQUAT_KEY);
        assert_eq!(port.squat_tls_handshakes(), 0);
        assert!(port.squat_tls_bytes().is_empty());
        let plain = String::from_utf8_lossy(&port.squat_bytes()).to_ascii_lowercase();
        assert!(
            !plain.contains("http/1.") && !plain.contains("authorization"),
            "{plain}"
        );
    }

    /// 1 回の `connect()` の途中（鍵なしの確認に本物が答えた直後）でポートが先取りされる。
    /// 以後の要求（グラントの取得・発行・鍵つきの検証）は 1 つも先取り側へ届かない。
    #[tokio::test]
    async fn a_swap_inside_one_connect_after_the_status_check_sends_nothing_to_the_squatter() {
        let identity = TestIdentity::generate();
        let squatter = TestIdentity::generate();
        for (then, then_kind) in squat_modes(&squatter) {
            let hub = MockHub::start(squat_routes());
            let port = SwitchPort::start().await;
            let keys = Arc::new(MemoryKeyStore::new());
            let state = Arc::new(MemoryState::new());
            let bootstrapper = pinned_to(&identity, &keys, &state);
            // 1 本目（確認）だけ本物へ中継し、その返事をクライアントへ流す前に切り替える。
            port.set(Mode::RelayThen {
                backend: relay_addr(&hub),
                tls: Some(identity.server_config()),
                then: Box::new(then),
            });

            let connection = bootstrapper.connect(&port.https_url()).await.unwrap();
            assert_eq!(
                connection.status,
                HubStatus::unreachable(UnreachableCause::Transport)
            );
            // 本物が見たのは鍵なしの確認 1 本だけ。グラントも発行も届いていない。
            assert_eq!(hub.routes_seen(), vec![STATUS_ROUTE.to_string()]);
            assert_eq!(hub.hit_count(STATUS_ROUTE), 1);
            assert!(hub.seen().iter().all(|req| req.authorization.is_none()));
            assert_eq!(port.accepts(ModeKind::Relay), 1);
            // 本物の返事は最後までクライアントへ届いてから切られた（途中で切れたせいで
            // 失敗したのではない）。
            assert_eq!(port.handed_over_responses(), 1);
            // 切り替え後に実際に先取り側へ掛けにいき（途中で終わっただけではない）、
            // 先取り側がその接続を読み終えてから記録を調べる。
            port.settle(then_kind, 1).await;
            assert_squatter_got_nothing(&port);
            assert!(state.load().unwrap().is_none());
            assert!(keys.get(&squat_account(&port)).unwrap().is_none());
        }
    }

    /// 保存済みの鍵が本物に断られた（401）直後に先取りされる。鍵つきの再確認
    /// （`probe_tags_status`）と、そのあとの再発行の経路が先取り側へ鍵を運ばない。
    #[tokio::test]
    async fn a_swap_right_after_a_rejected_stored_key_does_not_resend_it_to_the_squatter() {
        let identity = TestIdentity::generate();
        let squatter = TestIdentity::generate();
        for (then, then_kind) in squat_modes(&squatter) {
            let hub = MockHub::start(routes(vec![(TAGS_ROUTE, vec![(401, "{}".to_string())])]));
            let port = SwitchPort::start().await;
            let keys = Arc::new(MemoryKeyStore::new());
            let state = Arc::new(MemoryState::new());
            keys.set(&squat_account(&port), SQUAT_KEY).unwrap();
            let bootstrapper = pinned_to(&identity, &keys, &state);
            port.set(Mode::RelayThen {
                backend: relay_addr(&hub),
                tls: Some(identity.server_config()),
                then: Box::new(then),
            });

            let connection = bootstrapper.reconnect(&port.https_url()).await.unwrap();
            assert_eq!(
                connection.status,
                HubStatus::unreachable(UnreachableCause::Transport)
            );
            // 本物に着いたのは最初の鍵つきの 1 本だけ（そこで断られた）。
            assert_eq!(hub.routes_seen(), vec![TAGS_ROUTE.to_string()]);
            assert_eq!(hub.hit_count(TAGS_ROUTE), 1);
            assert_eq!(port.accepts(ModeKind::Relay), 1);
            // 本物の返事は最後までクライアントへ届いてから切られた（途中で切れたせいで
            // 失敗したのではない）。
            assert_eq!(port.handed_over_responses(), 1);
            // 切り替え後に実際に先取り側へ掛けにいき（途中で終わっただけではない）、
            // 先取り側がその接続を読み終えてから記録を調べる。
            port.settle(then_kind, 1).await;
            assert_squatter_got_nothing(&port);
            assert_eq!(
                keys.get(&squat_account(&port)).unwrap().as_deref(),
                Some(SQUAT_KEY),
                "an unreachable Hub must not cost the stored key"
            );
        }
    }
}
