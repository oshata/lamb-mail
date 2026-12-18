//! Who the provider says just signed in — the `id_token`'s `email` claim.
//!
//! ❗ **This exists to make one error message truthful.** Until it did, the
//! address on an account came from what the USER TYPED and nothing ever
//! compared it against the account they actually consented as. Type
//! `alice@gmail.com`, pick `bob@gmail.com` on Google's consent screen, and the
//! account is created, the bundle is stored, and every sync afterwards fails —
//! because [`crate`]'s caller sends `user=alice@gmail.com` alongside Bob's
//! token and Google rejects the pair. The failure is reported as
//! `Auth::Expired`, so the user is invited to re-consent, which reproduces it
//! exactly. A loop with no exit and no explanation.
//!
//! ⚠ Note what is NOT wrong there: nothing is corrupted and no mail leaks.
//! The provider enforces the binding between the token and the mailbox, so a
//! mismatched pair simply cannot authenticate. **This is an error-quality
//! problem, and the fix is to say so before the keyring is written rather than
//! a round trip later.**
//!
//! # ⚠⚠ The signature is NOT verified, and that is a deliberate, bounded choice
//!
//! [`Identity::from_id_token`] reads the claims and does not check the JWS
//! signature. That is sound **here** and would not be sound in most places, so
//! the argument is written out rather than assumed:
//!
//! 1. The token arrives in the HTTPS response body from the provider's own
//!    token endpoint — a pinned constant in [`crate::providers`], never
//!    discovered — in reply to a request this process made carrying its own
//!    PKCE verifier. TLS authenticates that endpoint. There is no
//!    man-in-the-middle position from which to substitute a token without
//!    first breaking TLS, and an attacker who has done that owns the access
//!    token too.
//! 2. OpenID Connect Core §3.1.3.7 says so in as many words: a client MAY skip
//!    signature validation for an ID token obtained **directly from the token
//!    endpoint over TLS**, because the transport already provides the integrity
//!    the signature would.
//! 3. ⚠⚠ **And the use is a COMPARISON, never a decision.** The claim is used
//!    only to ask "is this the account the user asked to repair?" and to name
//!    both addresses if it is not. It grants nothing. Access is granted by the
//!    access token, and the provider itself binds that to a mailbox at
//!    `AUTHENTICATE XOAUTH2` time.
//!
//! ❗ **So: if this value is ever used to DECIDE who somebody is — to select an
//! account, to authorise anything, to skip a check — it needs full JWS
//! verification first, and that means a key set, a JWKS fetch and a rotation
//! story.** `an_unsigned_token_is_still_read` exists to keep that honest: it
//! documents that a forged token parses fine, so nobody can mistake this for
//! authentication.
//!
//! # ⚠ Microsoft does not always send `email`
//!
//! Entra ID omits the `email` claim unless the account has a verified mail
//! address on it, and puts the sign-in address in `preferred_username`
//! instead. A check that read only `email` would therefore refuse every
//! legitimate Outlook.com re-consent, which is worse than the bug it fixes.

use crate::base64url_decode;
use serde::Deserialize;

/// The address the provider says was signed in as.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    pub email: String,
    /// The `email_verified` claim, when the provider sent one.
    ///
    /// ⚠ Carried but deliberately NOT used to refuse. Microsoft frequently
    /// omits it, and an unverified address still identifies which mailbox was
    /// consented to — which is the only question being asked. Recording it
    /// keeps the option open without silently making it a gate.
    pub verified: Option<bool>,
}

#[derive(Deserialize)]
struct Claims {
    email: Option<String>,
    /// ⚠ Microsoft's home for the sign-in address. See the module docs.
    preferred_username: Option<String>,
    email_verified: Option<bool>,
}

