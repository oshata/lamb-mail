#!/usr/bin/env bash
# covers: crates/lm-extract
# ⚠ Declared rather than inferred: `harness-staleness.sh` reads `-p <crate>` and
# `CRATE=crates/<c>`, and while this harness does name the crate, an explicit
# line is what survives someone rewriting the invocation.
#
# Perturbation harness for 04 §172's attachment-text extraction.
#
# WHY THIS EXISTS, AND WHY IT IS NOT OPTIONAL FOR THIS CRATE IN PARTICULAR.
# `lm-extract` is the first thing in this application to parse a file chosen by
# the sender. 10 §11's T1 row is precisely this input — "sends arbitrary MIME,
# HTML, CSS, attachments" — and its stated mitigation is "hardened parsers".
# Every bound below is that hardening, and a bound nobody has watched fail is
# a bound nobody has actually got.
#
# ❗❗ AND THE CRATE WAS INVISIBLE BEFORE THIS FILE EXISTED. `harness-staleness.sh`
# iterates HARNESSES, not crates, so a crate no harness covers is not reported
# as uncovered — it simply never appears in the table. The tool answers "is
# anything stale" and cannot answer "is anything uncovered", so adding a crate
# silently lowers coverage while the tool stays green. That is the same shape as
# the filename glob that hid `test-matrix`, one step further out.
#
# Run it INSIDE the build container, from the repo root:
#
#   docker run --rm --network host -v "$PWD:/work" -v lm-mail-cargo:/root/.cargo-reg \
#     -w /work -e CARGO_HOME=/root/.cargo-reg lm-mail/build-base:22.04 \
#     bash packaging/perturb-extract.sh
#
# Restores the source on exit, including on interrupt.
set -uo pipefail

# ⚠⚠ ONE HARNESS AT A TIME PER CHECKOUT — the CONTAINER half of the lock.
# This harness backs up and perturbs `crates/` in the MOUNTED tree, which is the
# hazard `harness-lock.sh` exists for, and the lock cannot be taken from in
# here: a host `flock` is invisible inside the container. So the host takes it
# and this refuses without it.
# ❗ The `docker run …` line in this file's header is therefore no longer the
# way to run it. It is left in place because it documents what the wrapper does
# — and because a stale hint that REFUSES is harmless, while a stale hint that
# still works is what put two sessions in one tree on 2026-08-28.
#     bash packaging/harness-run.sh perturb-extract
. "$(dirname "${BASH_SOURCE[0]}")/lib/in-container.sh"
lm_require_wrapper perturb-extract
export PATH=/root/.cargo/bin:$PATH

CRATE=crates/lm-extract
[ -d "$CRATE/src" ] || { echo "FAIL: $CRATE not found — run from the repo root"; exit 1; }

BAK=$(mktemp -d)
cp -a "$CRATE" "$BAK/lm-extract"
restore() {
  rm -rf "$CRATE"
  cp -a "$BAK/lm-extract" "$CRATE"
  find "$CRATE" -type f -exec touch {} +
}
trap 'restore; rm -rf "$BAK"' EXIT

# ⚠ The consecutive-empty-row integrity check — see the header of the file it
# sources. `$(dirname "${BASH_SOURCE[0]}")` rather than a path relative to the
# cwd, so it resolves however the harness was invoked.
. "$(dirname "${BASH_SOURCE[0]}")/lib/integrity.sh"

pass=0; fail=0
TIMEOUT=180

baseline() {
  local out rc
  out=$(timeout $TIMEOUT cargo test -p lm-extract 2>&1); rc=$?
  if [ $rc -eq 124 ]; then
    echo "| BASE | unperturbed | — | **HARNESS BUG — the suite HANGS unperturbed** |"
    fail=$((fail+1)); return
  fi
  if echo "$out" | grep -q "0 failed" && ! echo "$out" | grep -q "FAILED"; then
    local n
    n=$(echo "$out" | sed -n 's/^test result: ok\. \([0-9]*\) passed.*/\1/p' | awk '{t+=$1} END {print t}')
    echo "| BASE | unperturbed | — | $n passed ✓ |"
    pass=$((pass+1))
  else
    echo "| BASE | unperturbed | — | **HARNESS BUG — already red** |"
    echo "$out" | grep -E "^error|FAILED|panicked" | head -5 | sed 's/^/      /'
    fail=$((fail+1))
  fi
}

