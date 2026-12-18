//! 04 §172's extraction, against REAL containers rather than mocks.
//!
//! ⚠ The DOCX, ODT and PDF fixtures are generated files, not hand-written
//! strings: a test that feeds `xml_text` a snippet proves the traversal and
//! nothing about whether this crate can open the archive a word processor
//! actually writes. The generator is recorded in the commit that added them.

use lm_extract::{extract, ExtractError, Kind, MAX_TEXT};

const DOCX: &[u8] = include_bytes!("fixtures/sample.docx");
const ODT: &[u8] = include_bytes!("fixtures/sample.odt");
const PDF: &[u8] = include_bytes!("fixtures/sample.pdf");
const BOMB: &[u8] = include_bytes!("fixtures/bomb.docx");

#[test]
fn a_docx_yields_its_paragraph_text() {
    let t = extract(Kind::Docx, DOCX).expect("docx");
    assert!(t.contains("Quarterly figures"), "{t:?}");
    assert!(t.contains("are attached"), "{t:?}");
}

/// ⚠⚠ `w:instrText` IS MACHINE TEXT AND MUST NOT BE INDEXED. A DOCX carries
/// field codes — `MERGEFIELD`, `HYPERLINK`, `PAGEREF` — inline with prose. They
/// are not words anyone typed, and indexing them makes every mail-merged
/// document match a search for "MERGEFIELD".
#[test]
fn a_docx_field_code_is_not_indexed() {
    let t = extract(Kind::Docx, DOCX).expect("docx");
    assert!(
        !t.contains("MERGEFIELD") && !t.contains("SecretField"),
        "field-code text reached the index: {t:?}"
    );
}

/// ODT goes through the SAME traversal as DOCX — different vocabulary, same
/// text nodes. This is the test that would go red if the traversal ever started
/// matching element names.
#[test]
fn an_odt_yields_its_text_and_decodes_entities() {
    let t = extract(Kind::Odt, ODT).expect("odt");
    assert!(t.contains("Invoice for"), "{t:?}");
    // `&#252;&#223;` — numeric references, the half a hand-rolled entity table
    // forgets.
    assert!(t.contains("Grüße"), "entities not decoded: {t:?}");
}

#[test]
fn a_pdf_yields_its_text() {
    let t = extract(Kind::Pdf, PDF).expect("pdf");
    assert!(t.contains("Quarterly figures"), "{t:?}");
}

/// ⚠⚠ THE ZIP-BOMB BOUND, ON BYTES READ RATHER THAN ON A HEADER.
///
/// ❗ THE FIRST VERSION OF THIS TEST COULD NOT FAIL, and it was written in the
/// same hour as the bound it claimed to check. It asserted
/// `t.len() <= MAX_TEXT` — which `cap()` guarantees unconditionally, whether or
/// not the ZIP read is bounded at all. It tested the OUTPUT CAP and was named
/// for the INPUT BOUND, so removing `take(MAX_ZIP_MEMBER)` left it green.
///
/// ✅ What makes the bound observable: the fixture's member is 40 MB of
/// WHITESPACE followed by a marker, and `MAX_ZIP_MEMBER` is 32 MiB. A bounded
/// read stops inside the whitespace and never sees the marker; an unbounded one
/// reaches it, and since whitespace collapses to nothing the marker is the
/// entire output. Its presence is the failure.
#[test]
fn a_zip_bomb_is_bounded_rather_than_obeyed() {
    let t = extract(Kind::Docx, BOMB).expect("a bomb is capped, not an error");
    assert!(
        !t.contains("ZZMARKERZZ"),
        "the read ran past MAX_ZIP_MEMBER — the bound is not enforced: {:?}",
        &t[..t.len().min(80)]
    );
    assert!(t.len() <= MAX_TEXT, "output cap also holds");
}

/// ⚠ Not an error, and this is the common case: most attachments are images.
#[test]
fn an_image_is_not_something_to_extract_from() {
    assert_eq!(Kind::of("image/jpeg", Some("photo.jpg")), None);
    assert_eq!(Kind::of("application/zip", Some("archive.zip")), None);
}

/// ⚠⚠ MAIL LABELS EVERYTHING `application/octet-stream`. A sender doing that to
/// a PDF is being ordinary, not hostile, so the extension is a fallback — but
/// only when the MIME type said nothing useful.
#[test]
fn an_octet_stream_falls_back_to_the_extension() {
    assert_eq!(
        Kind::of("application/octet-stream", Some("report.pdf")),
        Some(Kind::Pdf)
    );
    assert_eq!(Kind::of("application/octet-stream", None), None);
    // A parameterised type still routes.
    assert_eq!(
        Kind::of("text/plain; charset=utf-8", None),
        Some(Kind::Text)
    );
}

/// Wrong parser, wrong container: a refusal, never invented text.
#[test]
fn the_wrong_parser_refuses_rather_than_inventing_text() {
    let e = extract(Kind::Docx, b"this is not a zip at all").unwrap_err();
    assert!(matches!(e, ExtractError::Malformed(_)), "{e:?}");
    let e = extract(Kind::Pdf, b"neither is this").unwrap_err();
    assert!(matches!(e, ExtractError::Malformed(_)), "{e:?}");
}