impl Identity {
    /// Read the claims of `id_token`.
    ///
    /// ⚠⚠ Does not verify the signature — see the module docs for the bounded
    /// argument, which does not survive being used for anything but a
    /// comparison.
    ///
    /// Returns `None` when there is no address in it at all. That is not an
    /// error: a provider is entitled to omit the claim, and refusing a sign-in
    /// because the *check* could not run would break every account on a
    /// provider that does.
    pub fn from_id_token(id_token: &str) -> Option<Identity> {
        // header.payload.signature — the payload is the middle segment.
        let mut parts = id_token.split('.');
        let _header = parts.next()?;
        let payload = parts.next()?;
        // ⚠ A JWS has exactly three segments. Accepting two would accept a
        // bare `header.payload`, which is what an attacker who cannot sign
        // would produce; it changes nothing about what this is used for, and
        // it is refused anyway so the shape stays a JWT rather than "whatever
        // parsed".
        parts.next()?;
        if parts.next().is_some() {
            return None;
        }
        let bytes = base64url_decode(payload)?;
        let claims: Claims = serde_json::from_slice(&bytes).ok()?;
        let email = claims
            .email
            .or(claims.preferred_username)
            .map(|e| e.trim().to_string())
            .filter(|e| !e.is_empty())?;
        Some(Identity {
            email,
            verified: claims.email_verified,
        })
    }

