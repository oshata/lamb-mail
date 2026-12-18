//! Modified UTF-7 — RFC 3501 §5.1.3, the encoding IMAP mailbox names use.
//!
//! # Why this exists at all
//!
//! [`crate::ListItem::name`] is raw bytes and says why: a mailbox name is
//! modified UTF-7 *unless* `UTF8=ACCEPT` (RFC 6855) was enabled, and which of
//! the two it is depends on session state the response type does not have. So
//! the decode belongs here, where the caller knows what it enabled, rather than
//! in the parser where it would be wrong half the time.
//!
//! # ⚠⚠ It is NOT standard UTF-7, and the two differences are the whole bug
//! surface
//!
//! 1. **`,` replaces `/`** in the Base64 alphabet, because `/` is a common
//!    hierarchy delimiter and would be ambiguous in a mailbox path. A decoder
//!    that reaches for an off-the-shelf Base64 alphabet gets every name
//!    containing a character in that sixth of the range wrong — and only those,
//!    so `Ren&AOk-` round-trips perfectly while a Japanese folder does not.
//! 2. **There is no padding.** The bit remainder is dropped, and RFC 3501
//!    requires it to be zero.
//!
//! ⚠ `&` is the shift character, so a literal ampersand is `&-`. A name is
//! therefore not decodable by scanning for `&`…`-` alone: `&-` has to be
//! recognised first or every literal ampersand starts a spurious Base64 run.
//!
//! # ⚠ What this refuses rather than guesses
//!
//! Every refusal below is a case where a lenient decoder produces a plausible
//! name that is not the mailbox the server meant — and a mailbox path that is
//! wrong by one character is a mailbox the app cannot open, reporting "no such
//! mailbox" about a folder the user can see in another client.

/// Why a name could not be decoded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mutf7Error {
    /// A `&` run that never reached its `-`.
    Unterminated,
    /// A character outside the modified Base64 alphabet inside a run.
    ///
    /// ⚠ Includes `/`, deliberately. In modified UTF-7 `/` is *not* in the
    /// alphabet — accepting it would decode a name no conforming server sends
    /// and would mask the exact mistake this module exists to prevent.
    BadBase64(u8),
    /// The bit remainder was not zero, or a run held a partial UTF-16 unit.
    ///
    /// RFC 3501 requires the remainder to be zero; a non-zero one means the
    /// sender and this decoder disagree about the length, so the characters
    /// already decoded cannot be trusted either.
    Ragged,
    /// A UTF-16 surrogate that is not part of a valid pair.
    ///
    /// ⚠ Refused rather than replaced with U+FFFD. A replacement character in a
    /// mailbox PATH is not a display glitch — it is a path that will not match
    /// on the wire.
    LoneSurrogate(u16),
    /// A `&` run encoding nothing (`&&-`-style), which RFC 3501 forbids.
    EmptyRun,
    /// The name was not ASCII outside its Base64 runs.
    ///
    /// ⚠ A byte above 0x7E outside a run means the name is not modified UTF-7
    /// at all — most likely raw UTF-8 from a server that assumed `UTF8=ACCEPT`.
    /// Decoding it as if it were would mangle it; see [`decode_name`].
    NotAscii(u8),
}

impl std::fmt::Display for Mutf7Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Mutf7Error::Unterminated => write!(f, "a '&' shift was never closed with '-'"),
            Mutf7Error::BadBase64(b) => {
                write!(f, "byte {b:#04x} is not in the modified Base64 alphabet")
            }
            Mutf7Error::Ragged => write!(f, "the Base64 run does not end on a UTF-16 boundary"),
            Mutf7Error::LoneSurrogate(u) => write!(f, "unpaired UTF-16 surrogate {u:#06x}"),
            Mutf7Error::EmptyRun => write!(f, "an empty '&…-' run"),
            Mutf7Error::NotAscii(b) => write!(f, "byte {b:#04x} outside a run is not ASCII"),
        }
    }
}

impl std::error::Error for Mutf7Error {}

