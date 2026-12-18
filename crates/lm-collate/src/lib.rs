//! Byte-comparable sort keys, from the ICU the application already ships.
//!
//! [03 §5](../../../docs/03-ui-spec.md) virtualises the message list to ~30
//! DOM rows over a 200k-row mailbox, so ordering has to happen in the query. A
//! JS comparator cannot order a paged query, and
//! [06 §3](../../../docs/06-data-model.md)'s only sender index is on the
//! *address*. The answer is a precomputed key whose **byte order** is the order
//! the UI shows.
//!
//! That is only true if the key agrees with `Intl.Collator` in the webview, and
//! it does — measured, not assumed:
//! [`docs/spike/sender-sort-key-2026-08-13.md`](../../../docs/spike/sender-sort-key-2026-08-13.md).
//! The chain is `Intl.Collator` == `ucol_strcoll` == sort-key bytes, and it
//! holds because this is *the same library and the same CLDR data* the webview
//! uses — `libicui18n`, `libicuuc` and the 29 MB `libicudata` are in the AppDir
//! for WebKit already.
//!
//! # Two things a caller must know
//!
//! **The locale has to be passed in, never derived here.** ICU's
//! `uloc_getDefault` reads the POSIX environment; WebKitGTK feeds JSC from
//! GLib's language list, and the two disagree when `LANG` is unset (spike
//! Finding 15). A key generated against ICU's idea of the default would order
//! by one rule while the UI displayed another. The locale the UI resolved is
//! the only correct input.
//!
//! **Keys are not stable across ICU versions.** A CLDR update can reorder them,
//! and nothing in the stored bytes announces it. Anything that persists a key
//! has to persist [`icu_version`] beside it — the invalidation key is
//! `(locale, ICU version)`, not locale alone.

//! # Why this is its own crate
//!
//! ICU is a C library, so binding it needs `unsafe`. `lm-store` is
//! `#![forbid(unsafe_code)]` and stays that way: `forbid` cannot be overridden
//! by an inner `allow`, which is exactly the property that makes it worth
//! having, and carving an exception into it for one module would spend that
//! property to save a crate. `lm-secrets` reached the same conclusion from the
//! other direction — mlock "needs `libc` and `unsafe`, and this crate forbids
//! `unsafe`. It belongs with the vault."
//!
//! So the `unsafe` lives here, in a crate with no dependencies, four foreign
//! functions and a safe surface of two types. That is a boundary a reader can
//! hold in their head, which is the only kind worth drawing around `unsafe`.

include!(concat!(env!("OUT_DIR"), "/icu_syms.rs"));

/// The ordering rule was unavailable.
///
/// Deliberately its own type rather than a `String` in someone else's error:
/// a list that cannot be ordered the way the UI orders it has to say so, and
/// callers need to tell that apart from the database failing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CollateError {
    /// A locale ICU would not open, or the empty locale, which is refused.
    Locale(String),
}

impl std::fmt::Display for CollateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CollateError::Locale(why) => write!(f, "collation: {why}"),
        }
    }
}

impl std::error::Error for CollateError {}

/// A collator for one locale.
///
/// Deliberately **not** `Send` or `Sync` — it holds a raw pointer, so the
/// compiler withholds both, and that is the behaviour we want rather than a
/// limitation to work around. ICU collators are not safe to share across
/// threads, and the reader pool has eight of them; each thread that needs one
/// opens its own.
pub struct Collator {
    raw: *mut std::ffi::c_void,
    locale: String,
}

impl std::fmt::Debug for Collator {
    /// The locale, never the pointer: an address in a test failure is noise
    /// that changes every run.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Collator")
            .field("locale", &self.locale)
            .finish()
    }
}

impl Collator {
    /// Opens a collator for an **explicit** locale tag.
    ///
    /// `""` would ask ICU for its default, which is the one thing this module
    /// must not do (see the note above), so it is refused rather than passed
    /// through.
    pub fn open(locale: &str) -> Result<Self, CollateError> {
        if locale.trim().is_empty() {
            return Err(CollateError::Locale(
                "an explicit locale is required; ICU's default is derived \
                 differently from the webview's and would order by a different \
                 rule than the UI displays"
                    .into(),
            ));
        }
        let c = std::ffi::CString::new(locale)
            .map_err(|_| CollateError::Locale(format!("locale {locale:?} contains a NUL")))?;
        let mut status: UErrorCode = 0;
        // SAFETY: `c` outlives the call; `status` is a valid out-pointer.
        let raw = unsafe { ucol_open(c.as_ptr(), &mut status) };
        // ICU reports "I fell back to a less specific locale" as a POSITIVE
        // status, which is not an error: asking for `en-GB` and getting `en` is
        // correct behaviour and must not fail. Only negative values are errors.
        if status > 0 || raw.is_null() {
            if !raw.is_null() {
                unsafe { ucol_close(raw) };
            }
            return Err(CollateError::Locale(format!(
                "ICU could not open a collator for {locale:?} (status {status})"
            )));
        }
        Ok(Collator {
            raw,
            locale: locale.to_string(),
        })
    }

