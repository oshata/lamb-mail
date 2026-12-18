//! Looks for a PDF that makes `pdf-extract` PANIC rather than return `Err`.
//!
//! ⚠⚠ WHY THIS IS NOT AN ORDINARY TEST. `lm_extract::extract` wraps the PDF
//! parser in `catch_unwind`, and that guard had NO CONTROL: nothing in the
//! suite fed the parser an input that actually panics, so deleting the guard
//! left every test green. A protective measure nobody has watched fire is one
//! somebody deletes later believing it is dead code — which is this tree's own
//! stated failure mode, applied to a `catch_unwind`.
//!
//! ⚠ `#[ignore]` because it is a SEARCH, not an assertion: it runs a few
//! thousand mutations and its purpose is to produce a FIXTURE. Once that
//! fixture exists the real control is a normal test plus a `perturb-extract`
//! row. Run deliberately:
//!
//!   cargo test -p lm-extract --test fuzz_pdf -- --ignored --nocapture
//!
//! ⚠ Deterministic on purpose — a seeded LCG rather than `rand`. A fuzzer that
//! finds a crash you cannot reproduce has found nothing, and this tree already
//! refuses `Math.random()` in its workflow scripts for the same reason.

const SEED_PDF: &[u8] = include_bytes!("fixtures/sample.pdf");

/// Numerical Recipes' LCG. Small, deterministic, and adequate for bit-flipping.
fn lcg(state: &mut u64) -> u32 {
    *state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
    (*state >> 16) as u32
}

#[test]
#[ignore = "a search for a fixture, not an assertion — see the module docs"]
fn find_a_pdf_that_panics_the_parser() {
    // ⚠ The parser prints to stderr on malformed input, and 4000 iterations of
    // that buries the result. Silenced for the duration.
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {}));

    let mut found: Option<(u32, Vec<u8>)> = None;
    let mut errors = 0u32;
    let mut oks = 0u32;

    for round in 0..4000u32 {
        let mut state = round as u64 + 1;
        let mut bytes = SEED_PDF.to_vec();
        // One to four mutations per round: a flipped bit, a zeroed byte, or a
        // truncation. Structural damage near the xref is what tends to reach
        // the indexing code paths.
        let n = 1 + (lcg(&mut state) % 4);
        for _ in 0..n {
            if bytes.is_empty() {
                break;
            }
            let at = (lcg(&mut state) as usize) % bytes.len();
            match lcg(&mut state) % 3 {
                0 => bytes[at] ^= 1u8 << (lcg(&mut state) % 8),
                1 => bytes[at] = 0,
                _ => bytes.truncate(at.max(1)),
            }
        }

        let b = bytes.clone();
        let out = std::panic::catch_unwind(move || pdf_extract::extract_text_from_mem(&b));
        match out {
            Err(_) => {
                found = Some((round, bytes));
                break;
            }
            Ok(Ok(_)) => oks += 1,
            Ok(Err(_)) => errors += 1,
        }
    }

    std::panic::set_hook(hook);

    match found {
        Some((round, bytes)) => {
            let path = std::path::Path::new("/tmp/panicking.pdf");
            std::fs::write(path, &bytes).expect("write fixture");
            println!(
                "FUZZ FOUND a panicking PDF at round {round} ({} bytes) -> {}",
                bytes.len(),
                path.display()
            );
        }
        None => {
            println!(
                "FUZZ NO PANIC in 4000 rounds ({oks} parsed, {errors} refused cleanly). \
                 The catch_unwind stays unproven — say so rather than adding a row \
                 that cannot fail."
            );
        }
    }
}
