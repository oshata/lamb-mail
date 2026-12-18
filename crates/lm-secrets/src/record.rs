//! What one `accounts.secret_handle` names — [10 §2.1](../../../docs/10-security-privacy.md#21-storage).
//!
//! # The decision this module encodes
//!
//! `accounts.secret_handle` is a single `TEXT NOT NULL`, while 10 §2.3's OAuth
//! flow needs an access token, a refresh token **and** an expiry. HANDOFF has
//! carried that as an open question since session 7, deliberately unanswered:
//! *"whether one handle names a bundle is not a thing to guess ahead of the
//! code that stores it"*.
//!
//! **Settled 2026-08-20 with the owner: one handle names a BUNDLE.** The
//! alternatives were a handle used as a namespace prefix (`<handle>/access`,
//! `<handle>/refresh`) and a schema migration carrying several handle columns.
//!
//! ⚠⚠ **The bundle wins on ATOMICITY, which is not a nice-to-have here.** 10
//! §2.3 requires refresh to be *"serialised per account so concurrent requests
//! do not race and burn a single-use refresh token"*. With one item holding the
//! whole bundle, a refresh is one `CreateItem` with `replace = true` — a single
//! D-Bus method call on a single item, so there is no window in which the
//! access token is new and the refresh token is old. Two items cannot offer
//! that: a crash between the two writes leaves a mismatched pair, and the pair
//! being mismatched is *exactly* the burnt-refresh-token failure §2.3 names.
//! The consistency story the split shape needs is the thing the bundle does not
//! need to have.
//!
//! ⚠ **What the bundle costs, stated rather than glossed.** `expires_at` is not
//! secret, but it lives inside the encrypted item, so *"should I refresh?"*
//! would require unlocking the keyring — on a locked collection that is a user
//! prompt, at startup, before any network. That is paid for by mirroring the
//! expiry into `accounts.state`, which 06 §3.1 already reserves for exactly
//! this class of fact ("JSON: last error, backoff, circuit state"). See
//! [`Expiry`]. ⚠ The mirror is a CACHE and the bundle is the truth: they can
//! disagree if the store is restored from a backup, so the mirror may only ever
//! be used to decide *whether to look*, never as the expiry itself.
//!
//! # Why this is hand-written and not a derive
//!
//! 10 §2.2 says a secret *"cannot be serialised into an IPC payload, a log
//! line, or a prompt, because there is no code that can do it"*, and
//! [`crate::Secret`] deliberately does not implement `serde::Serialize`.
//!
//! ⚠ That guarantee is about there being no **generic** serialisation — the
//! kind a `#[derive(Serialize)]` on some future struct would sweep a secret
//! into without anybody noticing. Bytes obviously must leave the type at the
//! point they are handed to a keyring, and this module is that point: one
//! encoder, one decoder, named, tested, and returning [`crate::Secret`] rather
//! than `Vec<u8>` so the encoded buffer is wiped too. Adding
//! `#[derive(Serialize)]` anywhere in this crate would defeat all of it.

use crate::Secret;
use std::fmt;

/// The wire version of an encoded bundle.
///
/// ⚠⚠ **Bumping this is a compatibility event, and the decoder REFUSES an
/// unknown version rather than doing its best.** That is the whole value of the
/// "versioned" half of the decision: if v2 adds a field and a v1 binary reads a
/// v2 record, a lenient parse would silently drop it. Dropping a *refresh
/// token* logs the user out permanently and looks like the provider's fault.
pub const VERSION: u8 = 1;

const KIND_PASSWORD: u8 = 1;
const KIND_OAUTH: u8 = 2;