    /// Whether this identity is the account at `expected`.
    ///
    /// ⚠⚠ **ASCII-case-insensitive and nothing more.** It is tempting to fold
    /// Gmail's dots and `+` tags here so that `a.b@gmail.com` matches
    /// `ab@gmail.com` — they are the same mailbox — but those rules are
    /// Gmail's, are not part of any address standard, and are wrong for every
    /// other provider: at a self-hosted server `a.b@` and `ab@` are two
    /// different people. A comparison that is too clever refuses nothing and
    /// silently accepts the wrong account.
    ///
    /// ⚠ The consequence, stated: someone whose account row says
    /// `a.b@gmail.com` and who consents as `ab@gmail.com` is refused, with both
    /// addresses named. That is a confusing message and a recoverable one; the
    /// alternative fails later, at IMAP, with a message that names neither.
    pub fn matches(&self, expected: &str) -> bool {
        self.email.trim().eq_ignore_ascii_case(expected.trim())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::base64url;

    /// ⚠ Uses the crate's OWN encoder rather than a second copy of the
    /// alphabet. The first draft of this file carried its own — which is
    /// exactly the duplication that lets a fixture and the code under test
    /// drift apart while both look right.
    fn seg(json: &str) -> String {
        base64url(json.as_bytes())
    }

    fn token(payload: &str) -> String {
        format!("{}.{}.{}", seg("{\"alg\":\"RS256\"}"), seg(payload), "sig")
    }

    /// ⚠⚠ RFC 7515 Appendix A.1's payload, verbatim, decoded through the real
    /// decoder. A recalled vector is how `lm-imap`'s mutf7 decoder nearly
    /// shipped wrong; this one is copied from the RFC.
    #[test]
    fn base64url_matches_rfc_7515_appendix_a1() {
        let encoded = "eyJpc3MiOiJqb2UiLA0KICJleHAiOjEzMDA4MTkzODAsDQogImh0dHA6Ly9leGFt\
                       cGxlLmNvbS9pc19yb290Ijp0cnVlfQ";
        let got = base64url_decode(encoded).expect("the RFC's own vector must decode");
        let want = "{\"iss\":\"joe\",\r\n \"exp\":1300819380,\r\n \
                    \"http://example.com/is_root\":true}";
        assert_eq!(String::from_utf8(got).unwrap(), want);
    }

    /// ⚠ The standard alphabet must NOT decode. `+` and `/` are exactly the
    /// characters base64url replaces, so accepting them would mean accepting a
    /// segment no compliant provider sends — and quietly producing different
    /// bytes than the sender encoded.
    #[test]
    fn the_standard_alphabet_is_refused() {
        assert_eq!(base64url_decode("ab+d"), None);
        assert_eq!(base64url_decode("ab/d"), None);
        assert_eq!(base64url_decode("abcd="), None, "padding is not base64url");
    }

    #[test]
    fn a_truncated_segment_is_refused_rather_than_shortened() {
        // 5 characters: 4 + 1 leftover, which encodes no whole byte.
        assert_eq!(base64url_decode("QUJDRA".get(..5).unwrap()), None);
    }

    #[test]
    fn the_email_claim_is_read() {
        let t = token("{\"email\":\"ada@example.test\",\"email_verified\":true}");
        let id = Identity::from_id_token(&t).expect("parse");
        assert_eq!(id.email, "ada@example.test");
        assert_eq!(id.verified, Some(true));
    }

    /// ⚠ Entra ID omits `email` unless the account carries a verified address,
    /// and puts the sign-in name here. Reading only `email` would refuse every
    /// legitimate Outlook.com re-consent.
    #[test]
    fn microsofts_preferred_username_is_read_when_email_is_absent() {
        let t = token("{\"preferred_username\":\"ada@outlook.test\"}");
        let id = Identity::from_id_token(&t).expect("parse");
        assert_eq!(id.email, "ada@outlook.test");
        assert_eq!(id.verified, None);
    }

    #[test]
    fn email_wins_over_preferred_username() {
        let t = token("{\"email\":\"a@e.test\",\"preferred_username\":\"b@e.test\"}");
        assert_eq!(Identity::from_id_token(&t).unwrap().email, "a@e.test");
    }

    /// ⚠ A provider that sends no address at all is not an error. Refusing the
    /// sign-in because the CHECK could not run would break every account on a
    /// provider that omits the claim — the check must fail open, and the
    /// caller decides what that means.
    #[test]
    fn a_token_with_no_address_yields_none_rather_than_an_error() {
        assert_eq!(Identity::from_id_token(&token("{\"sub\":\"123\"}")), None);
        assert_eq!(Identity::from_id_token(&token("{\"email\":\"\"}")), None);
    }

    #[test]
    fn something_that_is_not_a_jwt_is_refused() {
        assert_eq!(Identity::from_id_token(""), None);
        assert_eq!(Identity::from_id_token("a.b"), None, "two segments");
        assert_eq!(Identity::from_id_token("a.b.c.d"), None, "four segments");
        assert_eq!(Identity::from_id_token("....."), None);
    }

    /// ⚠⚠ **THIS TEST DOCUMENTS A LIMITATION, NOT A FEATURE.** The signature is
    /// not checked, so a token anyone can write parses exactly like a real one.
    /// That is sound only because the value is compared and never trusted — see
    /// the module docs. If this ever becomes an authentication decision, this
    /// test is the one that should start failing.
    #[test]
    fn an_unsigned_token_is_still_read() {
        let forged = format!(
            "{}.{}.",
            seg("{\"alg\":\"none\"}"),
            seg("{\"email\":\"attacker@evil.test\"}")
        );
        let id = Identity::from_id_token(&forged).expect("claims are read, not verified");
        assert_eq!(id.email, "attacker@evil.test");
    }

    #[test]
    fn matching_is_case_insensitive_and_ignores_surrounding_space() {
        let id = Identity {
            email: "Ada@Example.TEST".into(),
            verified: None,
        };
        assert!(id.matches("ada@example.test"));
        assert!(id.matches("  ada@example.test  "));
        assert!(!id.matches("bob@example.test"));
    }

    /// ⚠⚠ Gmail's dot-folding is deliberately NOT implemented. Those rules are
    /// Gmail's alone and are wrong everywhere else — at a self-hosted server
    /// `a.b@` and `ab@` are two different people. Asserted so that "make the
    /// comparison smarter" is a decision someone takes on purpose.
    #[test]
    fn gmail_dot_folding_is_not_applied() {
        let id = Identity {
            email: "ab@gmail.com".into(),
            verified: None,
        };
        assert!(
            !id.matches("a.b@gmail.com"),
            "folding Gmail's dots here would be a rule that is wrong for every \
             other provider"
        );
    }
}