/// Modified Base64: the standard alphabet with `,` in place of `/`.
fn sextet(b: u8) -> Option<u32> {
    let v = match b {
        b'A'..=b'Z' => b - b'A',
        b'a'..=b'z' => b - b'a' + 26,
        b'0'..=b'9' => b - b'0' + 52,
        b'+' => 62,
        // ⚠ THE DIFFERENCE. Standard Base64 has `/` here; modified UTF-7 has
        // `,`, and `/` is not in the alphabet at all.
        b',' => 63,
        _ => return None,
    };
    Some(u32::from(v))
}

/// Modified Base64, the other direction. ⚠ Must stay the exact inverse of
/// [`sextet`]; they are next to each other so a change to one is visibly a
/// change to both.
fn b64_char(v: u32) -> char {
    match v {
        0..=25 => (b'A' + v as u8) as char,
        26..=51 => (b'a' + (v - 26) as u8) as char,
        52..=61 => (b'0' + (v - 52) as u8) as char,
        62 => '+',
        // ⚠ THE DIFFERENCE, again. `,`, never `/`.
        _ => ',',
    }
}

/// Encode a mailbox name as modified UTF-7 — the inverse of [`decode`].
///
/// # ⚠⚠ WHY THIS EXISTS, 2026-09-04
///
/// For as long as this module has existed it could only decode, which was
/// coherent for a read-only client: **mailbox names only ever arrived.** Every
/// write command that names a mailbox has to send one — `COPY`, `MOVE`,
/// `APPEND`, `CREATE` — so slice 2b is the first code that needs the other
/// direction.
///
/// ❗ **And the gap was already live on the READ path.** `SELECT` built its
/// argument by quoting the name and nothing else, so a non-ASCII mailbox went
/// out as raw UTF-8 inside quotes — wrong for any server not in `UTF8=ACCEPT`
/// mode. This is not a 2b-only need; 2b only made it four commands instead of
/// one, and `CreateMailbox` makes the name **user-supplied** rather than
/// server-echoed.
///
/// # What it emits
///
/// - Printable US-ASCII (`0x20..=0x7E`) except `&` stands for itself.
/// - `&` becomes `&-`, the literal-ampersand form.
/// - Everything else — including control characters, which RFC 3501 does not
///   allow unshifted — becomes a `&…-` run of modified Base64 over the
///   **UTF-16BE** code units, with no padding.
///
/// ⚠ A surrogate PAIR is encoded as its two units inside ONE run, which is what
/// [`decode_run`] joins back together. Splitting the pair across two runs would
/// decode as two lone surrogates and be refused.
pub fn encode(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut run: Vec<u16> = Vec::new();

    // ⚠ Closes the current Base64 run, if any. Called before every literal
    // character and once at the end — a run left open would be `Unterminated`.
    fn flush(run: &mut Vec<u16>, out: &mut String) {
        if run.is_empty() {
            return;
        }
        out.push('&');
        let mut acc: u32 = 0;
        let mut bits: u32 = 0;
        for unit in run.iter() {
            acc = (acc << 16) | u32::from(*unit);
            bits += 16;
            while bits >= 6 {
                bits -= 6;
                out.push(b64_char((acc >> bits) & 0x3F));
            }
        }
        // ⚠ The remainder is padded with ZERO bits, which is what makes
        // `decode_run`'s "the remainder must be zero" check pass. Dropping the
        // remaining bits instead would lose the tail of the last unit.
        if bits > 0 {
            out.push(b64_char((acc << (6 - bits)) & 0x3F));
        }
        out.push('-');
        run.clear();
    }

    for c in name.chars() {
        match c {
            '&' => {
                flush(&mut run, &mut out);
                out.push_str("&-");
            }
            ' '..='~' => {
                flush(&mut run, &mut out);
                out.push(c);
            }
            _ => {
                let mut buf = [0u16; 2];
                run.extend_from_slice(c.encode_utf16(&mut buf));
            }
        }
    }
    flush(&mut run, &mut out);
    out
}