/// What a handle resolves to.
///
/// ⚠ No `Debug` derive: a derived one would print the [`Secret`] fields via
/// *their* `Debug`, which is `[redacted]`, so it would in fact be safe — but it
/// would also print `expires_at` and the variant name, and more importantly it
/// would establish the habit of deriving traits on a type holding secrets. The
/// manual impl below says what is useful and nothing else.
#[derive(Clone)]
pub enum SecretRecord {
    /// IMAP/SMTP `LOGIN` or `AUTHENTICATE PLAIN`.
    Password { password: Secret },
    /// 10 §2.3's authorization-code flow.
    ///
    /// ⚠ `refresh` is not `Option`, and that is deliberate: a provider that
    /// issues no refresh token gives an account that dies silently at the first
    /// expiry. If one ever has to be supported it should be its own variant,
    /// so the code that cannot refresh is visibly different from the code that
    /// can, rather than an `unwrap` waiting inside the refresh path.
    OAuth {
        access: Secret,
        refresh: Secret,
        /// Unix epoch seconds at which `access` stops being accepted.
        ///
        /// ⚠ Not secret, and carried here anyway — it belongs to the token it
        /// describes, and separating them is how they get out of step.
        expires_at: i64,
    },
}

impl SecretRecord {
    /// Which authentication this record can perform. Safe to log.
    pub fn kind(&self) -> &'static str {
        match self {
            SecretRecord::Password { .. } => "password",
            SecretRecord::OAuth { .. } => "oauth",
        }
    }

    /// The non-secret half, for mirroring into `accounts.state`.
    pub fn expiry(&self) -> Expiry {
        match self {
            SecretRecord::Password { .. } => Expiry::Never,
            SecretRecord::OAuth { expires_at, .. } => Expiry::At(*expires_at),
        }
    }
}

/// ⚠ `[redacted]`, like [`Secret`] itself. The variant is named because
/// "which auth is configured" is a support question; nothing else is printed.
impl fmt::Debug for SecretRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SecretRecord::{}([redacted])", self.kind())
    }
}

/// The part of a record that may live outside the keyring.
///
/// ⚠⚠ This is a **cache of the bundle, not the bundle**. It exists so the
/// scheduler can decide whether a refresh is due without provoking an unlock
/// prompt; it is written from the record whenever the record is written. If it
/// is ever wrong — a restored `store.db` beside a current keyring, say — the
/// consequence must be at worst one wasted unlock, never a token treated as
/// valid. So: use it to decide whether to LOOK, never as the expiry itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Expiry {
    /// A password does not expire on a schedule.
    Never,
    /// Unix epoch seconds.
    At(i64),
}

impl Expiry {
    /// Should a refresh be attempted at `now`?
    ///
    /// 10 §2.3: *"Refresh happens 5 minutes before expiry."*
    pub fn refresh_due(&self, now: i64) -> bool {
        match self {
            Expiry::Never => false,
            Expiry::At(t) => now >= t - REFRESH_MARGIN_SECS,
        }
    }
}

/// 10 §2.3's "5 minutes before expiry".
pub const REFRESH_MARGIN_SECS: i64 = 5 * 60;

/// Why a stored blob could not be read back as a record.
///
/// ⚠ Every variant here means **do not use this account** — none of them is
/// recoverable by guessing. A record that cannot be decoded is a record whose
/// contents are unknown, and the failure mode of guessing is authenticating
/// with the wrong bytes and tripping a provider lockout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecordError {
    /// Not even a version byte.
    Empty,
    /// Written by a newer build. See [`VERSION`].
    UnknownVersion(u8),
    /// The kind tag is not one this build knows.
    UnknownKind(u8),
    /// A length prefix ran past the end of the buffer, or a field was missing.
    Truncated,
    /// ⚠ Bytes left over after a complete record. Refused rather than ignored:
    /// trailing data means the writer and this reader disagree about the
    /// format, and "the part I understood looked fine" is not a safe reading of
    /// a credential.
    TrailingBytes(usize),
}

impl fmt::Display for RecordError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RecordError::Empty => f.write_str("the stored record is empty"),
            RecordError::UnknownVersion(v) => write!(
                f,
                "the stored record is version {v}, this build understands {VERSION} \
                 — it was written by a newer version of Lamb Mail"
            ),
            RecordError::UnknownKind(k) => write!(f, "unknown credential kind {k}"),
            RecordError::Truncated => f.write_str("the stored record is truncated"),
            RecordError::TrailingBytes(n) => {
                write!(f, "{n} unexpected bytes after the end of the record")
            }
        }
    }
}

