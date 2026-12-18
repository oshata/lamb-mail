//! 10 §2.3's OAuth authorization-code flow with PKCE (FR-1.3).
//!
//! `lm-imap` can already authenticate with an access token — session 13's
//! `AUTHENTICATE XOAUTH2`. What was missing is anything that can **obtain**
//! one, so an OAuth account could be stored and used but never created.
//!
//! ```text
//!   pkce + state ──▶ authorize_url ──▶ system browser ──▶ loopback redirect
//!                                                              │
//!                          SecretRecord::OAuth ◀── exchange ◀───┘
//! ```
//!
//! # The rules this module exists to keep, from 10 §2.3
//!
//! - **PKCE (S256) is mandatory, not optional.** Client IDs for Google and
//!   Microsoft are public identifiers embedded in the binary, as they are for
//!   every desktop OAuth client, and **no client secret is embedded** — which
//!   is exactly why the proof-of-possession has to come from PKCE. A flow that
//!   silently fell back to `plain` would still work against both providers and
//!   would give away the property.
//! - **`state` is 32 random bytes, verified on return.** ⚠⚠ Verified with a
//!   constant-time comparison: a redirect is delivered by a local HTTP request
//!   an attacker on the machine can also make, and an early-exit compare over a
//!   value they choose leaks it a byte at a time.
//! - **Loopback redirect on `127.0.0.1:<ephemeral>`, system browser.** Never an
//!   embedded webview: that defeats the user's ability to verify the origin and
//!   their password manager's ability to check it.
//!
//! # ⚠ What this module deliberately does NOT do
//!
//! - **It does not schedule refresh.** 10 §2.3 requires refresh 5 minutes
//!   before expiry, *"serialised per account so concurrent requests do not race
//!   and burn a single-use refresh token"*. The serialisation is per **account**
//!   and this crate has no account table; [`refresh`] performs one exchange and
//!   the caller owns the lock. Named here because a caller that assumes
//!   otherwise gets a burnt refresh token and an account that needs re-consent.
//! - **It does not store anything.** It returns a [`lm_secrets::SecretRecord`];
//!   writing it is `lm-secrets`' job, and keeping the two separate is what lets
//!   the keyring be the only writer.

#![forbid(unsafe_code)]

use lm_secrets::{Secret, SecretRecord};
use sha2::{Digest, Sha256};

pub mod identity;
mod loopback;
pub mod providers;
mod refresh_sched;
pub use loopback::{Redirect, RedirectListener};
pub use refresh_sched::{EnsureError, Refresher};

/// A provider's endpoints. ⚠ Constants, never autodiscovered — the same rule
/// FR-1.4a states for iCloud's IMAP endpoints, for the same reason: a
/// discovery step is a network dependency in the middle of sign-in and a place
/// for an attacker-supplied document to name its own token endpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Provider {
    pub authorize_url: String,
    pub token_url: String,
    /// ⚠ Public by design and not a secret — see the module docs.
    pub client_id: String,
    pub scopes: Vec<String>,
}

/// What went wrong.
#[derive(Debug)]
pub enum OauthError {
    /// The authorization server said no, or the user declined.
    ///
    /// ⚠ Carries the provider's `error` code because they are actionable and
    /// different: `access_denied` is the user saying no, and `invalid_grant`
    /// on a refresh means the token was revoked and only re-consent helps.
    Provider {
        code: String,
        description: String,
    },
    /// ⚠⚠ The `state` on the redirect was not the one we sent.
    ///
    /// Treated as hostile rather than as a glitch: this is the CSRF the
    /// parameter exists to stop, and the only safe response is to discard the
    /// whole attempt.
    StateMismatch,
    Http(lm_policy::HttpError),
    Io(String),
    /// The token response was missing something the flow cannot proceed without.
    Malformed(&'static str),
}

impl std::fmt::Display for OauthError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            OauthError::Provider { code, description } => {
                write!(f, "the provider refused: {code} ({description})")
            }
            OauthError::StateMismatch => write!(
                f,
                "the redirect carried the wrong state, so it was discarded"
            ),
            OauthError::Http(e) => write!(f, "{e}"),
            OauthError::Io(e) => write!(f, "io: {e}"),
            OauthError::Malformed(w) => write!(f, "the token response had no {w}"),
        }
    }
}

