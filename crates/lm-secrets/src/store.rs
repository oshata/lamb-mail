//! The Secret Service backend — [10 §2.1](../../../docs/10-security-privacy.md#21-storage).
//!
//! Stores a [`SecretRecord`] under a handle, as one item in the user's default
//! collection with attributes `{application: "lm-mail", handle: "<handle>"}`.
//!
//! # Why this speaks D-Bus directly instead of using the `keyring` crate
//!
//! 10 §2.1 said "access via the `keyring` crate" from the day it was written,
//! before anything stored a secret. Measured 2026-08-20, both of that crate's
//! routes cost something this project has already refused elsewhere:
//! `sync-secret-service` links **`libdbus-1`** (a C library, against 11 §2.1's
//! system-library contract and against the reason `zbus` was chosen for the
//! probe); `async-secret-service` brings **34 crates, a second `zbus` major
//! version alongside the workspace's, and smol's executor**, which 02 §4 rules
//! out. `zbus` 5 is already here and already talks to this exact bus name.
//! The deviation is recorded in 10 §2.1 rather than taken quietly.
//!
//! # What is NOT here
//!
//! ❗ **The encrypted `age` vault of 10 §2.1 does not exist.** When
//! [`crate::probe_keyring`] reports no Secret Service, [`SecretStore::open`]
//! fails and says so — which is 10 §2.1's *"if neither path is available the
//! account cannot be configured, and the app says so"* with one of the two
//! paths still missing. **Launching still works** (11 §2.1); configuring an
//! account on a machine with no keyring does not. That is a real gap and it is
//! named rather than implied to be covered.
//!
//! ⚠ **None of the nine matrix images can test any of this.** A Secret Service
//! is on the bus for none of them, so they can only ever exercise the failure
//! path. `packaging/keyring-matrix.sh` is what puts a real `gnome-keyring` in
//! front of the same code — the round-trip rows there are the only evidence
//! that storage works at all.
//!
//! # The session algorithm is `plain`
//!
//! ⚠ The secret crosses the session bus in cleartext D-Bus messages. The bus
//! socket is `0600` to the user, so anyone who can read it is running as the
//! user — which 10 §1.2 already declines to defend against in as many words.
//! `dh-ietf1024` would add `aes`, `cbc`, `hkdf`, `hmac`, `num-bigint` and
//! `rand` to defend against an adversary the threat model concedes. Reopen this
//! if §1.2 ever narrows.
//!
//! ⚠⚠ **And one exposure that `plain` vs `dh` does not change:** zbus
//! serialises the message body into its own buffer, which this crate cannot
//! reach and therefore cannot wipe. The credential exists un-zeroized in that
//! buffer for the life of the call. The copies this code *does* own are wiped;
//! that one is inherent to sending a secret over a bus at all. Stated because
//! the alternative is a reader assuming the whole path is wiped.

use std::collections::HashMap;

use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};
use zeroize::Zeroize;

use crate::record::{decode, encode, RecordError, SecretRecord};
use crate::Keyring;

/// 10 §2.1's item attributes. The value half is the account's handle.
const ATTR_APPLICATION: &str = "application";
const ATTR_HANDLE: &str = "handle";
const APPLICATION: &str = "lm-mail";

/// `text/plain` is what other clients write; ours is binary, and saying so
/// stops a keyring UI from rendering an encoded bundle as mojibake.
const CONTENT_TYPE: &str = "application/octet-stream";

/// A D-Bus object path meaning "no prompt is needed".
const NO_PROMPT: &str = "/";

// ---------------------------------------------------------------------------
// Proxies
// ---------------------------------------------------------------------------

#[zbus::proxy(
    interface = "org.freedesktop.Secret.Service",
    default_service = "org.freedesktop.secrets",
    default_path = "/org/freedesktop/secrets"
)]
trait Service {
    fn open_session(
        &self,
        algorithm: &str,
        input: &Value<'_>,
    ) -> zbus::Result<(OwnedValue, OwnedObjectPath)>;

    fn search_items(
        &self,
        attributes: HashMap<&str, &str>,
    ) -> zbus::Result<(Vec<OwnedObjectPath>, Vec<OwnedObjectPath>)>;

    fn unlock(
        &self,
        objects: &[OwnedObjectPath],
    ) -> zbus::Result<(Vec<OwnedObjectPath>, OwnedObjectPath)>;