/// Decode one modified-UTF-7 mailbox name.
///
/// ⚠ Use [`decode_name`] unless you know the session did **not** enable
/// `UTF8=ACCEPT`; this function assumes modified UTF-7 unconditionally.
pub fn decode(raw: &[u8]) -> Result<String, Mutf7Error> {
    let mut out = String::with_capacity(raw.len());
    let mut i = 0;

    while i < raw.len() {
        let b = raw[i];
        if b != b'&' {
            // ⚠ RFC 3501 restricts the unshifted range to printable ASCII. A
            // byte above 0x7E here is the UTF8=ACCEPT case, not a name to
            // decode — see NotAscii.
            if b > 0x7e {
                return Err(Mutf7Error::NotAscii(b));
            }
            out.push(b as char);
            i += 1;
            continue;
        }

        // `&-` is a literal ampersand. Checked BEFORE treating this as a shift,
        // or every literal `&` opens a run that swallows the rest of the name.
        if raw.get(i + 1) == Some(&b'-') {
            out.push('&');
            i += 2;
            continue;
        }

        let start = i + 1;
        let end = raw[start..]
            .iter()
            .position(|c| *c == b'-')
            .map(|p| start + p)
            .ok_or(Mutf7Error::Unterminated)?;
        if start == end {
            return Err(Mutf7Error::EmptyRun);
        }

        decode_run(&raw[start..end], &mut out)?;
        i = end + 1;
    }
    Ok(out)
}

/// Decode one `&…-` run of modified Base64 into UTF-16 and then into `out`.
fn decode_run(run: &[u8], out: &mut String) -> Result<(), Mutf7Error> {
    let mut acc: u32 = 0;
    let mut bits: u32 = 0;
    // ⚠ Held across units so a surrogate PAIR can be joined. A run may split a
    // pair across any number of Base64 characters, so pairing cannot be done
    // per-character.
    let mut high: Option<u16> = None;

    for &b in run {
        let s = sextet(b).ok_or(Mutf7Error::BadBase64(b))?;
        acc = (acc << 6) | s;
        bits += 6;
        if bits < 16 {
            continue;
        }
        bits -= 16;
        let unit = ((acc >> bits) & 0xFFFF) as u16;
        acc &= (1 << bits) - 1;

        match (high, unit) {
            // A high surrogate must be followed by a low one.
            (None, 0xD800..=0xDBFF) => high = Some(unit),
            (None, 0xDC00..=0xDFFF) => return Err(Mutf7Error::LoneSurrogate(unit)),
            (None, u) => out.push(char::from_u32(u32::from(u)).ok_or(Mutf7Error::Ragged)?),
            (Some(h), 0xDC00..=0xDFFF) => {
                let c = 0x1_0000 + ((u32::from(h) - 0xD800) << 10) + (u32::from(unit) - 0xDC00);
                out.push(char::from_u32(c).ok_or(Mutf7Error::Ragged)?);
                high = None;
            }
            // A high surrogate followed by anything else.
            (Some(h), _) => return Err(Mutf7Error::LoneSurrogate(h)),
        }
    }

    if let Some(h) = high {
        return Err(Mutf7Error::LoneSurrogate(h));
    }
    // ⚠ RFC 3501: the remainder must be zero. A non-zero remainder means the
    // sender and this decoder disagree about the run's length, which makes the
    // characters already decoded untrustworthy too — so it is an error rather
    // than something to drop.
    if bits >= 6 || acc != 0 {
        return Err(Mutf7Error::Ragged);
    }
    Ok(())
}

/// Decode a mailbox name given what the session negotiated.
///
/// ⚠⚠ **`utf8_accept` is the session's, not a guess.** RFC 6855's `UTF8=ACCEPT`
/// changes the wire format of every mailbox name, and the two encodings overlap
/// for pure ASCII — so a wrong flag is invisible on `INBOX` and mangles the
/// first folder with an accent in it. The caller has to say.
pub fn decode_name(raw: &[u8], utf8_accept: bool) -> Result<String, Mutf7Error> {
    if utf8_accept {
        // Names are already UTF-8. ⚠ Invalid UTF-8 here is the server's fault
        // and is reported as such rather than lossily replaced, for the same
        // reason a lone surrogate is: this is a PATH.
        return std::str::from_utf8(raw)
            .map(str::to_string)
            .map_err(|e| Mutf7Error::NotAscii(raw[e.valid_up_to().min(raw.len() - 1)]));
    }
    decode(raw)
}

// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    /// ⚠ Every vector below is derived ARITHMETICALLY in its comment rather
    /// than recalled, because a wrong "well-known" test vector makes a wrong
    /// decoder look right. One recalled from memory during development decoded
    /// to the wrong second character and the arithmetic is what caught it.
    #[test]
    fn the_rfc_3501_encodings_decode() {
        // Pure ASCII passes through untouched.
        assert_eq!(decode(b"INBOX").unwrap(), "INBOX");
        assert_eq!(decode(b"INBOX/Sent Items").unwrap(), "INBOX/Sent Items");

        // é = U+00E9. UTF-16BE 0x00 0xE9 = 00000000 11101001
        //   -> 000000 001110 1001(00) -> 0, 14, 36 -> 'A' 'O' 'k'
        assert_eq!(decode(b"Ren&AOk-").unwrap(), "Ren\u{00E9}");

        // 台北 = U+53F0 U+5317. UTF-16BE 53 F0 53 17
        //   = 01010011 11110000 01010011 00010111
        //   -> 010100=20 'U'  111111=63 ','(modified!)  000001=1 'B'
        //      010011=19 'T'  000101=5  'F'             11+0000=48 'w'
        assert_eq!(decode(b"&U,BTFw-").unwrap(), "\u{53F0}\u{5317}");

        // A literal ampersand.
        assert_eq!(decode(b"&-").unwrap(), "&");
        assert_eq!(decode(b"R&-D").unwrap(), "R&D");
    }

    /// ⚠⚠ THE `,`-FOR-`/` SUBSTITUTION, PINNED FROM BOTH SIDES. This is the
    /// difference from standard UTF-7 and it is invisible on most names: a
    /// decoder using the standard alphabet gets `Ren&AOk-` exactly right and
    /// only fails on names whose bits land in the 63rd slot.
    #[test]
    fn the_sixty_third_symbol_is_a_comma_and_a_slash_is_refused() {
        // Same bytes as 台北 above, with the standard alphabet's `/`.
        assert_eq!(
            decode(b"&U/BTFw-"),
            Err(Mutf7Error::BadBase64(b'/')),
            "a standard-Base64 '/' was accepted — the alphabets have been conflated"
        );
        // And `,` really does carry the value 63.
        assert_eq!(sextet(b','), Some(63));
        assert_eq!(sextet(b'/'), None);
    }

    /// ⚠ A surrogate PAIR must survive, because it is one character split
    /// across two UTF-16 units and a per-unit decoder produces two errors or
    /// two replacement characters.
    #[test]
    fn a_surrogate_pair_becomes_one_character() {
        // U+1F600 = surrogates D83D DE00. Bytes D8 3D DE 00
        //   = 11011000 00111101 11011110 00000000
        //   -> 110110=54 '2'  000011=3 'D'  110111=55 '3'
        //      011110=30 'e'  000000=0 'A'  00+0000=0 'A'
        assert_eq!(decode(b"&2D3eAA-").unwrap(), "\u{1F600}");
    }

    /// ⚠⚠ A lone LOW surrogate — one arriving with no high surrogate before it.
    ///
    /// ⚠ This test exists because `perturb-imap` **U2 scored STILL GREEN**
    /// without it. There are two unpaired-surrogate rules, in two different
    /// match arms, and the single test written first only covered the *high*
    /// one below — so neutralising the low arm changed nothing any test could
    /// see. A rule per arm, a test per rule.
    #[test]
    fn an_unpaired_low_surrogate_is_refused_rather_than_replaced() {
        // DC00 alone: 11011100 00000000
        //   -> 110111=55 '3'  000000=0 'A'  0000+00=0 'A'
        let got = decode(b"&3AA-");
        assert_eq!(
            got,
            Err(Mutf7Error::LoneSurrogate(0xDC00)),
            "a low surrogate with nothing before it was accepted: {got:?}"
        );
    }

    /// ⚠⚠ A lone HIGH surrogate is REFUSED, not replaced. U+FFFD in a mailbox
    /// PATH is not a display glitch — it is a path that will never match on the
    /// wire, so the app reports "no such mailbox" about a folder the user can
    /// see in another client.
    #[test]
    fn an_unpaired_high_surrogate_is_refused_rather_than_replaced() {
        // ⚠⚠ THREE UNITS, AND THE THIRD IS THE WHOLE TEST: D834, 0041, DC00 —
        // a high surrogate, a non-surrogate, then a LOW surrogate.
        //
        // A two-unit version (high then non-low) does not discriminate, and
        // `perturb-imap` U3 scored STILL GREEN because of it: neutralising the
        // `(Some(h), _)` arm still leaves the trailing `if let Some(h) = high`
        // check to refuse the run, so the test saw an error either way. What
        // that arm actually prevents is the stale high surrogate PAIRING WITH A
        // LATER LOW ONE — which yields a valid, wrong character and no error at
        // all. Only a third unit can see it.
        //
        // D8 34 00 41 DC 00
        //  = 11011000 00110100 00000000 01000001 11011100 00000000
        //  -> 110110=54 '2'  000011=3  'D'  010000=16 'Q'  000000=0  'A'
        //     010000=16 'Q'  011101=29 'd'  110000=48 'w'  000000=0  'A'
        let got = decode(b"&2DQAQdwA-");
        assert!(
            matches!(got, Err(Mutf7Error::LoneSurrogate(_))),
            "expected a refusal, got {got:?} — a stale high surrogate paired \
             with a later low one and produced a character"
        );
    }

    /// ⚠ The other enforcement point: a run that simply ENDS on a high
    /// surrogate. Covered by the trailing check rather than by the match arm,
    /// and they are separate rules — see the three-unit test above.
    #[test]
    fn a_run_ending_on_a_high_surrogate_is_refused() {
        // D834 alone: 11011000 00110100
        //  -> 110110=54 '2'  000011=3 'D'  0100+00=010000=16 'Q'
        assert_eq!(decode(b"&2DQ-"), Err(Mutf7Error::LoneSurrogate(0xD834)));
    }

    /// ⚠ `&-` must be recognised BEFORE the shift is opened, or a literal
    /// ampersand swallows the rest of the name into a Base64 run.
    #[test]
    fn a_literal_ampersand_does_not_open_a_run() {
        assert_eq!(decode(b"A&-B&-C").unwrap(), "A&B&C");
        // Without the `&-` check this would try to decode "B" as a run and
        // then run off the end.
        assert_eq!(decode(b"Tom &- Jerry").unwrap(), "Tom & Jerry");
    }

    #[test]
    fn malformed_names_are_refused_by_kind() {
        assert_eq!(decode(b"&AOk"), Err(Mutf7Error::Unterminated));
        assert_eq!(decode(b"&"), Err(Mutf7Error::Unterminated));
        assert_eq!(decode(b"&&-"), Err(Mutf7Error::BadBase64(b'&')));
        assert_eq!(decode(b"a&!-b"), Err(Mutf7Error::BadBase64(b'!')));
        // Above printable ASCII outside a run — the UTF8=ACCEPT case.
        assert_eq!(decode("René".as_bytes()), Err(Mutf7Error::NotAscii(0xC3)));
    }

    /// ⚠⚠ A NON-ZERO REMAINDER IS AN ERROR, not something to drop. It means the
    /// sender and this decoder disagree about the run's length, which makes the
    /// characters already decoded untrustworthy as well.
    #[test]
    fn a_ragged_run_is_refused() {
        // "AOk" is a whole unit (see above); "AOkA" adds 6 bits of which the
        // remainder is non-zero.
        assert_eq!(decode(b"&AOkB-"), Err(Mutf7Error::Ragged));
    }

    /// ⚠⚠ `UTF8=ACCEPT` changes the wire format of every name, and the two
    /// encodings AGREE on pure ASCII — so a wrong flag is invisible on `INBOX`
    /// and mangles the first folder with an accent in it. Both directions are
    /// pinned.
    #[test]
    fn the_utf8_accept_flag_selects_the_encoding_and_ascii_hides_a_wrong_one() {
        let mutf7 = b"Ren&AOk-";
        let utf8 = "Ren\u{00E9}".as_bytes();

        assert_eq!(decode_name(mutf7, false).unwrap(), "Ren\u{00E9}");
        assert_eq!(decode_name(utf8, true).unwrap(), "Ren\u{00E9}");

        // The wrong flag each way is visibly wrong...
        assert_eq!(decode_name(mutf7, true).unwrap(), "Ren&AOk-");
        assert!(decode_name(utf8, false).is_err());

        // ...and on pure ASCII it is invisible, which is why the caller must
        // pass what the session actually negotiated rather than sniffing.
        assert_eq!(decode_name(b"INBOX", true).unwrap(), "INBOX");
        assert_eq!(decode_name(b"INBOX", false).unwrap(), "INBOX");
    }

    // --- encode -----------------------------------------------------------

    #[test]
    fn ascii_is_left_alone_and_an_ampersand_becomes_the_literal_form() {
        assert_eq!(encode("INBOX"), "INBOX");
        assert_eq!(encode("Sent Items"), "Sent Items");
        // ⚠ `&` is the shift character, so a literal one MUST be `&-` or the
        // decoder opens a run and swallows the rest of the name.
        assert_eq!(encode("R&D"), "R&-D");
        assert_eq!(encode("&"), "&-");
    }

    #[test]
    fn the_vector_this_modules_own_header_quotes() {
        // ❗ Not invented: the header says "`Ren&AOk-` round-trips perfectly".
        // Asserting the exact bytes is what stops encode and decode being
        // wrong in mirrored ways and agreeing with each other anyway.
        assert_eq!(encode("Ren\u{e9}"), "Ren&AOk-");
        assert_eq!(decode(b"Ren&AOk-").unwrap(), "Ren\u{e9}");
    }

    #[test]
    fn the_alphabet_uses_a_comma_and_never_a_slash() {
        // ⚠⚠ THE DIFFERENCE FROM STANDARD BASE64, and this module's header
        // calls it "the whole bug surface": an off-the-shelf alphabet gets
        // exactly the names using index 63 wrong, and only those — so a
        // round-trip test alone would not catch it.
        let s = encode("\u{ffff}");
        assert!(s.contains(','), "index 63 must emit a comma: {s:?}");
        assert!(
            !s.contains('/'),
            "'/' is not in the modified alphabet: {s:?}"
        );
        assert_eq!(decode(s.as_bytes()).unwrap(), "\u{ffff}");
    }

    #[test]
    fn a_surrogate_pair_stays_inside_one_run() {
        // ⚠ Split across two runs it would decode as two LONE surrogates and be
        // refused — `decode_run` joins a pair only within a single run.
        let s = encode("a\u{1f600}b");
        assert_eq!(s.matches('&').count(), 1, "one run, not two: {s:?}");
        assert_eq!(decode(s.as_bytes()).unwrap(), "a\u{1f600}b");
    }

    #[test]
    fn a_run_is_closed_before_a_literal_character_resumes() {
        // ⚠ Without the flush, "é1" would encode the '1' into the same run and
        // change what it means.
        let s = encode("\u{e9}1");
        assert!(
            s.ends_with("-1"),
            "the run must close before the '1': {s:?}"
        );
        assert_eq!(decode(s.as_bytes()).unwrap(), "\u{e9}1");
    }

    #[test]
    fn everything_this_module_can_decode_survives_a_round_trip() {
        for name in [
            "INBOX",
            "INBOX/Sub",
            "Ren\u{e9}",
            "\u{65e5}\u{672c}\u{8a9e}",
            "R&D",
            "&&",
            "a&b\u{e9}c&-d",
            "\u{1f600}\u{1f601}",
            "Caf\u{e9} \u{2014} notes",
            "",
            " ",
            "~",
        ] {
            let enc = encode(name);
            assert_eq!(
                decode(enc.as_bytes()).as_deref(),
                Ok(name),
                "round trip failed for {name:?} via {enc:?}"
            );
        }
    }

    #[test]
    fn a_control_character_is_encoded_rather_than_sent_raw() {
        // ⚠ RFC 3501's unshifted range is PRINTABLE ASCII. A tab sent literally
        // inside a quoted string is not a name a conforming server accepts.
        let s = encode("a\tb");
        assert!(
            !s.contains('\t'),
            "the tab must not survive literally: {s:?}"
        );
        assert_eq!(decode(s.as_bytes()).unwrap(), "a\tb");
    }
}