impl std::error::Error for OauthError {}

/// One attempt at the flow: the secrets that tie a redirect back to us.
///
/// ⚠⚠ **Not `Clone`, and `Debug` prints nothing.** The verifier is the whole of
/// PKCE's proof — anyone holding it can redeem an intercepted authorization
/// code — so it is treated as a credential even though it lives for seconds.
pub struct Attempt {
    verifier: String,
    state: String,
    redirect_uri: String,
}

impl std::fmt::Debug for Attempt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Attempt([redacted], redirect={})", self.redirect_uri)
    }
}

impl Attempt {
    /// ⚠ The redirect URI is supplied rather than derived: it has to be the one
    /// the listener actually bound, and an ephemeral port is not known until
    /// then. Deriving it here would produce a URI the provider redirects to and
    /// nothing is listening on.
    pub fn new(redirect_uri: impl Into<String>) -> Result<Self, OauthError> {
        Ok(Attempt {
            verifier: random_urlsafe(32)?,
            state: random_urlsafe(32)?,
            redirect_uri: redirect_uri.into(),
        })
    }

    pub fn state(&self) -> &str {
        &self.state
    }

    pub fn redirect_uri(&self) -> &str {
        &self.redirect_uri
    }

    /// RFC 7636's S256 challenge: `BASE64URL(SHA256(ASCII(verifier)))`.
    ///
    /// ⚠ The hash is over the ASCII of the verifier, not over its decoded
    /// bytes. Getting that wrong produces a challenge both providers accept at
    /// the authorize step and reject at the token step — a failure that looks
    /// like a network problem, at the end of a flow the user has completed.
    pub fn challenge(&self) -> String {
        base64url(&Sha256::digest(self.verifier.as_bytes()))
    }

    /// The URL to open in the **system browser**.
    pub fn authorize_url(&self, p: &Provider) -> String {
        let mut u = url::Url::parse(&p.authorize_url).expect("provider authorize_url");
        {
            let mut q = u.query_pairs_mut();
            q.append_pair("response_type", "code");
            q.append_pair("client_id", &p.client_id);
            q.append_pair("redirect_uri", &self.redirect_uri);
            q.append_pair("scope", &p.scopes.join(" "));
            q.append_pair("state", &self.state);
            q.append_pair("code_challenge", &self.challenge());
            // ⚠⚠ NEVER `plain`. Both providers accept it and it gives away the
            // proof-of-possession that is the only thing standing in for the
            // client secret this application deliberately does not have.
            q.append_pair("code_challenge_method", "S256");
            // Refresh tokens are not issued by default on Google without both.
            q.append_pair("access_type", "offline");
            q.append_pair("prompt", "consent");
        }
        u.to_string()
    }

    /// Check a redirect's `state` against ours.
    ///
    /// ⚠⚠ **Constant time.** The redirect is delivered by a local HTTP request,
    /// which anything running as this user can also make; an early-exit compare
    /// over a value the caller chooses leaks the expected value a byte at a
    /// time, and `state` is the only thing making the redirect unforgeable.
    pub fn state_matches(&self, got: &str) -> bool {
        constant_time_eq(self.state.as_bytes(), got.as_bytes())
    }

