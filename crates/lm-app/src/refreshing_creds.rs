//! 10 §2.3's refresh, wired into the credential seam every pass already uses.
//!
//! ⚠⚠ **WITHOUT THIS, `lm_oauth::Refresher` IS A CAPABILITY WHOSE ONLY CALLER
//! IS A TEST** — the exact shape this tree has found five times (`connect`,
//! `idle_wait`, `list`, `flag_changes_since`, `enable`). The mechanism was
//! written with a concurrency test proving it refreshes once; that proves the
//! mechanism, never that anything reaches it.
//!
//! `lm_sync::driver::Credentials` is the seam: `driver::fetch_record` calls
//! `fetch` once per pass, immediately before connecting, with the account and
//! the clock. That is exactly where "is this token about to expire?" belongs.
//!
//! ⚠ **This said "`run_pass` calls `fetch` once per pass" and that stopped
//! being true the day 04 §2.1's pool landed** — `run_pass_pooled` fetched a
//! record for the pool's `open` closure and then called `run_pass`, which
//! fetched again. Two refresh checks and two keyring round trips per pooled
//! pass, on the sync engine's thread. `fetch_record` is the one place now.
//!
//! ⚠ It wraps `KeyringCredentials` rather than replacing it. A password account
//! must keep working unchanged, and the wrapper hands those straight through.

use lm_secrets::SecretRecord;
use lm_sync::driver::{CredentialError, Credentials, KeyringCredentials};
use lm_sync::Account;

/// A credential source that renews an OAuth token before it dies.
pub struct RefreshingCredentials {
    keyring: KeyringCredentials,
    refresher: lm_oauth::Refresher,
    http: lm_policy::HttpClient,
}

impl RefreshingCredentials {
    /// ⚠⚠ **The client id is NOT taken here.** It is resolved per FETCH, from
    /// the same `oauth_ipc::client_id` the sign-in flow uses — because the
    /// provider is only known once an account is in hand, and a refresher
    /// holding one provider's identifier would send it to the other. A refresh
    /// with the wrong client id is `invalid_client` on every renewal: an
    /// account that signs in perfectly and dies at its first expiry, which is
    /// the hardest kind of failure to attribute.
    pub fn new(
        keyring: KeyringCredentials,
        policy: lm_policy::EgressPolicy,
    ) -> Result<Self, String> {
        // ⚠ A refresh happens on the sync engine's thread, in front of a pass.
        // 30 s is the same bound `add_account` gives a sign-in; an unbounded
        // one would park the thread that runs every account.
        let http = lm_policy::HttpClient::new(policy, std::time::Duration::from_secs(30))
            .map_err(|e| e.to_string())?;
        Ok(RefreshingCredentials {
            keyring,
            refresher: lm_oauth::Refresher::new(),
            http,
        })
    }
}

impl Credentials for RefreshingCredentials {
    fn fetch(&self, account: &Account, now: i64) -> Result<SecretRecord, CredentialError> {
        // ⚠⚠ THE PROVIDER IS RESOLVED FROM A FIXED TABLE, and a host that is
        // not in it gets no refresh rather than a guess. Sending a refresh
        // token to an endpoint chosen by a substring match is sending a
        // credential somewhere nobody checked.
        let Some(kind) = lm_oauth::providers::for_imap_host(&account.host) else {
            return self.keyring.fetch(account, now);
        };
        // ⚠ Looked up HERE, where the provider is known — see `new`.
        let Some(client_id) = crate::oauth_ipc::client_id(kind) else {
            // ⚠ Only a problem for a token that is actually due — an account
            // whose token is still good keeps working, and the failure arrives
            // when it can be acted on rather than at every startup.
            let record = self.keyring.fetch(account, now)?;
            if let SecretRecord::OAuth { expires_at, .. } = &record {
                if lm_oauth::refresh_due(*expires_at, now) {
                    // ⚠ `NeedsReconsent`: no amount of retrying registers a
                    // client id, and asking a provider once per interval to
                    // reject an empty one is the lockout loop §2.3 forbids.
                    return Err(CredentialError::NeedsReconsent(
                        "this OAuth token needs refreshing and no client id is registered".into(),
                    ));
                }
            }
            return Ok(record);
        };
        let provider = kind.provider(client_id);

        let handle = account.secret_handle.clone();
        self.refresher
            .ensure_fresh(
                &handle,
                now,
                // ⚠ Returns `CredentialError` unchanged — see `EnsureError`.
                || self.keyring.fetch(account, now),
                |rec| self.keyring.0.put(&handle, rec).map_err(|e| e.to_string()),
                |current| lm_oauth::refresh(&self.http, &provider, current, now),
            )
            .map_err(classify)
    }
}