    /// ⚠ The default collection is looked UP, never assumed to live at
    /// `/org/freedesktop/secrets/aliases/default`. Hardcoding that path is what
    /// made the first version of this backend fail against a real
    /// `gnome-keyring` — see [`SecretStore::default_collection`].
    fn read_alias(&self, name: &str) -> zbus::Result<OwnedObjectPath>;

    fn create_collection(
        &self,
        properties: HashMap<&str, &Value<'_>>,
        alias: &str,
    ) -> zbus::Result<(OwnedObjectPath, OwnedObjectPath)>;
}

#[zbus::proxy(
    interface = "org.freedesktop.Secret.Collection",
    default_service = "org.freedesktop.secrets"
)]
trait Collection {
    fn create_item(
        &self,
        properties: HashMap<&str, &Value<'_>>,
        secret: &SecretValue,
        replace: bool,
    ) -> zbus::Result<(OwnedObjectPath, OwnedObjectPath)>;

    #[zbus(property)]
    fn locked(&self) -> zbus::Result<bool>;
}

#[zbus::proxy(
    interface = "org.freedesktop.Secret.Item",
    default_service = "org.freedesktop.secrets"
)]
trait Item {
    fn get_secret(&self, session: &OwnedObjectPath) -> zbus::Result<SecretValue>;
    fn delete(&self) -> zbus::Result<OwnedObjectPath>;
}

#[zbus::proxy(
    interface = "org.freedesktop.Secret.Prompt",
    default_service = "org.freedesktop.secrets"
)]
trait Prompt {
    fn prompt(&self, window_id: &str) -> zbus::Result<()>;

    #[zbus(signal)]
    fn completed(&self, dismissed: bool, result: OwnedValue) -> zbus::Result<()>;
}

/// The Secret Service `Secret` struct, `(oayays)`.
///
/// ⚠ `value` is the plaintext. This type is the boundary [`crate::Secret`]
/// deliberately cannot cross — it exists only for the length of one D-Bus call,
/// is never stored, and the copies this code owns are wiped in
/// [`SecretValue::wipe`]. It is `pub(crate)` and must stay that way.
#[derive(Debug, serde::Serialize, serde::Deserialize, zbus::zvariant::Type)]
pub(crate) struct SecretValue {
    session: OwnedObjectPath,
    parameters: Vec<u8>,
    value: Vec<u8>,
    content_type: String,
}

impl SecretValue {
    /// Overwrite the plaintext this struct owns.
    ///
    /// ⚠ Explicit rather than a `Drop` impl, because a `Drop` that zeroizes
    /// would silently do nothing for the copy zbus has already made into its
    /// message buffer, and would read as a guarantee covering the whole path.
    fn wipe(&mut self) {
        self.value.zeroize();
        self.parameters.zeroize();
    }
}

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

/// Why a credential could not be stored or fetched.
#[derive(Debug)]
pub enum StoreError {
    /// There is no Secret Service on this session, and the vault that would
    /// cover that case is not built. Carries the probe's verdict so the
    /// diagnostic can distinguish "no bus" from "bus, no provider".
    NoBackend(Keyring),
    /// The user dismissed the unlock prompt.
    ///
    /// ⚠ Distinct from every other failure: it is a **choice**, not a fault,
    /// and retrying it in a loop is how an application becomes a nuisance.
    Locked,
    /// The bundle was read but could not be decoded. See [`RecordError`].
    Malformed(RecordError),
    /// D-Bus, or the provider, failed.
    Bus(String),
}

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StoreError::NoBackend(k) => write!(
                f,
                "no Secret Service on this session ({}), and the encrypted vault \
                 fallback is not implemented — an account cannot be configured here yet",
                k.as_str()
            ),
            StoreError::Locked => f.write_str("the keyring was not unlocked"),
            StoreError::Malformed(e) => write!(f, "stored credential is unusable: {e}"),
            StoreError::Bus(e) => write!(f, "secret service error: {e}"),
        }
    }
}

impl std::error::Error for StoreError {}

impl From<zbus::Error> for StoreError {
    fn from(e: zbus::Error) -> Self {
        StoreError::Bus(e.to_string())
    }
}

impl From<RecordError> for StoreError {
    fn from(e: RecordError) -> Self {
        StoreError::Malformed(e)
    }
}

type Result<T> = std::result::Result<T, StoreError>;

// ---------------------------------------------------------------------------
// The store
// ---------------------------------------------------------------------------