    /// Exchange an authorization code for a token bundle.
    ///
    /// ⚠ Consumes the attempt: the verifier is single-use, and an `Attempt`
    /// left callable after a successful exchange is one a caller can replay.
    pub fn exchange(
        self,
        http: &lm_policy::HttpClient,
        p: &Provider,
        code: &str,
        now: i64,
    ) -> Result<Exchanged, OauthError> {
        let form = [
            ("grant_type", "authorization_code"),
            ("code", code),
            ("client_id", p.client_id.as_str()),
            ("redirect_uri", self.redirect_uri.as_str()),
            ("code_verifier", self.verifier.as_str()),
        ];
        let r: TokenResponse = http.post_form_json(&p.token_url, &form).map_err(map_http)?;
        // ⚠ Read the identity BEFORE the response is consumed into a record —
        // `into_record` takes `self`, and the `id_token` goes with it.
        let identity = r
            .id_token
            .as_deref()
            .and_then(identity::Identity::from_id_token);
        Ok(Exchanged {
            record: r.into_record(now, None)?,
            identity,
        })
    }
}

/// What a successful [`Attempt::exchange`] produced.
///
/// ⚠⚠ A struct rather than a bare `SecretRecord` **so the identity cannot be
/// dropped by accident.** The whole point of reading it is that a caller
/// compares it before storing anything; returning it out-of-band — on the
/// provider, in a cell, through a second call — would make forgetting to check
/// the default behaviour, and the failure of that check is invisible until an
/// account cannot authenticate.
#[derive(Debug)]
pub struct Exchanged {
    pub record: SecretRecord,
    /// Who the provider says signed in, when it said.
    ///
    /// ⚠ `None` is not a failure — a provider is entitled to omit the claim,
    /// and refusing a sign-in because the check could not run would break every
    /// account on a provider that does. See `identity`.
    pub identity: Option<identity::Identity>,
}

/// 10 §2.3's refresh.
///
/// ⚠⚠ **The caller owns the serialisation.** §2.3 requires refresh to be
/// *"serialised per account so concurrent requests do not race and burn a
/// single-use refresh token"*, and this crate has no account table to key a
/// lock on. Two concurrent calls here will each redeem the refresh token, and
/// providers that rotate it will invalidate the first — leaving an account that
/// can only be fixed by re-consent.
///
/// ⚠ A provider that does NOT return a new refresh token keeps the old one.
/// Storing an empty one would produce a record that authenticates once and then
/// cannot renew — the exact failure `SecretRecord::OAuth` refuses to model with
/// an `Option`.
pub fn refresh(
    http: &lm_policy::HttpClient,
    p: &Provider,
    current: &Secret,
    now: i64,
) -> Result<SecretRecord, OauthError> {
    let token = std::str::from_utf8(current.expose())
        .map_err(|_| OauthError::Malformed("a UTF-8 refresh token"))?
        .to_string();
    let form = [
        ("grant_type", "refresh_token"),
        ("refresh_token", token.as_str()),
        ("client_id", p.client_id.as_str()),
    ];
    let r: TokenResponse = http.post_form_json(&p.token_url, &form).map_err(map_http)?;
    r.into_record(now, Some(token))
}

/// 10 §2.3: *"Refresh happens 5 minutes before expiry"*.
pub const REFRESH_MARGIN_SECS: i64 = 300;

/// Should this record be refreshed now?
///
/// ⚠ The margin is subtracted from the EXPIRY, not added to `now`, so a caller
/// cannot make a token look fresh by passing a clock in the past.
pub fn refresh_due(expires_at: i64, now: i64) -> bool {
    now >= expires_at - REFRESH_MARGIN_SECS
}

#[derive(serde::Deserialize)]
struct TokenResponse {
    access_token: Option<String>,
    refresh_token: Option<String>,
    expires_in: Option<i64>,
    /// OIDC's `id_token`, present only because the `openid` scope is requested.
    ///
    /// ⚠ `Option`, and it stays optional even though both providers send one:
    /// a missing claim must degrade the identity CHECK, never the sign-in. See
    /// `identity`.
    id_token: Option<String>,
    error: Option<String>,
    error_description: Option<String>,
}