    /// The locale this collator was opened for.
    pub fn locale(&self) -> &str {
        &self.locale
    }

    /// The byte-comparable key for `text`.
    ///
    /// ⚠️ **The trailing NUL ICU appends is stripped**, and that does not change
    /// any ordering. A sort key contains no interior zero byte, so comparing
    /// two keys with the terminator (`strcmp`) and comparing them without it
    /// (common prefix, then shorter first — which is what SQLite's `BINARY`
    /// does to a `BLOB`) agree on every pair. Storing it would be a byte per
    /// row for nothing.
    ///
    /// ⚠️ **Two canonically equivalent strings produce the SAME key** — `élise`
    /// in NFC and NFD are equal at every collation strength, which is correct
    /// and is why the key alone is not a total order. The tiebreak belongs in
    /// the `ORDER BY`, where SQLite's `BINARY` on the UTF-8 text supplies
    /// codepoint order, matching `compareText`'s fallback in the UI.
    pub fn sort_key(&self, text: &str) -> Vec<u8> {
        let utf16: Vec<u16> = text.encode_utf16().collect();
        let len = i32::try_from(utf16.len()).unwrap_or(i32::MAX);

        // One speculative call sized for the common case, then an exact one if
        // it did not fit. ICU returns the length it NEEDS either way, so the
        // retry can never be wrong — and it is measured at ~1.5x the source
        // bytes, so the first call almost always wins.
        let mut buf = vec![0u8; utf16.len() * 2 + 16];
        // SAFETY: both pointers are valid for the lengths given; a null source
        // pointer is only possible for an empty string, where `len` is 0 and
        // ICU does not dereference it.
        let need = unsafe {
            ucol_get_sort_key(
                self.raw,
                utf16.as_ptr(),
                len,
                buf.as_mut_ptr(),
                i32::try_from(buf.len()).unwrap_or(i32::MAX),
            )
        };
        let need = need.max(0) as usize;
        if need > buf.len() {
            buf = vec![0u8; need];
            // SAFETY: as above, with a buffer ICU has just told us is enough.
            unsafe {
                ucol_get_sort_key(
                    self.raw,
                    utf16.as_ptr(),
                    len,
                    buf.as_mut_ptr(),
                    i32::try_from(buf.len()).unwrap_or(i32::MAX),
                )
            };
        }
        buf.truncate(need);
        // The terminator, and nothing else.
        if buf.last() == Some(&0) {
            buf.pop();
        }
        buf
    }
}

impl Drop for Collator {
    fn drop(&mut self) {
        // SAFETY: `raw` came from `ucol_open` and is closed exactly once.
        unsafe { ucol_close(self.raw) };
    }
}

/// The ICU version **actually loaded**, as `major.minor.patch.build`.
///
/// Read at runtime rather than reported from the build, because the AppImage
/// links one ICU and could in principle load another; the value that has to go
/// into a stamp is the one that generated the keys.
pub fn icu_version() -> String {
    let mut v = [0u8; 4];
    // SAFETY: ICU writes exactly four bytes into the array we own.
    unsafe { u_get_version(&mut v) };
    format!("{}.{}.{}.{}", v[0], v[1], v[2], v[3])
}

/// The ICU version this build was compiled and linked against.
///
/// Differs from [`icu_version`] only if the runtime loader found a different
/// library than the one on the link path, which is a situation worth being able
/// to report rather than one to assume away.
pub fn icu_version_at_build() -> &'static str {
    ICU_VERSION_AT_BUILD
}