# row <id> <desc> <file> <filter> <expected-substring> <perl-mutation>
row() {
  # ⚠ Every row, including ones that return early — this is what makes
  # "the last three rows" mean the last three rows. See lib/integrity.sh.
  integrity_row_start
  local id="$1" desc="$2" file="$3" filter="$4" expect="$5" mut="$6"
  restore
  perl -0777 -i -pe "$mut" "$CRATE/$file"
  # ⚠⚠ A MUTATION THAT DID NOT APPLY SCORES THE UNPERTURBED CRATE, which reads
  # exactly like a control that held. `perturb-sandbox` records python
  # replacements that silently no-opped and built cleanly; this is the same
  # guard in the same place.
  if cmp -s "$CRATE/$file" "$BAK/lm-extract/$file"; then
    echo "| $id | $desc | \`$filter\` | **HARNESS BUG — mutation did not apply** |"
    fail=$((fail+1)); integrity_empty_row "$CRATE"; return
  fi

  local out rc
  out=$(timeout $TIMEOUT cargo test -p lm-extract "$filter" 2>&1); rc=$?

  if [ $rc -eq 124 ]; then
    echo "| $id | $desc | \`$filter\` | **HUNG — not the failure under test ✗** |"
    fail=$((fail+1)); return
  fi

  local totals totp totf
  totals=$(echo "$out" | grep -oE "[0-9]+ passed; [0-9]+ failed" \
            | awk -F"[ ;]+" "{p+=\$1; f+=\$3} END{print p+0, f+0}")
  totp=${totals%% *}; totf=${totals##* }

  # ⚠⚠ THE COMPILE CHECK COMES FIRST, AND IT DID NOT ON THE FIRST RUN. A
  # mutation that does not COMPILE also produces "0 passed; 0 failed", so the
  # 0/0 branch below claimed "the filter matched no test" for two rows whose
  # filter was perfectly correct — sending the reader to debug a test name
  # instead of a broken mutation. Two of six rows, first time out.
  # ⚠⚠ "could not compile", NOT "^error:". Cargo prints `error: test failed, to
  # rerun pass ...` when a TEST fails, so a `^error:` match classified every
  # ordinary red row as a build failure — six of six on the second run, right
  # after this check was moved first to fix the opposite mistake. The two
  # failures look identical in the output and mean opposite things.
  if echo "$out" | grep -q "could not compile"; then
    echo "| $id | $desc | \`$filter\` | **DID NOT COMPILE ✗** (not a control firing) |"
    echo "$out" | grep -E "^error" | head -3 | sed 's/^/      /'
    fail=$((fail+1)); integrity_empty_row "$CRATE"; return
  fi

  # ⚠ `cargo test <filter>` matching NOTHING exits 0 with "0 passed; 0 failed",
  # which is the single most common way a check in this tree has read green
  # while never running.
  if [ "$totp" = 0 ] && [ "$totf" = 0 ]; then
    echo "| $id | $desc | \`$filter\` | **HARNESS BUG — the filter matched no test** |"
    fail=$((fail+1)); integrity_empty_row "$CRATE"; return
  fi

  local ran=0 said=0
  [ "$totf" -ge 1 ] && ran=1
  echo "$out" | grep -qF "$expect" && said=1

  if [ "$ran" = 1 ] && [ "$said" = 1 ]; then
    echo "| $id | $desc | \`$filter\` | RED ✓ |"
    pass=$((pass+1))
  elif [ "$ran" = 1 ]; then
    echo "| $id | $desc | \`$filter\` | **RED, WRONG REASON ✗** — no \"$expect\" |"
    echo "$out" | grep -A3 "panicked at" | head -6 | sed 's/^/      /'
    fail=$((fail+1))
  else
    echo "| $id | $desc | \`$filter\` | **STILL GREEN ✗** |"
    fail=$((fail+1))
  fi
}

echo "| # | Perturbation | Check that should catch it | Result |"
echo "| --- | --- | --- | --- |"
baseline

# --- the bounds on hostile input --------------------------------------------

# ⚠⚠ THE ZIP-BOMB BOUND. Deflate reaches ~1000:1, so a 41 KB archive declares a
# 40 MB member. Without `take()`, the read obeys the archive.
# ❗ The FIRST version of the test guarding this could not fail — it asserted
# the OUTPUT cap, which `cap()` guarantees unconditionally. The fixture now ends
# in a marker past the bound so the bound itself is what is observed.
row E1 "the ZIP member read is unbounded" src/lib.rs \
  a_zip_bomb_is_bounded_rather_than_obeyed \
  'the bound is not enforced' \
  's/\.take\(MAX_ZIP_MEMBER\)/.take(u64::MAX)/ or die'

# ⚠ Without this a 4 GB attachment is handed straight to `pdf-extract`.
row E2 "an attachment of any size is handed to the parser" src/lib.rs \
  an_attachment_past_the_input_limit_is_refused_before_parsing \
  'an oversized attachment was parsed' \
  's/    if bytes\.len\(\) > MAX_INPUT \{/    if false {/ or die'

# ⚠⚠ A CAP THAT PANICS IS NOT A CAP, and the byte that lands mid-character is
# chosen by whoever sent the attachment.
# ⚠ The expected string is `String::truncate`'s OWN assertion —
# `assertion failed: self.is_char_boundary(new_len)` — not the "byte index N is
# not a char boundary" message that slicing produces. Predicted wrong first
# time; the harness said RED-WRONG-REASON and was right.
# ❗ The TEST this row drives was itself vacuous until E3 was written: it used
# 2-byte characters against an even cap, so the cut never fell mid-character
# and deleting the boundary walk left it green. "€" is 3 bytes and
# 1048576 % 3 == 1.
row E3 "the cap truncates at a byte index, not a character boundary" src/lib.rs \
  the_cap_truncates_on_a_character_boundary \
  'is_char_boundary' \
  's/    while end > 0 && !s\.is_char_boundary\(end\) \{\n        end -= 1;\n    \}// or die'

# --- what must not reach the index ------------------------------------------

# ⚠ Every message carrying a stylesheet would contribute `font-family`.
row E4 "markup is not stripped, so tags reach the index" src/lib.rs \
  html_drops_script_and_style_contents_but_keeps_prose \
  'markup reached the index' \
  's/        \.tags\(HashSet::new\(\)\)// or die'

# ⚠ `w:instrText` is machine text. Indexing it makes every mail-merged document
# match a search for MERGEFIELD.
row E5 "DOCX field codes are indexed as prose" src/lib.rs \
  a_docx_field_code_is_not_indexed \
  'field-code text reached the index' \
  's/b"settings" \| b"instrText" \| b"binary-data"/b"settings" | b"binary-data"/ or die'

# --- the traversal ----------------------------------------------------------

# ⚠⚠ ENTITIES ARRIVE AS THEIR OWN EVENT in quick-xml 0.38. Dropping them does
# not lose an accent, it CORRUPTS THE WORD — `Gr&#252;&#223;e` became "Gr e",
# and that document stops being findable by its own text. Measured while
# writing this crate, which is why the ODT fixture carries numeric references.
row E6 "entity references are dropped instead of resolved" src/lib.rs \
  an_odt_yields_its_text_and_decodes_entities \
  'entities not decoded' \
  's/            Ok\(Event::GeneralRef\(r\)\) if skip_depth == 0 => \{/            Ok(Event::GeneralRef(r)) if skip_depth == 0 \&\& false => {/ or die'

# --- the panic guard --------------------------------------------------------

# ⚠⚠ THIS ROW EXISTS BECAUSE THE GUARD IT BREAKS HAD NO CONTROL AT ALL.
# `pdf_text` wraps the parser in `catch_unwind`, and nothing in the suite fed
# `pdf-extract` an input that PANICS — so deleting the guard left every test
# green, which is precisely how a protective measure gets removed later by
# someone reasonably concluding it is dead code.
#
# ✅ The fixture is a bit-flipped `sample.pdf` found by `tests/fuzz_pdf.rs` at
# round 20 of a deterministic search (seeded LCG, not `rand`: a crash you cannot
# reproduce has found nothing).
#
# ⚠ The expected string is the panic's ORIGIN — it comes out of pdf-extract's
# own source — which is exactly the property under test: without the guard the
# panic escapes this crate. Determined by running the mutation and READING the
# output, after three earlier rows in this file were RED-WRONG-REASON from
# predicting the message instead.
# ⚠ The mutation needs the explicit type: `Ok(...)` alone cannot infer the error
# parameter and fails to compile, which the harness would report as a build
# failure rather than a control.
row E7 "a panicking PDF is propagated instead of caught" src/lib.rs \
  a_pdf_that_panics_the_parser_is_caught_not_propagated \
  'pdf-extract' \
  's/    let out = std::panic::catch_unwind\(std::panic::AssertUnwindSafe\(\|\| \{\n        pdf_extract::extract_text_from_mem\(bytes\)\n    \}\)\);/    let out: Result<_, Box<dyn std::any::Any + Send>> = Ok(pdf_extract::extract_text_from_mem(bytes));/ or die'

echo
echo "**$pass passed / $fail failed.**"
[ "$fail" -eq 0 ] || exit 1