impl TokenResponse {
    fn into_record(self, now: i64, keep: Option<String>) -> Result<SecretRecord, OauthError> {
        // ⚠ A 200 carrying an `error` is real: some providers answer that way
        // rather than with a 4xx, so checking the status alone lets an error
        // body through as a token bundle with `None` everywhere.
        if let Some(code) = self.error {
            return Err(OauthError::Provider {
                code,
                description: self.error_description.unwrap_or_default(),
            });
        }
        let access = self
            .access_token
            .ok_or(OauthError::Malformed("access_token"))?;
        let refresh = self
            .refresh_token
            .or(keep)
            .ok_or(OauthError::Malformed("refresh_token"))?;
        // ⚠ A missing `expires_in` is treated as ALREADY EXPIRED rather than as
        // never expiring. The driver refuses an expired token by name and asks
        // for re-consent, which is recoverable; a token believed immortal fails
        // at some later sync with an authentication error nobody can explain.
        let expires_at = self.expires_in.map(|s| now + s).unwrap_or(now);
        Ok(SecretRecord::OAuth {
            access: Secret::new(access.into_bytes()),
            refresh: Secret::new(refresh.into_bytes()),
            expires_at,
        })
    }
}

/// ⚠ A 4xx from a token endpoint carries the reason in a JSON body —
/// `invalid_grant` for a revoked refresh token, which is the difference between
/// "re-consent" and "retry later". Lifting it out of the status error is what
/// makes that distinction reach the caller.
fn map_http(e: lm_policy::HttpError) -> OauthError {
    if let lm_policy::HttpError::Status { body, .. } = &e {
        #[derive(serde::Deserialize)]
        struct E {
            error: Option<String>,
            error_description: Option<String>,
        }
        if let Ok(parsed) = serde_json::from_str::<E>(body) {
            if let Some(code) = parsed.error {
                return OauthError::Provider {
                    code,
                    description: parsed.error_description.unwrap_or_default(),
                };
            }
        }
    }
    OauthError::Http(e)
}

/// `n` bytes from the OS CSPRNG, base64url-encoded without padding.
///
/// ⚠ RFC 7636 requires the verifier to be 43–128 unreserved characters; 32
/// bytes encodes to 43, which is the minimum and is what every reference client
/// uses.
fn random_urlsafe(n: usize) -> Result<String, OauthError> {
    let mut buf = vec![0u8; n];
    getrandom::getrandom(&mut buf).map_err(|e| OauthError::Io(e.to_string()))?;
    Ok(base64url(&buf))
}

const URLSAFE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

/// base64url **without padding** — RFC 4648 §5, as RFC 7636 §4.2 requires.
///
/// ⚠⚠ Not the standard alphabet, and not padded. `+` and `/` are not
/// URL-unreserved and `=` is not either; a challenge built with the standard
/// alphabet is accepted at the authorize step by both providers and rejected at
/// the token step, which puts the failure at the end of a flow the user has
/// already completed.
fn base64url(input: &[u8]) -> String {
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
        out.push(URLSAFE[(n >> 18) as usize & 63] as char);
        out.push(URLSAFE[(n >> 12) as usize & 63] as char);
        if chunk.len() > 1 {
            out.push(URLSAFE[(n >> 6) as usize & 63] as char);
        }
        if chunk.len() > 2 {
            out.push(URLSAFE[n as usize & 63] as char);
        }
    }
    out
}