/// An open Secret Service session.
///
/// ⚠ Holds a D-Bus connection and a session object path. Cheap to keep, so the
/// caller should — opening one per operation would mean a `OpenSession`
/// round trip per credential read.
pub struct SecretStore {
    conn: zbus::Connection,
    session: OwnedObjectPath,
    /// ⚠⚠ **A HARNESS AFFORDANCE, and the product never sets it.** See
    /// [`SecretStore::use_collection`].
    collection_override: Option<OwnedObjectPath>,
}

impl SecretStore {
    /// Connect and open a `plain` session.
    ///
    /// ⚠ The capability probe runs first and its verdict is carried into
    /// [`StoreError::NoBackend`], so a failure here says *which* kind of absence
    /// it was. Without that, "could not store a credential" on a headless box
    /// and on a desktop with a broken keyring look identical.
    pub async fn open() -> Result<Self> {
        let conn = match zbus::Connection::session().await {
            Ok(c) => c,
            Err(e) => {
                // ⚠ Classified with the SAME function the capability probe
                // uses, so "no bus" and "bus refused us" mean the same thing in
                // both places. A second, similar-looking classifier here is how
                // the two drift apart.
                return Err(StoreError::NoBackend(crate::classify_connection_error(&e)));
            }
        };
        let service = ServiceProxy::new(&conn).await?;
        // `plain` — see the module docs. The empty string is the algorithm's
        // input parameter, which `plain` does not use.
        let empty = Value::new("");
        let session = match service.open_session("plain", &empty).await {
            Ok((_out, session)) => session,
            Err(e) => {
                // ⚠⚠ A SESSION BUS THAT EXISTS IS NOT A SECRET SERVICE THAT
                // EXISTS, and the first version of this function conflated
                // them: it only reported `NoBackend` when the *connection*
                // failed. On a machine with a bus and no provider — which is
                // every one of the nine matrix images — the connection
                // succeeds, proxies are lazy, and `OpenSession` is the first
                // call that actually goes anywhere. The user got a raw D-Bus
                // `ServiceUnknown` string instead of 10 §2.1's "an account
                // cannot be configured here", which is the requirement.
                //
                // Caught by `keyring-matrix.sh` row 8, not by any unit test.
                let k = crate::probe().await;
                return Err(if k.is_available() {
                    // There IS a provider and it still refused us. That is a
                    // real fault and must not be disguised as "no keyring".
                    StoreError::Bus(e.to_string())
                } else {
                    StoreError::NoBackend(k)
                });
            }
        };
        Ok(SecretStore {
            conn,
            session,
            collection_override: None,
        })
    }

    /// Put items in a named collection instead of resolving the default.
    ///
    /// ⚠⚠ **FOR HARNESSES ONLY. The application must never call this.**
    ///
    /// It exists because the round trip is otherwise untestable anywhere this
    /// project can reach. A `gnome-keyring` in a container advertises two
    /// collections — `login`, which it lists but has never created, and
    /// `session`, which is in-memory — and creating a real one needs
    /// `gcr-prompter`, which needs a display and a human. `secret-tool`, i.e.
    /// libsecret, fails there in exactly the same way, so this is a property of
    /// the environment and not of this code.
    ///
    /// ⚠ What the harness therefore proves, stated exactly: that
    /// `OpenSession`, `CreateItem`, `SearchItems`, `GetSecret` and `Delete` are
    /// spoken correctly to a **real** Secret Service daemon. What it does NOT
    /// prove: default-collection resolution, unlock prompting, or persistence
    /// across sessions — the `session` collection is deliberately not durable.
    ///
    /// ⚠ Storing a credential in a non-persistent collection would silently
    /// lose the user's password at logout, which is exactly why
    /// `Self::default_collection` refuses to guess when there is no `default`
    /// alias rather than picking one of the collections on offer.
    pub fn use_collection(&mut self, path: &str) -> Result<()> {
        self.collection_override = Some(
            OwnedObjectPath::try_from(path)
                .map_err(|e| StoreError::Bus(format!("bad collection path {path:?}: {e}")))?,
        );
        Ok(())
    }