impl std::error::Error for RecordError {}

// ---------------------------------------------------------------------------
// Encoding
// ---------------------------------------------------------------------------
//
// version:u8 | kind:u8 | field* where field = len:u32be | bytes
//
// Password: one field  (password)
// OAuth:    two fields (access, refresh) followed by expires_at:i64be
//
// ⚠ Lengths are u32 rather than a varint because the format has to be
// trivially auditable by eye; a credential store is not the place to save three
// bytes. A field longer than `MAX_FIELD` is refused on the way IN, so the
// decoder never has to trust a length it cannot satisfy.

/// The longest single field this will encode or accept.
///
/// ⚠ Bounded so a corrupt or hostile length prefix cannot make the decoder
/// allocate. 64 KiB is far beyond any real token — Google's are ~2 KiB, and the
/// largest JWT-shaped access tokens seen in the wild are tens of KiB.
pub const MAX_FIELD: usize = 64 * 1024;

/// Serialise a record for storage.
///
/// ⚠ Returns a [`Secret`], not a `Vec<u8>`: the encoded buffer *is* the
/// credential, and handing back a plain `Vec` would leave an un-wiped copy of
/// every token in the caller's frame. This is the single serialisation point
/// referred to in the module docs.
pub fn encode(r: &SecretRecord) -> Result<Secret, RecordError> {
    let mut out: Vec<u8> = Vec::new();
    out.push(VERSION);
    match r {
        SecretRecord::Password { password } => {
            out.push(KIND_PASSWORD);
            put_field(&mut out, password.expose())?;
        }
        SecretRecord::OAuth {
            access,
            refresh,
            expires_at,
        } => {
            out.push(KIND_OAUTH);
            put_field(&mut out, access.expose())?;
            put_field(&mut out, refresh.expose())?;
            out.extend_from_slice(&expires_at.to_be_bytes());
        }
    }
    Ok(Secret::new(out))
}

fn put_field(out: &mut Vec<u8>, bytes: &[u8]) -> Result<(), RecordError> {
    if bytes.len() > MAX_FIELD {
        // Refusing on the way in is what lets the decoder's bound be a
        // consistency check rather than a policy decision made twice.
        return Err(RecordError::Truncated);
    }
    out.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
    out.extend_from_slice(bytes);
    Ok(())
}

/// Read a record back.
///
/// ⚠ Strict in all three directions — version, kind, and length. See
/// [`RecordError`] for why none of them is lenient.
pub fn decode(bytes: &[u8]) -> Result<SecretRecord, RecordError> {
    if bytes.is_empty() {
        return Err(RecordError::Empty);
    }
    if bytes[0] != VERSION {
        return Err(RecordError::UnknownVersion(bytes[0]));
    }
    if bytes.len() < 2 {
        return Err(RecordError::Truncated);
    }
    let kind = bytes[1];
    let mut pos = 2usize;

    let rec = match kind {
        KIND_PASSWORD => {
            let password = take_field(bytes, &mut pos)?;
            SecretRecord::Password {
                password: Secret::new(password),
            }
        }
        KIND_OAUTH => {
            let access = take_field(bytes, &mut pos)?;
            let refresh = take_field(bytes, &mut pos)?;
            let end = pos.checked_add(8).ok_or(RecordError::Truncated)?;
            if end > bytes.len() {
                return Err(RecordError::Truncated);
            }
            let mut b = [0u8; 8];
            b.copy_from_slice(&bytes[pos..end]);
            pos = end;
            SecretRecord::OAuth {
                access: Secret::new(access),
                refresh: Secret::new(refresh),
                expires_at: i64::from_be_bytes(b),
            }
        }
        other => return Err(RecordError::UnknownKind(other)),
    };

    if pos != bytes.len() {
        return Err(RecordError::TrailingBytes(bytes.len() - pos));
    }
    Ok(rec)
}