/// Which refresh failures the user has to act on.
///
/// ⚠⚠ **`invalid_grant` IS THE ONE THAT MATTERS.** It is what a provider
/// answers for a refresh token that was revoked, rotated away, or expired
/// through disuse — and it answers it **every single time**. An account left in
/// the poll rotation on that error asks the provider to reject it once per
/// interval, for ever, which is precisely the lockout 10 §2.3 forbids.
///
/// ⚠ Everything else is transient by default, and that default is deliberate:
/// a network blip, a 503, a locked keyring and a DNS failure all recover on
/// their own, and marking one of them would take a working account out of the
/// rotation until somebody noticed. **Wrongly transient costs a retry; wrongly
/// permanent costs an account.**
fn classify(e: lm_oauth::EnsureError<CredentialError>) -> CredentialError {
    let detail = e.to_string();
    let inner = match e {
        // ⚠⚠ THE LOADER'S OWN VERDICT SURVIVES. A missing credential is
        // `NeedsReconsent` and must stay that way; flattening it here is the
        // defect `EnsureError` exists to prevent.
        lm_oauth::EnsureError::Load(c) => return c,
        // ⚠ A store that would not take the new token is transient — the
        // keyring is locked or D-Bus is down — and the next pass tries again.
        lm_oauth::EnsureError::Save(_) => return CredentialError::Unavailable(detail),
        lm_oauth::EnsureError::Refresh(o) => o,
    };
    match &inner {
        // The provider named a reason. These are the codes RFC 6749 §5.2 gives
        // for a grant that will never work again.
        lm_oauth::OauthError::Provider { code, .. }
            if matches!(
                code.as_str(),
                "invalid_grant" | "invalid_client" | "unauthorized_client" | "access_denied"
            ) =>
        {
            CredentialError::NeedsReconsent(detail)
        }
        _ => CredentialError::Unavailable(detail),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// ⚠⚠ **THE LOADER'S VERDICT MUST SURVIVE `ensure_fresh`.** A missing
    /// credential is permanent — no amount of retrying makes one appear — and
    /// flattening it into a transient error is an account asked for once per
    /// interval, for ever. This is the defect `EnsureError` was made generic to
    /// prevent, asserted at the place that would have shipped it.
    #[test]
    fn a_load_failure_keeps_the_verdict_the_loader_gave_it() {
        let permanent = CredentialError::NeedsReconsent("no credential stored".into());
        assert_eq!(
            classify(lm_oauth::EnsureError::Load(permanent.clone())),
            permanent
        );
        let transient = CredentialError::Unavailable("keyring is locked".into());
        assert_eq!(
            classify(lm_oauth::EnsureError::Load(transient.clone())),
            transient
        );
    }

    /// ⚠⚠ `invalid_grant` is what a provider answers for a refresh token that
    /// was revoked or rotated away — **every single time**. An account left in
    /// the rotation on that error asks the provider to reject it once per
    /// interval, for ever.
    #[test]
    fn a_revoked_grant_needs_reconsent_and_a_network_blip_does_not() {
        let revoked = classify(lm_oauth::EnsureError::Refresh(
            lm_oauth::OauthError::Provider {
                code: "invalid_grant".into(),
                description: "Token has been expired or revoked.".into(),
            },
        ));
        assert!(
            matches!(revoked, CredentialError::NeedsReconsent(_)),
            "got {revoked:?}"
        );

        // ⚠ The default is TRANSIENT, and deliberately: wrongly transient costs
        // a retry, wrongly permanent costs an account.
        let blip = classify(lm_oauth::EnsureError::Refresh(lm_oauth::OauthError::Io(
            "connection reset".into(),
        )));
        assert!(
            matches!(blip, CredentialError::Unavailable(_)),
            "got {blip:?}"
        );

        let throttled = classify(lm_oauth::EnsureError::Refresh(
            lm_oauth::OauthError::Provider {
                code: "temporarily_unavailable".into(),
                description: String::new(),
            },
        ));
        assert!(
            matches!(throttled, CredentialError::Unavailable(_)),
            "a provider asking us to come back later is not re-consent: {throttled:?}"
        );
    }

    /// ⚠ A store that would not take the new token is the keyring being locked,
    /// not the grant being dead. The next pass tries again.
    #[test]
    fn a_save_failure_is_transient() {
        let e = classify(lm_oauth::EnsureError::Save("keyring is locked".into()));
        assert!(matches!(e, CredentialError::Unavailable(_)), "got {e:?}");
    }

    /// ⚠⚠ The table is what stops a lookalike host selecting a real token
    /// endpoint. Asserted here as well as in `lm-oauth` because THIS is the
    /// call site that turns the answer into a request carrying a credential.
    #[test]
    fn only_the_known_hosts_route_to_a_provider() {
        assert!(lm_oauth::providers::for_imap_host("imap.gmail.com").is_some());
        assert!(lm_oauth::providers::for_imap_host("imap.gmail.com.attacker.test").is_none());
        assert!(lm_oauth::providers::for_imap_host("imap.mail.me.com").is_none());
    }
}