    /// Store `record` under `handle`, replacing whatever was there.
    ///
    /// ⚠⚠ `replace = true` is what makes 10 §2.3's serialised refresh safe:
    /// one item, one method call, so there is no instant at which the access
    /// token has been updated and the refresh token has not. That atomicity is
    /// the reason the bundle shape was chosen — see [`crate::record`].
    pub async fn put(&self, handle: &str, record: &SecretRecord) -> Result<()> {
        let encoded = encode(record)?;
        let service = ServiceProxy::new(&self.conn).await?;
        let collection = self.default_collection(&service).await?;
        self.unlock_if_needed(&collection).await?;

        let label = format!("Lamb Mail — {handle}");
        let attrs = attributes(handle);
        let attrs_value = Value::new(attrs.clone());
        let label_value = Value::new(label.as_str());

        let mut props: HashMap<&str, &Value<'_>> = HashMap::new();
        props.insert("org.freedesktop.Secret.Item.Label", &label_value);
        props.insert("org.freedesktop.Secret.Item.Attributes", &attrs_value);

        let mut secret = SecretValue {
            session: self.session.clone(),
            parameters: Vec::new(),
            value: encoded.expose().to_vec(),
            content_type: CONTENT_TYPE.to_string(),
        };

        let proxy = CollectionProxy::builder(&self.conn)
            .path(collection.clone())?
            .build()
            .await?;
        let outcome = proxy.create_item(props, &secret, true).await;
        // ⚠ Wiped whether or not the call succeeded. An error path that leaves
        // the plaintext behind is the one that runs when something is already
        // wrong and somebody is about to attach a core dump to a bug report.
        secret.wipe();
        let (_item, prompt) = outcome?;
        self.settle(&prompt).await?;
        Ok(())
    }

    /// Fetch the record stored under `handle`, if there is one.
    ///
    /// ⚠ `Ok(None)` means "no such item", which is different from every error
    /// here: it is the ordinary state of an account that has not been
    /// configured, and treating it as a fault would make first-run look broken.
    pub async fn get(&self, handle: &str) -> Result<Option<SecretRecord>> {
        let service = ServiceProxy::new(&self.conn).await?;
        let attrs = attributes(handle);
        let (unlocked, locked) = service.search_items(borrow(&attrs)).await?;

        let path = match unlocked.first() {
            Some(p) => p.clone(),
            None => match locked.first() {
                Some(p) => {
                    // ⚠ A locked hit is a hit. Reporting `None` here would tell
                    // the caller the account is unconfigured and send it to a
                    // setup flow that would overwrite a working credential.
                    let (opened, prompt) = service.unlock(std::slice::from_ref(p)).await?;
                    self.settle(&prompt).await?;
                    match opened.first() {
                        Some(o) => o.clone(),
                        None => return Err(StoreError::Locked),
                    }
                }
                None => return Ok(None),
            },
        };

        let item = ItemProxy::builder(&self.conn).path(path)?.build().await?;
        let mut value = item.get_secret(&self.session).await?;
        let decoded = decode(&value.value);
        value.wipe();
        Ok(Some(decoded?))
    }

    /// Remove the credential for `handle`. Removing one that is not there
    /// succeeds — deletion is idempotent, so a retry after a partial failure
    /// does not report an error for work already done.
    pub async fn delete(&self, handle: &str) -> Result<()> {
        let service = ServiceProxy::new(&self.conn).await?;
        let attrs = attributes(handle);
        let (unlocked, locked) = service.search_items(borrow(&attrs)).await?;
        for path in unlocked.into_iter().chain(locked.into_iter()) {
            let item = ItemProxy::builder(&self.conn).path(path)?.build().await?;
            let prompt = item.delete().await?;
            self.settle(&prompt).await?;
        }
        Ok(())
    }

    /// Where items go.
    ///
    /// ⚠⚠ **Resolved through `ReadAlias`, not hardcoded — and the first
    /// version of this function DID hardcode
    /// `/org/freedesktop/secrets/aliases/default`.** Against a real
    /// `gnome-keyring` that produced
    /// `UnknownMethod: Object does not exist at path
    /// "/org/freedesktop/secrets/collection/login"`: the alias resolved fine,
    /// and the collection it named had never been created. A session can have a
    /// Secret Service and no default collection — a fresh account that has
    /// never stored a password is exactly that.
    ///
    /// ⚠ **Creating one is a real side effect on the user's keyring**, so it
    /// happens only when there is no default at all, and it is aliased to
    /// `default` so the next client finds it rather than creating a second.
    /// This may prompt; [`Self::settle`] handles that.
    async fn default_collection(&self, service: &ServiceProxy<'_>) -> Result<OwnedObjectPath> {
        if let Some(p) = &self.collection_override {
            return Ok(p.clone());
        }
        if let Ok(p) = service.read_alias("default").await {
            if p.as_str() != NO_PROMPT {
                return Ok(p);
            }
        }
        let label = Value::new("Lamb Mail");
        let mut props: HashMap<&str, &Value<'_>> = HashMap::new();
        props.insert("org.freedesktop.Secret.Collection.Label", &label);
        let (path, prompt) = service.create_collection(props, "default").await?;
        self.settle(&prompt).await?;
        if path.as_str() == NO_PROMPT {
            // A prompt-created collection returns "/" here and the real path
            // arrives in the prompt result. Re-reading the alias is simpler
            // than decoding that variant, and it also confirms the alias stuck.
            let p = service.read_alias("default").await?;
            if p.as_str() == NO_PROMPT {
                return Err(StoreError::Bus(
                    "created a collection but no default alias resolved".into(),
                ));
            }
            return Ok(p);
        }
        Ok(path)
    }