fn take_field(bytes: &[u8], pos: &mut usize) -> Result<Vec<u8>, RecordError> {
    let hdr_end = pos.checked_add(4).ok_or(RecordError::Truncated)?;
    if hdr_end > bytes.len() {
        return Err(RecordError::Truncated);
    }
    let mut l = [0u8; 4];
    l.copy_from_slice(&bytes[*pos..hdr_end]);
    let len = u32::from_be_bytes(l) as usize;
    if len > MAX_FIELD {
        // ⚠ Checked BEFORE the slice, so a length of 4 GiB is an error rather
        // than an allocation.
        return Err(RecordError::Truncated);
    }
    let end = hdr_end.checked_add(len).ok_or(RecordError::Truncated)?;
    if end > bytes.len() {
        return Err(RecordError::Truncated);
    }
    *pos = end;
    Ok(bytes[hdr_end..end].to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn oauth() -> SecretRecord {
        SecretRecord::OAuth {
            access: Secret::new(b"ya29.a0-access".to_vec()),
            refresh: Secret::new(b"1//refresh-token".to_vec()),
            expires_at: 1_755_000_000,
        }
    }

    #[test]
    fn a_password_record_round_trips() {
        let enc = encode(&SecretRecord::Password {
            password: Secret::new(b"hunter2".to_vec()),
        })
        .unwrap();
        match decode(enc.expose()).unwrap() {
            SecretRecord::Password { password } => assert_eq!(password.expose(), b"hunter2"),
            other => panic!("decoded as {other:?}"),
        }
    }

    #[test]
    fn an_oauth_record_round_trips_all_three_fields() {
        // ⚠ All three, individually. A bundle whose expiry survives but whose
        // refresh token does not is the exact failure this shape was chosen to
        // prevent, and it would pass a test that only checked the access token.
        let enc = encode(&oauth()).unwrap();
        match decode(enc.expose()).unwrap() {
            SecretRecord::OAuth {
                access,
                refresh,
                expires_at,
            } => {
                assert_eq!(access.expose(), b"ya29.a0-access");
                assert_eq!(refresh.expose(), b"1//refresh-token");
                assert_eq!(expires_at, 1_755_000_000);
            }
            other => panic!("decoded as {other:?}"),
        }
    }

    #[test]
    fn an_empty_field_is_not_the_same_as_a_missing_one() {
        // A provider that returns an empty string must not decode as something
        // structurally different from one that returns nothing at all.
        let enc = encode(&SecretRecord::Password {
            password: Secret::new(Vec::new()),
        })
        .unwrap();
        match decode(enc.expose()).unwrap() {
            SecretRecord::Password { password } => assert!(password.is_empty()),
            other => panic!("decoded as {other:?}"),
        }
    }

    #[test]
    fn a_record_from_a_newer_version_is_refused_not_guessed() {
        // The point of the version byte. A lenient parse here would silently
        // drop whatever v2 added — and if that were the refresh token, the
        // account would log itself out and blame the provider.
        let mut enc = encode(&oauth()).unwrap().expose().to_vec();
        enc[0] = VERSION + 1;
        assert_eq!(
            decode(&enc).unwrap_err(),
            RecordError::UnknownVersion(VERSION + 1)
        );
    }

    #[test]
    fn trailing_bytes_are_refused_rather_than_ignored() {
        // "The part I understood looked fine" is not a safe reading of a
        // credential: trailing data means the writer and this reader disagree.
        let mut enc = encode(&oauth()).unwrap().expose().to_vec();
        enc.extend_from_slice(b"junk");
        assert_eq!(decode(&enc).unwrap_err(), RecordError::TrailingBytes(4));
    }

    #[test]
    fn a_truncated_record_is_refused_at_every_cut_point() {
        // ⚠ Every prefix, not a sampled one. Each cut lands in a different
        // part of the parser — mid-header, mid-field, mid-expiry — and a bound
        // that is right for two of them can be wrong for the third.
        let enc = encode(&oauth()).unwrap().expose().to_vec();
        for cut in 0..enc.len() {
            assert!(
                decode(&enc[..cut]).is_err(),
                "a {cut}-byte prefix of a {}-byte record decoded",
                enc.len()
            );
        }
        assert!(decode(&enc).is_ok(), "the full record should still decode");
    }

    #[test]
    fn a_huge_length_prefix_is_refused_without_allocating() {
        // The decoder must not trust a length it has not got the bytes for.
        // 0xFFFFFFFF is 4 GiB; reaching the `to_vec` would be the bug.
        let mut enc = vec![VERSION, KIND_PASSWORD];
        enc.extend_from_slice(&u32::MAX.to_be_bytes());
        enc.extend_from_slice(b"short");
        assert_eq!(decode(&enc).unwrap_err(), RecordError::Truncated);
    }

    #[test]
    fn an_unknown_kind_is_refused() {
        let enc = vec![VERSION, 99, 0, 0, 0, 0];
        assert_eq!(decode(&enc).unwrap_err(), RecordError::UnknownKind(99));
    }

    #[test]
    fn an_empty_blob_reports_empty_not_truncated() {
        // Distinguished because they mean different things operationally: an
        // empty item is "nothing was ever stored", a truncated one is "storage
        // corrupted what was".
        assert_eq!(decode(&[]).unwrap_err(), RecordError::Empty);
    }

    #[test]
    fn an_oversized_field_is_refused_on_the_way_in() {
        // ⚠ `unwrap_err`, not `assert_eq!` on the Result — `Secret` has no
        // `PartialEq` and must not grow one, so a Result carrying it cannot be
        // compared. The type discipline of 10 §2.2 reaching into the tests is
        // the discipline working, not an inconvenience to route around.
        let big = vec![b'x'; MAX_FIELD + 1];
        assert_eq!(
            encode(&SecretRecord::Password {
                password: Secret::new(big)
            })
            .unwrap_err(),
            RecordError::Truncated
        );
    }

    #[test]
    fn a_record_never_prints_its_contents() {
        assert_eq!(format!("{:?}", oauth()), "SecretRecord::oauth([redacted])");
        let p = SecretRecord::Password {
            password: Secret::new(b"hunter2".to_vec()),
        };
        assert_eq!(format!("{p:?}"), "SecretRecord::password([redacted])");
        assert!(!format!("{p:?}").contains("hunter2"));
    }

    #[test]
    fn the_encoded_buffer_is_itself_a_secret() {
        // Not a style point. If `encode` returned Vec<u8>, every token would
        // sit in an un-wiped allocation in the caller's frame for as long as it
        // lived — next to the Secret that was carefully wiped.
        let enc = encode(&oauth()).unwrap();
        assert_eq!(format!("{enc:?}"), "[redacted]");
    }

    // --- the expiry mirror -------------------------------------------------

    #[test]
    fn refresh_is_due_five_minutes_before_expiry() {
        // 10 §2.3's margin, at the boundary rather than near it.
        let e = Expiry::At(1000);
        assert!(!e.refresh_due(1000 - REFRESH_MARGIN_SECS - 1));
        assert!(e.refresh_due(1000 - REFRESH_MARGIN_SECS));
        assert!(e.refresh_due(1000));
        assert!(e.refresh_due(9999), "an expired token is still due");
    }

    #[test]
    fn a_password_is_never_due_for_refresh() {
        // ⚠ Including at absurd times. A `Never` that compared as a timestamp
        // would put every password account into a refresh loop it cannot
        // perform.
        assert!(!Expiry::Never.refresh_due(0));
        assert!(!Expiry::Never.refresh_due(i64::MAX));
    }

    #[test]
    fn the_expiry_mirror_matches_the_record_it_came_from() {
        assert_eq!(oauth().expiry(), Expiry::At(1_755_000_000));
        assert_eq!(
            SecretRecord::Password {
                password: Secret::new(Vec::new())
            }
            .expiry(),
            Expiry::Never
        );
    }
}