/// The major version whose symbols this build is bound to.
pub fn icu_major_at_build() -> u32 {
    ICU_MAJOR_AT_BUILD
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Sorts as the UI does: key bytes first, codepoint order as the tiebreak.
    /// This is `ORDER BY sender_sort_key, sender_name` expressed in Rust, and
    /// the tests below are only meaningful if the two stay the same rule.
    fn sorted(locale: &str, names: &[&str]) -> String {
        let c = Collator::open(locale).expect("collator");
        let mut v: Vec<&str> = names.to_vec();
        v.sort_by(|a, b| c.sort_key(a).cmp(&c.sort_key(b)).then_with(|| a.cmp(b)));
        v.join(",")
    }

    const FIXTURE: [&str; 8] = [
        "Ökonom", "Zoe", "Ana", "Ærik", "Émile", "Ivan", "zoe", "Łukasz",
    ];

    #[test]
    fn keys_order_exactly_as_the_webview_asserts() {
        // THE test. This literal is the one `apps/ui-next/src/selftest/
        // behaviour.ts` asserts against `Intl.Collator` on all nine matrix
        // images. If Rust-side keys and the webview ever disagree, a paged list
        // reorders as the user scrolls — so the two instruments are pinned to
        // one string, in two languages, deliberately duplicated.
        assert_eq!(
            sorted("en", &FIXTURE),
            "Ærik,Ana,Émile,Ivan,Łukasz,Ökonom,zoe,Zoe"
        );
    }

    #[test]
    fn tailoring_is_actually_applied_and_not_silently_root() {
        // Locales that reorder THIS fixture. `en`, `pl` and `de` produce root's
        // order on it — not because tailoring failed but because the fixture
        // holds nothing they move — so asserting them would be a check that
        // cannot fail. These three can.
        //
        // Swedish and Danish move Æ and Ö to the end; Danish additionally puts
        // upper case first, which is the reverse of root's `zoe, Zoe`.
        assert_eq!(
            sorted("sv", &FIXTURE),
            "Ana,Émile,Ivan,Łukasz,zoe,Zoe,Ærik,Ökonom"
        );
        assert_eq!(
            sorted("da", &FIXTURE),
            "Ana,Émile,Ivan,Łukasz,Zoe,zoe,Ærik,Ökonom"
        );
        // Turkish: dotless `ı` sorts BEFORE `i`, where root does the reverse.
        assert_eq!(sorted("tr", &["isim", "ısı"]), "ısı,isim");
        assert_eq!(sorted("en", &["isim", "ısı"]), "isim,ısı");
    }

    #[test]
    fn canonically_equivalent_names_share_a_key_so_the_tiebreak_is_required() {
        // NFC vs NFD `élise`. Equal at every strength, so the key cannot
        // separate them — and must not, or a resave would reorder the list.
        // This is exactly why the ORDER BY carries a second column, and why
        // `compareText` in the UI carries a codepoint fallback.
        let c = Collator::open("en").unwrap();
        let nfc = "\u{e9}lise";
        let nfd = "e\u{301}lise";
        assert_eq!(
            c.sort_key(nfc),
            c.sort_key(nfd),
            "canonically equivalent strings produced different keys — the key \
             has become normalisation-sensitive and would reorder on a resave"
        );
        // …and with the tiebreak the order is total and stable.
        assert_ne!(nfc.cmp(nfd), std::cmp::Ordering::Equal);
    }

    #[test]
    fn an_empty_locale_is_refused_rather_than_meaning_the_icu_default() {
        // ICU's default and the webview's default are derived differently
        // (Finding 15), so "" is the one input that would silently order by a
        // different rule than the UI displays.
        let e = Collator::open("").unwrap_err();
        assert!(
            matches!(e, CollateError::Locale(_)),
            "expected a collation error, got {e:?}"
        );
        assert!(Collator::open("   ").is_err());
    }

    #[test]
    fn keys_are_byte_comparable_and_carry_no_terminator() {
        let c = Collator::open("en").unwrap();
        let k = c.sort_key("Ana");
        assert!(!k.is_empty());
        assert_ne!(k.last(), Some(&0), "the trailing NUL was not stripped");
        assert!(
            !k.contains(&0),
            "an interior NUL would break the equivalence between strcmp and \
             SQLite's BINARY comparison that the stripped terminator relies on"
        );
        // ⚠️ The empty string does NOT produce an empty key. ICU emits the
        // level separators regardless, so `""` is `[1, 1]` — measured, after
        // this test asserted `is_empty()` and was wrong. It matters because a
        // message with neither display name nor address is a real thing to
        // receive, and the property that has to hold for it is not "the key is
        // empty" but "it sorts first and stays put".
        assert_eq!(c.sort_key(""), vec![1, 1]);
        assert!(c.sort_key("") < c.sort_key("A"));
        assert!(c.sort_key("") < c.sort_key("Ærik"));
    }

    #[test]
    fn lower_case_sorts_before_upper_at_the_tertiary_level() {
        // The rule behind `zoe` before `Zoe` in the literal above, asserted
        // where it is actually visible: the keys agree byte for byte until the
        // tertiary level, and differ only there. If a future ICU or a caseFirst
        // setting changed this, the UI literal would move and this says which
        // level moved it.
        let c = Collator::open("en").unwrap();
        let lower = c.sort_key("a");
        let upper = c.sort_key("A");
        assert!(
            lower < upper,
            "lower {lower:?} did not precede upper {upper:?}"
        );
        let common = lower.iter().zip(&upper).take_while(|(l, u)| l == u).count();
        assert_eq!(
            common,
            lower.len() - 1,
            "case differed before the tertiary level: {lower:?} vs {upper:?}"
        );
    }

    #[test]
    fn the_runtime_icu_is_the_one_this_build_was_linked_against() {
        // The stamp records the RUNTIME version, so a divergence between the
        // two is worth being able to see. Majors differing would mean the
        // loader found a different ICU than the symbols are bound to, which
        // cannot happen through the AppImage but can on a developer machine.
        let rt = icu_version();
        let major = rt.split('.').next().unwrap().parse::<u32>().unwrap();
        assert_eq!(
            major,
            icu_major_at_build(),
            "runtime ICU {rt} is a different major from the build's {}",
            icu_version_at_build()
        );
    }
}