/// RFC 4648 §5 base64url, without padding — the encoding RFC 7515 §2 requires
/// for every JWS segment.
///
/// ⚠ The inverse of [`base64url`] above, and kept beside it: they are a
/// pair, and `encode_decode_round_trips` is what stops one being changed
/// without the other.
///
/// ⚠ Written here rather than pulled in: the tree has no base64 dependency,
/// `lm-mime`'s decoder is the standard alphabet (`+/`) rather than base64url
/// (`-_`), and making `lm-oauth` depend on `lm-mime` would be a sideways edge
/// for twenty lines. **`Cargo.lock` cost: zero.**
///
/// ⚠⚠ Strict: no padding, no whitespace, no standard-alphabet characters. A
/// lenient decoder is right for MIME, where the corpus is other people's
/// broken output; it is wrong here, where the input came from a TLS response
/// this process asked for and anything unexpected in it is a reason to stop.
pub(crate) fn base64url_decode(s: &str) -> Option<Vec<u8>> {
    fn val(b: u8) -> Option<u32> {
        Some(match b {
            b'A'..=b'Z' => u32::from(b - b'A'),
            b'a'..=b'z' => u32::from(b - b'a') + 26,
            b'0'..=b'9' => u32::from(b - b'0') + 52,
            b'-' => 62,
            b'_' => 63,
            _ => return None,
        })
    }
    let bytes = s.as_bytes();
    // ⚠ A single leftover character cannot encode any byte. Left as an error
    // rather than ignored, so a truncated segment is refused rather than
    // silently decoded to a shorter payload.
    if bytes.len() % 4 == 1 {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() / 4 * 3);
    for chunk in bytes.chunks(4) {
        let mut acc = 0u32;
        for &b in chunk {
            acc = (acc << 6) | val(b)?;
        }
        // The chunk is 2, 3 or 4 characters: 1, 2 or 3 bytes respectively.
        let bits = chunk.len() * 6;
        acc <<= 24 - bits;
        let n = bits / 8;
        for i in 0..n {
            out.push(((acc >> (16 - i * 8)) & 0xFF) as u8);
        }
    }
    Some(out)
}

