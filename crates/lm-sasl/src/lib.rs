//! SASL encodings — currently only what `AUTHENTICATE XOAUTH2` needs.
//!
//! ⚠ A base64 encoder lives here rather than as a dependency because the tree
//! has exactly one other base64 need (`lm-mime`'s decoder, which is a decoder)
//! and because 11 §2.1's system-library contract makes every added crate a
//! support commitment. Twenty lines is cheaper than that, and this alphabet
//! cannot be the wrong one: unlike modified UTF-7, standard base64 is standard
//! base64.

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Standard base64 with padding — RFC 4648 §4.
pub fn encode(input: &[u8]) -> String {
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
        out.push(ALPHABET[(n >> 18) as usize & 63] as char);
        out.push(ALPHABET[(n >> 12) as usize & 63] as char);
        // ⚠ Padding is driven by the SOURCE length, not by whether the decoded
        // byte happened to be zero. A `\0` in the input is data, and treating
        // it as absent truncates the value silently.
        out.push(if chunk.len() > 1 {
            ALPHABET[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            ALPHABET[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

/// The XOAUTH2 initial client response.
///
/// ⚠⚠ **The separators are `\x01`, not spaces, and the message ends with
/// TWO of them.** `user=…^Aauth=Bearer …^A^A` is the whole format, and a
/// missing trailing `\x01` is accepted by some servers and rejected by others —
/// which presents as "this account works on Outlook and not on Gmail" rather
/// than as a formatting bug.
/// ⚠ There is exactly one space in the message and it is inside
/// `Bearer <token>`.
pub fn xoauth2(user: &str, access_token: &str) -> String {
    encode(format!("user={user}\x01auth=Bearer {access_token}\x01\x01").as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// ⚠ Vectors from RFC 4648 §10, which is the only place they should come
    /// from. A recalled vector is how `lm-imap`'s mutf7 decoder nearly shipped
    /// wrong — see that module.
    #[test]
    fn base64_matches_rfc_4648_section_10() {
        for (input, want) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(encode(input.as_bytes()), want, "encoding {input:?}");
        }

        // ❗❗ THE VECTORS ABOVE CANNOT TELL STANDARD BASE64 FROM URL-SAFE.
        // Every one of them is ASCII text, and none reaches alphabet index 62
        // or 63 — so `+`/`/` versus `-`/`_` never appears in the expected
        // output. `perturb-sasl` A1 swapped the alphabet for the url-safe one
        // and this test scored **STILL GREEN**, on 2026-09-03.
        //
        // ⚠ That is the SECOND time a perturbation harness has found a hole in
        // THIS FILE's tests rather than in its code — see the note on the NUL
        // test below, which records the first. Vectors taken faithfully from a
        // spec are still only as good as the range they cover.
        //
        // ❗ And it is the same failure `perturb-oauth`'s header describes from
        // the other side: the wrong alphabet produces a PKCE challenge both
        // providers ACCEPT at the authorize step and reject at the token step,
        // at the end of a flow the user has already completed.
        //
        // ⚠ `FB F0 00` is chosen to land on both: its six-bit groups are
        // 62, 63, 0, 0.
        assert_eq!(
            encode(&[0xFB, 0xF0, 0x00]),
            "+/AA",
            "index 62 and 63 must be + and /, not the url-safe - and _"
        );
    }

    /// ⚠⚠ A NUL is DATA, and the vector that matters is the one where the NUL
    /// is the LAST byte of a full three-byte group — `b"ab\0"`. Padding driven
    /// by the byte value rather than by the source length emits `YWI=` there,
    /// which decodes to two bytes instead of three.
    ///
    /// ⚠ This test had `b"a\0c"` and `b"a\0"` and NOTHING ELSE until
    /// `perturb-imap` X3 scored STILL GREEN against it: in the first the last
    /// byte is not NUL, and the second is a two-byte chunk that never reaches
    /// the branch. Both vectors were about NULs and neither exercised the line.
    /// The harness found the hole in the test, not in the code — session 12's
    /// lesson, arriving on schedule.
    #[test]
    fn a_nul_byte_is_encoded_rather_than_treated_as_absent() {
        assert_eq!(
            encode(b"ab\0"),
            "YWIA",
            "a trailing NUL is a byte, not padding"
        );
        assert_eq!(encode(b"a\0c"), "YQBj");
        assert_eq!(encode(b"a\0"), "YQA=");
        // And the middle position, for the same reason one position up.
        assert_eq!(encode(b"a\0\0"), "YQAA");
    }

    /// ⚠⚠ Derived by hand from the format rather than recalled, and the
    /// separators are what the assertion is about: `\x01` between the fields
    /// and TWO at the end.
    #[test]
    fn the_xoauth2_message_uses_control_a_separators_and_ends_with_two() {
        let b64 = xoauth2("u@e.test", "tok");
        // Decode by round-tripping through the alphabet rather than trusting a
        // second implementation.
        let raw = decode_for_test(&b64);
        assert_eq!(
            raw, b"user=u@e.test\x01auth=Bearer tok\x01\x01",
            "the XOAUTH2 message is not the bytes the mechanism specifies"
        );
        assert_eq!(
            raw.iter().filter(|&&b| b == 1).count(),
            3,
            "one separator between the fields and two at the end"
        );
        assert_eq!(
            raw.iter().filter(|&&b| b == b' ').count(),
            1,
            "the only space is the one inside Bearer <token>"
        );
    }

    fn decode_for_test(s: &str) -> Vec<u8> {
        let mut bits = Vec::new();
        for c in s.bytes().filter(|&c| c != b'=') {
            let v = ALPHABET.iter().position(|&a| a == c).expect("alphabet") as u32;
            bits.push(v);
        }
        let mut out = Vec::new();
        for chunk in bits.chunks(4) {
            let mut n = 0u32;
            for (i, v) in chunk.iter().enumerate() {
                n |= v << (18 - 6 * i);
            }
            let take = chunk.len() * 6 / 8;
            for i in 0..take {
                out.push((n >> (16 - 8 * i)) as u8);
            }
        }
        out
    }
}