    async fn unlock_if_needed(&self, collection: &OwnedObjectPath) -> Result<()> {
        let proxy = CollectionProxy::builder(&self.conn)
            .path(collection.clone())?
            .build()
            .await?;
        // ⚠ A provider that does not expose `Locked` is not a reason to refuse;
        // the unlock call below is harmless when it is already unlocked.
        if let Ok(false) = proxy.locked().await {
            return Ok(());
        }
        let service = ServiceProxy::new(&self.conn).await?;
        let (_unlocked, prompt) = service.unlock(std::slice::from_ref(collection)).await?;
        self.settle(&prompt).await
    }

    /// Drive a prompt to completion if the provider asked for one.
    ///
    /// ⚠⚠ **The subscription is set up BEFORE `Prompt()` is called.** The
    /// `Completed` signal can arrive between the call and a later subscribe,
    /// and a wait that starts too late waits forever — which presents as the
    /// application hanging on an unlock dialog the user has already dismissed.
    async fn settle(&self, prompt: &OwnedObjectPath) -> Result<()> {
        if prompt.as_str() == NO_PROMPT {
            return Ok(());
        }
        let proxy = PromptProxy::builder(&self.conn)
            .path(prompt.clone())?
            .build()
            .await?;
        let completed = proxy.receive_completed().await?;
        proxy.prompt("").await?;

        // ⚠ Polled by hand through zbus's own `futures_core` re-export rather
        // than pulling in `futures-util` for one `next()`. The whole reason
        // this backend speaks D-Bus directly is that it adds no dependencies;
        // adding one here for a stream adapter would give that back.
        use zbus::export::futures_core::Stream;
        let mut completed = Box::pin(completed);
        let next = std::future::poll_fn(|cx| Stream::poll_next(completed.as_mut(), cx)).await;

        match next {
            Some(sig) => {
                let args = sig.args().map_err(StoreError::from)?;
                if args.dismissed {
                    // The user said no. Not a fault — see StoreError::Locked.
                    Err(StoreError::Locked)
                } else {
                    Ok(())
                }
            }
            // The stream ended without a signal: the provider went away.
            None => Err(StoreError::Bus(
                "the secret service ended the prompt without answering".into(),
            )),
        }
    }
}

fn attributes(handle: &str) -> HashMap<String, String> {
    let mut m = HashMap::new();
    m.insert(ATTR_APPLICATION.to_string(), APPLICATION.to_string());
    m.insert(ATTR_HANDLE.to_string(), handle.to_string());
    m
}

fn borrow(m: &HashMap<String, String>) -> HashMap<&str, &str> {
    m.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect()
}

// ---------------------------------------------------------------------------
// The blocking face
// ---------------------------------------------------------------------------

/// [`SecretStore`] for a caller that is not on a runtime.
///
/// # Why this exists
///
/// The connection driver is a plain `std::thread` running blocking IMAP — it is
/// not a tokio worker, so `block_on` there is correct rather than a panic. The
/// alternative, handing credentials to the driver from outside, would spread
/// secret-bearing values across another boundary for no benefit.
///
/// ⚠ Same reasoning as [`crate::probe_keyring`]: a short-lived current-thread
/// runtime for one call is a second runtime *instance*, not the second
/// *executor* 02 §4 rules out.
///
/// ⚠⚠ Do NOT call this from inside a `#[tauri::command]`. Those run on tokio,
/// and `Runtime::block_on` inside a runtime worker panics — **in the packaged
/// app**, which is exactly the hazard session 9 walked into with
/// `read_blocking`. Async callers use [`SecretStore`] directly.
pub struct BlockingSecretStore {
    rt: tokio::runtime::Runtime,
    inner: SecretStore,
}