/// ⚠ Length-independent only for equal lengths; a differing length is reported
/// immediately, which leaks the length and nothing else. That is the standard
/// trade-off and it is stated rather than left to be inferred.
///
/// ⚠⚠ **NO TEST IN THIS CRATE PROVES THE TIMING PROPERTY, AND NONE CAN.**
/// `perturb-oauth` O7 originally replaced this with `a == b` and scored STILL
/// GREEN — correctly: an early-exit compare refuses exactly the same values, so
/// no assertion over inputs and outputs can tell them apart. What the harness
/// CAN guard is that the check happens at all, which is what O7 does now.
/// Named here rather than left as an untested claim in a comment, which is the
/// shape this tree keeps finding.
fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn provider() -> Provider {
        Provider {
            authorize_url: "https://accounts.example.test/o/oauth2/v2/auth".into(),
            token_url: "https://oauth2.example.test/token".into(),
            client_id: "client-123.apps".into(),
            scopes: vec!["https://mail.example.test/".into(), "offline".into()],
        }
    }

    /// ⚠⚠ RFC 7636 §4.2 vector, verbatim. The verifier and its expected S256
    /// challenge are the ONLY pair in the RFC, and a recalled one is how
    /// `lm-imap`'s mutf7 decoder nearly shipped wrong.
    #[test]
    fn the_s256_challenge_matches_rfc_7636_appendix_b() {
        let a = Attempt {
            verifier: "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk".into(),
            state: "s".into(),
            redirect_uri: "http://127.0.0.1:1/".into(),
        };
        assert_eq!(a.challenge(), "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM");
    }

    /// ⚠⚠ `+`, `/` and `=` are not URL-unreserved. A challenge built with the
    /// standard alphabet is ACCEPTED at the authorize step by both providers
    /// and rejected at the token step — a failure at the end of a flow the user
    /// has already completed.
    #[test]
    fn base64url_uses_the_url_alphabet_and_no_padding() {
        // 0xFB 0xFF encodes to `+/` under the standard alphabet.
        let s = base64url(&[0xfb, 0xff, 0xfe]);
        assert!(
            !s.contains('+') && !s.contains('/') && !s.contains('='),
            "got {s}, which is the standard alphabet, not the URL one"
        );
        assert_eq!(s, "-__-");
        // ⚠ And unpadded: 32 bytes must give RFC 7636's minimum of 43 chars,
        // not 44 with an `=`.
        assert_eq!(base64url(&[0u8; 32]).len(), 43);
    }

    /// ⚠⚠ The pair, tied together. `base64url` and `base64url_decode` are
    /// inverse functions in the same file, and nothing else forces them to
    /// agree — a change to the alphabet in one is invisible until a provider
    /// rejects a challenge or an `id_token` silently fails to parse.
    ///
    /// ⚠ Every length class: the 1-, 2- and 3-byte tail chunks are the three
    /// cases where the padding-free encoding differs, and they are exactly
    /// where an off-by-one lives. The first draft of the test helper in
    /// `identity` had one, and it was a `subtract with overflow` panic rather
    /// than a wrong answer only by luck.
    #[test]
    fn base64url_encode_decode_round_trips() {
        for len in 0..=64usize {
            let bytes: Vec<u8> = (0..len).map(|i| (i * 37 + 11) as u8).collect();
            let encoded = base64url(&bytes);
            assert!(
                !encoded.contains('=') && !encoded.contains('+') && !encoded.contains('/'),
                "len {len}: {encoded}"
            );
            assert_eq!(
                base64url_decode(&encoded).as_deref(),
                Some(bytes.as_slice()),
                "round trip failed at length {len}"
            );
        }
    }

    #[test]
    fn a_verifier_is_43_unreserved_characters() {
        let a = Attempt::new("http://127.0.0.1:1/").expect("attempt");
        assert_eq!(a.verifier.len(), 43, "RFC 7636's minimum");
        assert!(
            a.verifier
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_'),
            "verifier must be unreserved: {}",
            a.verifier
        );
    }

    /// ⚠ Two attempts must not share a verifier or a state. A constant would
    /// pass every other test in this file.
    #[test]
    fn each_attempt_gets_its_own_verifier_and_state() {
        let a = Attempt::new("http://127.0.0.1:1/").expect("a");
        let b = Attempt::new("http://127.0.0.1:1/").expect("b");
        assert_ne!(a.verifier, b.verifier);
        assert_ne!(a.state, b.state);
    }

    /// ⚠⚠ `code_challenge_method=S256`, never `plain`. Both providers accept
    /// `plain` and it gives away the proof-of-possession standing in for the
    /// client secret this application deliberately does not embed.
    #[test]
    fn the_authorize_url_demands_s256_and_carries_no_secret() {
        let a = Attempt::new("http://127.0.0.1:53682/").expect("attempt");
        let u = a.authorize_url(&provider());
        let q: std::collections::HashMap<_, _> = url::Url::parse(&u)
            .unwrap()
            .query_pairs()
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();

        assert_eq!(
            q.get("code_challenge_method").map(String::as_str),
            Some("S256")
        );
        assert_eq!(
            q.get("code_challenge"),
            Some(&a.challenge()),
            "the browser must receive the CHALLENGE, never the verifier"
        );
        assert_eq!(q.get("state"), Some(&a.state));
        assert_eq!(q.get("response_type").map(String::as_str), Some("code"));
        assert_eq!(
            q.get("redirect_uri").map(String::as_str),
            Some("http://127.0.0.1:53682/")
        );
        // ⚠⚠ The VERIFIER must never appear in a URL the browser will see.
        assert!(
            !u.contains(&a.verifier),
            "the PKCE verifier leaked into the authorize URL"
        );
        assert!(
            !q.contains_key("client_secret"),
            "no client secret is embedded — that is why PKCE is mandatory"
        );
    }

    #[test]
    fn a_mismatched_state_is_refused_and_the_right_one_is_not() {
        let a = Attempt::new("http://127.0.0.1:1/").expect("attempt");
        assert!(a.state_matches(a.state()));
        assert!(!a.state_matches("not-the-state"));
        // ⚠ Same length, one byte different — the case a length check alone
        // would let through.
        let mut wrong = a.state().to_string();
        let last = wrong.pop().unwrap();
        wrong.push(if last == 'A' { 'B' } else { 'A' });
        assert!(!a.state_matches(&wrong));
    }

    /// ⚠⚠ 10 §2.3: refresh 5 minutes BEFORE expiry. Asserted on both sides —
    /// a check that only proved "an expired token is due" passes against one
    /// that never refreshes early, which is the whole point of the margin.
    #[test]
    fn refresh_becomes_due_five_minutes_before_expiry() {
        let expiry = 1_787_000_000;
        assert!(!refresh_due(expiry, expiry - REFRESH_MARGIN_SECS - 1));
        assert!(refresh_due(expiry, expiry - REFRESH_MARGIN_SECS));
        assert!(refresh_due(expiry, expiry));
    }

    fn parse(json: &str, now: i64, keep: Option<String>) -> Result<SecretRecord, OauthError> {
        serde_json::from_str::<TokenResponse>(json)
            .expect("fixture")
            .into_record(now, keep)
    }

    #[test]
    fn a_token_response_becomes_a_record_with_an_absolute_expiry() {
        let r = parse(
            r#"{"access_token":"at","refresh_token":"rt","expires_in":3600}"#,
            1_000,
            None,
        )
        .expect("record");
        match r {
            SecretRecord::OAuth {
                access,
                refresh,
                expires_at,
            } => {
                assert_eq!(access.expose(), b"at");
                assert_eq!(refresh.expose(), b"rt");
                assert_eq!(
                    expires_at, 4_600,
                    "expires_in is relative; the record is not"
                );
            }
            other => panic!("expected OAuth, got {other:?}"),
        }
    }

    /// ⚠⚠ A provider that does not return a new refresh token keeps the old
    /// one. Storing an empty one gives a record that authenticates once and can
    /// never renew.
    #[test]
    fn a_refresh_response_without_a_new_token_keeps_the_old_one() {
        let r = parse(
            r#"{"access_token":"at2","expires_in":60}"#,
            1_000,
            Some("original".into()),
        )
        .expect("record");
        match r {
            SecretRecord::OAuth { refresh, .. } => assert_eq!(refresh.expose(), b"original"),
            other => panic!("expected OAuth, got {other:?}"),
        }
    }

    /// ⚠⚠ A 200 carrying an `error` is real — some providers answer that way.
    /// Checking the status alone lets an error body through as a bundle with
    /// `None` everywhere.
    #[test]
    fn an_error_body_with_a_success_status_is_still_an_error() {
        let e = parse(
            r#"{"error":"invalid_grant","error_description":"Token has been revoked."}"#,
            1_000,
            None,
        )
        .expect_err("must be an error");
        assert!(
            matches!(e, OauthError::Provider { ref code, .. } if code == "invalid_grant"),
            "the provider code must survive: {e}"
        );
    }

    /// ⚠ A missing `expires_in` reads as ALREADY EXPIRED, not as immortal. The
    /// driver refuses an expired token by name and asks for re-consent, which
    /// is recoverable; a token believed immortal fails at some later sync with
    /// an authentication error nobody can explain.
    #[test]
    fn a_response_with_no_expiry_is_treated_as_expired_not_as_eternal() {
        let r =
            parse(r#"{"access_token":"at","refresh_token":"rt"}"#, 5_000, None).expect("record");
        match r {
            SecretRecord::OAuth { expires_at, .. } => assert_eq!(expires_at, 5_000),
            other => panic!("expected OAuth, got {other:?}"),
        }
    }

    /// ⚠ The verifier is a credential for the seconds it exists. `Debug` on the
    /// attempt must not print it — the same rule `Secret` enforces one level
    /// down.
    #[test]
    fn debug_on_an_attempt_prints_no_secret() {
        let a = Attempt::new("http://127.0.0.1:1/").expect("attempt");
        let shown = format!("{a:?}");
        assert!(!shown.contains(&a.verifier), "the verifier leaked: {shown}");
        assert!(!shown.contains(a.state()), "the state leaked: {shown}");
    }
}
