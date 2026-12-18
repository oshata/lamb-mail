//! The two providers FR-1.3 names, as constants.
//!
//! ⚠ **Constants, never autodiscovered** — the same rule FR-1.4a states for
//! iCloud's IMAP endpoints, for the same reason: a discovery step is a network
//! dependency in the middle of sign-in and a place for an attacker-supplied
//! document to name its own token endpoint.
//!
//! ❗ **The `client_id` is NOT here and cannot be.** 10 §2.3 makes it a public
//! identifier embedded in the binary — but it has to be **registered** with each
//! provider first, which is an out-of-band step no code can do. Every function
//! here therefore takes it as an argument, so the day it is registered there is
//! one place to put it and nothing to rewrite.

use crate::Provider;

/// Which provider an account belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Google,
    Microsoft,
}

impl Kind {
    /// Endpoints and scopes, given a registered client id.
    pub fn provider(self, client_id: impl Into<String>) -> Provider {
        match self {
            Kind::Google => Provider {
                authorize_url: "https://accounts.google.com/o/oauth2/v2/auth".into(),
                token_url: "https://oauth2.googleapis.com/token".into(),
                client_id: client_id.into(),
                // ⚠ `mail.google.com` is the full-IMAP scope. The narrower
                // gmail.readonly scopes cannot APPEND or STORE, so an account
                // granted one of those syncs and then silently fails every
                // write the offline queue makes.
                // ⚠ `openid` and `email` are here for ONE reason: they are
                // what makes the provider send an `id_token` carrying the
                // address that was actually consented to. Without them the
                // address on an account is only ever what the user typed, and
                // a mismatch surfaces as an unexplained `Auth::Expired` loop.
                // See `crate::identity`.
                scopes: vec![
                    "https://mail.google.com/".into(),
                    "openid".into(),
                    "email".into(),
                ],
            },
            Kind::Microsoft => Provider {
                authorize_url: "https://login.microsoftonline.com/common/oauth2/v2.0/authorize"
                    .into(),
                token_url: "https://login.microsoftonline.com/common/oauth2/v2.0/token".into(),
                client_id: client_id.into(),
                // ⚠ `offline_access` is what makes a refresh token appear at
                // all; without it the account works once and then needs
                // re-consent, with nothing saying why.
                scopes: vec![
                    "https://outlook.office.com/IMAP.AccessAsUser.All".into(),
                    "https://outlook.office.com/SMTP.Send".into(),
                    "offline_access".into(),
                    // See the note on Google's list. ⚠ Entra ID puts the
                    // sign-in address in `preferred_username` rather than
                    // `email` unless the account has a verified mail address,
                    // which `crate::identity` accounts for.
                    "openid".into(),
                    "email".into(),
                ],
            },
        }
    }
}

/// Which provider, if any, an IMAP host belongs to.
///
/// ⚠⚠ **A FIXED TABLE, NOT A HEURISTIC.** The set of providers that require
/// OAuth is two, and their IMAP hosts are constants each of them documents.
/// Matching on a substring — `contains("google")` — would let a host named
/// `imap.google.attacker.test` select Google's token endpoint, which is a URL
/// this application would then send a credential to.
///
/// ⚠ Returns `None` for everything else, which is the common case: iCloud,
/// Fastmail and every self-hosted server use a password (FR-1.4a) and must not
/// be routed through an OAuth flow they do not implement.
pub fn for_imap_host(host: &str) -> Option<Kind> {
    let h = host.trim().trim_end_matches('.').to_ascii_lowercase();
    match h.as_str() {
        "imap.gmail.com" | "imap.googlemail.com" => Some(Kind::Google),
        "outlook.office365.com" | "imap-mail.outlook.com" | "outlook.office.com" => {
            Some(Kind::Microsoft)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_known_hosts_map_to_their_providers() {
        assert_eq!(for_imap_host("imap.gmail.com"), Some(Kind::Google));
        assert_eq!(for_imap_host("IMAP.GMAIL.COM"), Some(Kind::Google));
        // ⚠ A trailing dot is a legal fully-qualified name and must not miss.
        assert_eq!(for_imap_host("imap.gmail.com."), Some(Kind::Google));
        assert_eq!(
            for_imap_host("outlook.office365.com"),
            Some(Kind::Microsoft)
        );
    }

    /// ⚠⚠ THE ROW THAT MATTERS. A substring match would select Google's token
    /// endpoint for this host — a URL this application would then send a
    /// credential to.
    #[test]
    fn a_lookalike_host_selects_no_provider() {
        assert_eq!(for_imap_host("imap.gmail.com.attacker.test"), None);
        assert_eq!(for_imap_host("notimap.gmail.com"), None);
        assert_eq!(for_imap_host("imap.gmail.com.evil"), None);
        assert_eq!(for_imap_host("gmail.com"), None);
    }

    /// ⚠ Everything else is a password account (FR-1.4a) and must not be routed
    /// through a flow it does not implement.
    #[test]
    fn a_password_provider_selects_nothing() {
        assert_eq!(for_imap_host("imap.mail.me.com"), None, "iCloud");
        assert_eq!(for_imap_host("imap.fastmail.com"), None);
        assert_eq!(for_imap_host("mail.example.test"), None);
    }

    /// ⚠ `offline_access` is what makes a refresh token appear at all on
    /// Microsoft; without it the account works once and then needs re-consent
    /// with nothing saying why.
    #[test]
    fn microsoft_asks_for_offline_access_or_there_is_no_refresh_token() {
        let p = Kind::Microsoft.provider("id");
        assert!(
            p.scopes.iter().any(|s| s == "offline_access"),
            "{:?}",
            p.scopes
        );
    }

    /// ⚠ The read-only Gmail scopes cannot APPEND or STORE, so an account
    /// granted one syncs and then silently fails every write.
    ///
    /// ⚠⚠ The list is asserted WHOLE rather than with a `contains`, and it
    /// caught the `openid`/`email` addition on 2026-08-21 exactly as intended.
    /// A scope list is a consent screen: every entry is something the user is
    /// asked to grant, so one appearing without anybody deciding to add it is
    /// the failure this shape exists to prevent.
    #[test]
    fn google_asks_for_the_full_imap_scope_and_nothing_beyond_identity() {
        let p = Kind::Google.provider("id");
        assert_eq!(
            p.scopes,
            vec![
                "https://mail.google.com/".to_string(),
                // Present only to obtain the `id_token` that names the account
                // actually consented to — see `crate::identity`. Neither reads
                // mail nor grants anything.
                "openid".to_string(),
                "email".to_string(),
            ]
        );
    }

    /// ⚠ Both token endpoints must be HTTPS, or `lm_policy::check` refuses them
    /// at request time and the failure surfaces as an egress denial rather than
    /// as a typo here.
    #[test]
    fn every_endpoint_is_https() {
        for k in [Kind::Google, Kind::Microsoft] {
            let p = k.provider("id");
            assert!(
                p.authorize_url.starts_with("https://"),
                "{:?}",
                p.authorize_url
            );
            assert!(p.token_url.starts_with("https://"), "{:?}", p.token_url);
        }
    }
}