/// The environment variable that names a Secret Service collection explicitly.
///
/// # ⚠⚠ What this is, and what it deliberately is NOT
///
/// It names **where to look**. It is never a credential, it bypasses no
/// authentication, and it can only point at a collection on the session bus the
/// user's own processes already reach.
///
/// It exists because a containerised `gnome-keyring` advertises a `login`
/// collection it has never created and a `session` collection that is
/// in-memory, and creating a real one needs `gcr-prompter`, a display and a
/// human — measured, and `secret-tool` fails identically in the same container,
/// which is what settled that it is the environment and not us.
/// `packaging/keyring-matrix.sh` has driven [`SecretStore::use_collection`]
/// programmatically since 2026-08-20 for that reason; this is the same knob
/// reachable from the shipped binary, so `packaging/engine-live.sh` can run the
/// **real** credential path instead of a stub.
///
/// ⚠ [`SecretStore`] still refuses to pick a collection on its own when there
/// is no `default` alias. Guessing `session` would store a user's password
/// somewhere that evaporates at logout, and that refusal is unchanged.
pub const COLLECTION_ENV: &str = "LM_MAIL_SECRET_COLLECTION";

impl BlockingSecretStore {
    pub fn open() -> Result<Self> {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| StoreError::Bus(format!("no runtime for the secret store: {e}")))?;
        let mut inner = rt.block_on(SecretStore::open())?;
        // ⚠ Applied after `open` so an unset variable changes nothing at all —
        // the default path stays byte-for-byte what it was.
        if let Ok(path) = std::env::var(COLLECTION_ENV) {
            if !path.is_empty() {
                inner.use_collection(&path)?;
            }
        }
        Ok(BlockingSecretStore { rt, inner })
    }

    pub fn get(&self, handle: &str) -> Result<Option<SecretRecord>> {
        self.rt.block_on(self.inner.get(handle))
    }

    pub fn put(&self, handle: &str, record: &SecretRecord) -> Result<()> {
        self.rt.block_on(self.inner.put(handle, record))
    }

    pub fn delete(&self, handle: &str) -> Result<()> {
        self.rt.block_on(self.inner.delete(handle))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// ⚠⚠ There is no unit test here that stores and reads back a secret, and
    /// that is not an oversight.
    ///
    /// This machine — and every one of the nine matrix images — has no Secret
    /// Service on the bus. A test written here would exercise the
    /// [`StoreError::NoBackend`] path and nothing else, and it would pass
    /// identically against an implementation whose `put` was `unimplemented!()`.
    /// That is the "a check that cannot execute looks exactly like a check that
    /// passed" failure this project has hit four times.
    ///
    /// The round trip is tested in `packaging/keyring-matrix.sh`, against a real
    /// `gnome-keyring` in a container with a real session bus. **That harness is
    /// the only evidence that storage works.**
    #[test]
    fn the_round_trip_is_tested_in_keyring_matrix_not_here() {}

    #[test]
    fn attributes_carry_the_application_and_the_handle() {
        // 10 §2.1 names both. The application attribute is what stops a search
        // colliding with another client that happened to pick the same handle.
        let a = attributes("acct-7");
        assert_eq!(a.get(ATTR_APPLICATION).map(String::as_str), Some("lm-mail"));
        assert_eq!(a.get(ATTR_HANDLE).map(String::as_str), Some("acct-7"));
        assert_eq!(a.len(), 2, "an extra attribute would change item identity");
    }

    #[test]
    fn wiping_a_secret_value_clears_the_plaintext() {
        let mut v = SecretValue {
            session: OwnedObjectPath::try_from("/").unwrap(),
            parameters: b"abc".to_vec(),
            value: b"hunter2".to_vec(),
            content_type: CONTENT_TYPE.into(),
        };
        v.wipe();
        assert!(v.value.iter().all(|&b| b == 0), "plaintext survived wipe");
        assert!(v.parameters.iter().all(|&b| b == 0));
    }

    #[test]
    fn a_no_backend_error_names_which_absence_it_was() {
        // "No keyring" on a headless box and on a desktop whose provider died
        // are different bug reports. The probe verdict is carried so the
        // message can tell them apart.
        let e = StoreError::NoBackend(Keyring::NoSessionBus);
        assert!(e.to_string().contains("no-session-bus"), "{e}");
        let e = StoreError::NoBackend(Keyring::Absent);
        assert!(e.to_string().contains("absent"), "{e}");
        // And it must say the vault is missing rather than implying the machine
        // is at fault.
        assert!(e.to_string().contains("not implemented"), "{e}");
    }
}