/// ⚠ `<style>` contents are not words. Without `clean_content_tags` every
/// message carrying a stylesheet contributes `font-family` to the index.
#[test]
fn html_drops_script_and_style_contents_but_keeps_prose() {
    let html = b"<html><head><title>TITLETEXT</title></head><body>\
                 <style>.a{font-family:Helvetica}</style>\
                 <script>var secret = 1;</script>\
                 <p>Hello &amp; welcome</p></body></html>";
    let t = extract(Kind::Html, html).expect("html");
    assert!(t.contains("Hello & welcome"), "{t:?}");
    assert!(!t.contains("font-family"), "style contents indexed: {t:?}");
    assert!(!t.contains("secret"), "script contents indexed: {t:?}");
    // ⚠⚠ THE TWO ASSERTIONS ABOVE TEST AMMONIA'S DEFAULTS, NOT THIS CRATE.
    // `perturb-extract` E4 stayed green with the whole `clean_content_tags`
    // call deleted, because ammonia drops script/style content by default. The
    // line that IS this crate's is `.tags(HashSet::new())` — without it the
    // markup itself survives into the index, and `<p>` is not a word.
    assert!(
        !t.contains('<') && !t.contains("<p"),
        "markup reached the index — tags() is not stripping: {t:?}"
    );
    // ⚠ A `<title>` DOES reach the index, deliberately: `clean` parses a
    // fragment, so html5ever reparents head before any list is consulted. An
    // HTML attachment's title is reasonable text to index, so this is recorded
    // as intended rather than papered over.
    assert!(
        t.contains("TITLETEXT"),
        "title text unexpectedly dropped: {t:?}"
    );
}

/// ⚠⚠ A CAP THAT PANICS IS NOT A CAP. Truncating at a byte index that lands
/// inside a multi-byte character panics, and the byte that lands there is
/// chosen by whoever sent the attachment.
#[test]
fn the_cap_truncates_on_a_character_boundary() {
    // ❗ THE FIRST VERSION OF THIS TEST COULD NOT FAIL EITHER. It used "é" — two
    // bytes — and MAX_TEXT is even, so byte index MAX_TEXT always landed
    // exactly BETWEEN characters and the boundary walk had nothing to do.
    // Deleting the walk left it green. Found by `perturb-extract` row E3.
    //
    // ✅ "€" is THREE bytes and 1048576 % 3 == 1, so the cut lands one byte
    // inside a character and the walk is the only thing preventing a panic.
    for extra in 0..4 {
        let body = "€".repeat(MAX_TEXT / 3 + 8 + extra);
        assert!(
            body.len() > MAX_TEXT,
            "fixture must exceed the cap to exercise it"
        );
        let t = extract(Kind::Text, body.as_bytes()).expect("text");
        assert!(t.len() <= MAX_TEXT, "cap exceeded at extra={extra}");
        assert!(t.chars().all(|c| c == '€'), "truncation split a character");
    }
}

#[test]
fn an_attachment_past_the_input_limit_is_refused_before_parsing() {
    let huge = vec![b'x'; lm_extract::MAX_INPUT + 1];
    // ⚠ `unwrap_err()` on an Ok here PRINTS THE WHOLE 64 MB STRING — the first
    // harness run produced a 1.1 MB evidence log of literal 'x'. Matched
    // explicitly so the failure says one line.
    let e = match extract(Kind::Text, &huge) {
        Err(e) => e,
        Ok(t) => panic!("an oversized attachment was parsed: {} bytes back", t.len()),
    };
    assert!(matches!(e, ExtractError::TooLarge { .. }), "{e:?}");
}

/// ⚠⚠ THE `catch_unwind` AROUND THE PDF PARSER, WHICH HAD NO CONTROL AT ALL
/// UNTIL THIS FIXTURE EXISTED.
///
/// `pdf-extract` indexes and unwraps its way through a format defined by what
/// Acrobat happens to tolerate, and a malformed xref is an ordinary thing to
/// receive by mail. A panic here would take down whatever thread the
/// housekeeping queue runs on — stopping the retention and blob sweeps in the
/// same closure — so one hostile attachment would cost the whole maintenance
/// pass.
///
/// ⚠ The fixture is a bit-flipped `sample.pdf`, found by `fuzz_pdf.rs` at
/// round 20 of a deterministic search. Nothing in the suite fed the parser a
/// panicking input before it, so deleting the guard left every test green —
/// which is how a protective measure gets removed later as dead code.
#[test]
fn a_pdf_that_panics_the_parser_is_caught_not_propagated() {
    const PANICKING: &[u8] = include_bytes!("fixtures/panicking.pdf");
    let e = match extract(Kind::Pdf, PANICKING) {
        Err(e) => e,
        Ok(t) => panic!("expected a refusal, got {} bytes of text", t.len()),
    };
    assert!(
        matches!(&e, ExtractError::Malformed(why) if why.contains("panicked")),
        "a panic must surface as a refusal naming itself, got {e:?}"
    );
}
