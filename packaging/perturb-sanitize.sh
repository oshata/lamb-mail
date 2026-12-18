#!/usr/bin/env bash
# Perturbation harness for the sanitiser — `lm-sanitize`, 10 §4.
#
# Break the thing deliberately, run the check that is supposed to be watching
# it, and require that check to go RED.
#
# WHY THIS CRATE NEEDS IT MORE THAN ANY OTHER. 10 §1 T1 — the message sender —
# chooses every byte that goes through here. This is the only crate in the
# workspace whose whole input is attacker-controlled by design, and a sanitiser
# that stops sanitising does not fail: it renders. The message looks right, the
# tests pass, and the layer that was supposed to be one of six is zero of six.
#
# ⚠️ The rows below are not a threat list. They are the list of ways THIS
# implementation could stop doing what 10 §4 says, each paired with the check
# that must notice.
#
# ⚠️ EXIT CODE ALONE IS NOT ENOUGH. Every row requires `0 passed; 1 failed` —
# proving the crate still COMPILED and the named test RAN and FAILED — and a
# specific message.
#
# ⚠️ AND A NO-OP MUTATION IS INDISTINGUISHABLE FROM A CONTROL THAT DID NOT FIRE.
# `row` `cmp`s the file after mutating and calls an unchanged file a harness bug.
#
#   docker run --rm --network host -v "$PWD:/work" -v lm-mail-cargo:/root/.cargo-reg \
#     -w /work -e CARGO_HOME=/root/.cargo-reg lm-mail/build-base:22.04 \
#     bash packaging/perturb-sanitize.sh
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
#     bash packaging/harness-run.sh perturb-sanitize
. "$(dirname "${BASH_SOURCE[0]}")/lib/in-container.sh"
lm_require_wrapper perturb-sanitize
export PATH=/root/.cargo/bin:$PATH

SRC=crates/lm-sanitize/src/lib.rs
[ -f "$SRC" ] || { echo "FAIL: $SRC not found — run from the repo root"; exit 1; }

BAK=$(mktemp -d)
cp "$SRC" "$BAK/lib.rs"
restore() { cp "$BAK/lib.rs" "$SRC"; }
trap 'restore; rm -rf "$BAK"' EXIT

# ⚠ The consecutive-empty-row integrity check — see the header of the file it
# sources. `$(dirname "${BASH_SOURCE[0]}")` rather than a path relative to the
# cwd, so it resolves however the harness was invoked.
. "$(dirname "${BASH_SOURCE[0]}")/lib/integrity.sh"
# ⚠⚠ The row scorer, adopted 2026-09-09 — see lib/verdict.sh. This file
# already required the named reason; what it gained is the ability to tell a
# HUNG run from a green one.
. "$(dirname "${BASH_SOURCE[0]}")/lib/verdict.sh"
# ⚠ ONE literal for the clock and the message that reports it.
LIMIT=180

pass=0; fail=0

baseline() {
  local out
  out=$(timeout 180 cargo test -p lm-sanitize 2>&1)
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

# ⚠ Extra `-e` expressions after the fifth argument are passed straight to
# perl, so one row can remove TWO guards at once. That is needed wherever two
# layers overlap: see S5.
row() {
  # ⚠ Every row, including ones that return early — this is what makes
  # "the last three rows" mean the last three rows. See lib/integrity.sh.
  integrity_row_start
  local id="$1" desc="$2" filter="$3" expect="$4" mut="$5"; shift 5
  restore
  perl -0777 -i -pe "$mut" "$@" "$SRC"
  if cmp -s "$SRC" "$BAK/lib.rs"; then
    echo "| $id | $desc | \`$filter\` | **HARNESS BUG — mutation did not apply** |"
    fail=$((fail+1)); integrity_empty_row "$SRC"; return
  fi
  local out rc
  out=$(timeout "$LIMIT" cargo test -p lm-sanitize "$filter" 2>&1)
  rc=$?
  if echo "$out" | grep -q "0 passed; 0 failed"; then
    echo "| $id | $desc | \`$filter\` | **HARNESS BUG — the filter matched no test** |"
    fail=$((fail+1)); integrity_empty_row "$SRC"; return
  fi
  # ⚠⚠ SCORED BY lib/verdict.sh SINCE 2026-09-09. What this file already did
  # well — requiring the named assertion's TEXT, not merely a red — is now the
  # scorer's `expect-string`. What it could not do is tell a HUNG run from a
  # green one: `timeout` prints no result line, so the old chain fell through
  # every branch to **STILL GREEN ✗** — a loud failure with the wrong cause,
  # which is the class this migration closes.
  #
  # ⚠ ONE DELIBERATE LOOSENING, STATED RATHER THAN SLIPPED IN. The old test was
  # exactly `0 passed; 1 failed` — a proxy for "the crate compiled and only the
  # named test ran", and WRONG for any filter selecting more than one test
  # (`perturb-store`'s P1 legitimately reports `6 passed, 1 failed`). The scorer
  # requires a failure AND the named text, which is the assertion this was
  # always reaching for.
  local cell
  if cell=$(perturb_verdict "$rc" "$LIMIT" RED "$out" "$expect"); then
    pass=$((pass+1))
  else
    fail=$((fail+1))
  fi
  echo "| $id | $desc | \`$filter\` | $cell |"

  # ⚠ Context for the cells a reader cannot act on without it. From the function
  # body, never a subshell — lib/integrity.sh says why.
  case "$cell" in
    *"WRONG REASON"*) echo "$out" | grep -A3 "panicked at" | head -6 | sed 's/^/      /' ;;
    *"DID NOT COMPILE"*)
      echo "$out" | grep -E "^error" | head -3 | sed 's/^/      /'
      integrity_empty_row "$SRC" ;;
    *"FILTER MATCHED NO TEST"*) integrity_empty_row "$SRC" ;;
  esac
}


echo "| # | Perturbation | Check that should catch it | Result |"
echo "| --- | --- | --- | --- |"
baseline

# --- layer 2: the allowlist -------------------------------------------------

# ⚠⚠ THE ONE THAT MATTERS MOST. ammonia's default builder already strips
# scripts, so this asks whether the STRICTER choices here are load-bearing:
# dropping tags WITH their contents. Without it `<script>` loses its tag and
# keeps its source as visible text, and `<style>` pastes its CSS into the body.
row S1 "elements are stripped but their contents kept" \
  script_and_style_lose_their_contents_not_just_their_tags \
  'rendered as text' \
  's/        \.clean_content_tags\(drop_with_contents\(\)\)/        .clean_content_tags(std::collections::HashSet::new())/'

# ⚠ The scheme pre-filter is what stops `javascript:` and `data:` reaching the
# rewriter at all. Widening it to "everything" leaves only `rewrite` in the way,
# which is exactly the single-layer arrangement 10 §4 exists to avoid.
# ⚠⚠ THERE IS NO ROW FOR THE `url_schemes` PRE-FILTER either. Written as S2 —
# admitting `javascript:` to it — it scored STILL GREEN, because `rewrite` is
# default-deny and refuses anything it does not explicitly handle. The
# pre-filter is the outer of two fences and the inner one is doing the work.

# ⚠⚠ THERE IS NO ROW FOR "unhandled URL attributes pass through". Written as
# S3, it scored STILL GREEN: `ammonia`'s own tag/attribute allowlist already
# drops `srcset`, `ping`, `background` and `formaction` before `rewrite` is
# reached, so this crate's default-deny is a second fence behind a first one
# that is doing the work. It is kept — it becomes load-bearing the moment an
# attribute is added to `generic_attributes` — but a row asserting a control
# that cannot fail is the thing this harness exists to catch, so it is named
# here rather than scored.

# --- layer 2: CSS -----------------------------------------------------------

# ⚠⚠ ammonia's own `filter_style_properties` does NOT catch this — it allowlists
# property NAMES and does not judge values, and `width` is an ordinary property
# to allow. Measured: without `scrub_css`, `width:expression(alert(1))` survives.
row S4 "style attribute values are not scrubbed" \
  layer_2_removes_everything_10_section_4_names \
  'survived' \
  's/    if attribute == "style" \{\n        return Some\(Cow::Owned\(scrub_css\(value\)\)\);\n    \}//'

# ⚠⚠ ONE ROW FOR THE PAIR, and the reason is the finding. `scrub_css` and
# `ammonia`'s `filter_style_properties` overlap almost completely: removing
# either alone leaves the other catching every case (both scored STILL GREEN as
# separate rows S5 and S6, and a probe confirmed why — `filter_style_properties`
# drops `width:expression(…)` as an invalid declaration and `background-image`
# as a disallowed property). Only removing BOTH lets it through. That is what
# defence in depth looks like from the inside; scoring each half separately
# would have been scoring two controls that cannot fail.
row S5 "BOTH CSS filters are removed — the scrub and the property allowlist" \
  layer_2_removes_everything_10_section_4_names \
  'survived' \
  's/    if attribute == "style" \{\n        return Some\(Cow::Owned\(scrub_css\(value\)\)\);\n    \}//;' \
  -e 's/        \.filter_style_properties\(style_properties\(\)\)//;'

# --- layer 5: cid -----------------------------------------------------------

# ⚠ 10 §4: lmmail-cid: resolves only to parts of THIS message. Minting a URL for
# a part we already know is absent moves the check to runtime.
row S7 "a cid: is rewritten without checking the part exists" \
  a_cid_reference_to_a_part_this_message_does_not_have_is_dropped \
  'lmmail-cid' \
  's/        if !cids\.contains\(&cid\) \{\n            return None;\n        \}//'

# ⚠ The message id in the URL is what stops a minted URL addressing another
# message. Dropping it makes the id a suggestion.
row S8 "application URLs stop naming the message they were minted for" \
  an_application_url_names_the_message_it_was_minted_for \
  'assertion' \
  's/            "\{CID_SCHEME\}:\/\/\{URL_HOST\}\/m\{\}\/\{\}",\n            self\.message_id,/            "{CID_SCHEME}:\/\/{URL_HOST}\/m0\/{}",/'

# --- layer 5: remote --------------------------------------------------------

# ⚠⚠ If a fetchable http: URL survives into the document, layer 4's CSP is the
# ONLY thing between a message and a tracking pixel.
row S9 "remote image URLs are left as they are" \
  no_fetchable_remote_url_survives_into_the_document_at_all \
  'is still fetchable' \
  's/            \("img", "src"\) => RemoteRef \{/            ("img", "src") => return Some(Cow::Borrowed(value)),\n            ("never", "never") => RemoteRef {/'

# ⚠ The count drives 03 §276's notice. Counting occurrences rather than distinct
# URLs reports "Blocked 9 remote images" for one pixel referenced nine times.
row S10 "blocked images are counted per occurrence rather than per URL" \
  remote_images_are_rewritten_and_counted \
  'distinct URLs, not occurrences' \
  's/    let mut seen = HashSet::new\(\);/    let mut seen: Vec<\&str> = Vec::new();/;' \
  -e 's/        seen\.insert\(&tail\[\.\.end\]\);/        seen.push(\&tail[..end]);/;'

# --- layer 6: links ---------------------------------------------------------

# ⚠ A click has to reach the handler rather than the network. Leaving hrefs
# alone means the frame navigates, and layer 6 never runs.
row S11 "links are left pointing at the network" \
  links_are_rewritten_so_a_click_reaches_the_handler_rather_than_the_network \
  'example.test' \
  's/            \(_, "href"\) => LinkRef \{/            (_, "href") => return Some(Cow::Borrowed(value)),\n            ("never", "never") => LinkRef {/'

# ⚠ A sender-chosen tooltip can name a host the link does not go to.
row S12 "the sender's title attribute survives on a link" \
  a_sender_supplied_tooltip_does_not_survive \
  'it can lie' \
  's/        \.generic_attributes\(\["style", "dir", "lang", "align"\]\.into_iter\(\)\.collect\(\)\)/        .generic_attributes(["style", "title", "dir", "lang", "align"].into_iter().collect())/'

# --- layer 4 ----------------------------------------------------------------

# ⚠ `default-src none` is what makes every fetch type nobody thought about fail
# closed. Widening it to `self` is a one-word change that reads as harmless.
row S13 "the CSP no longer denies by default" \
  the_csp_denies_by_default_and_grants_no_script \
  'assertion' \
  "s/pub const CSP: &str = \"default-src 'none'; \\\\/pub const CSP: \&str = \"default-src 'self'; \\\\/"

# --- the application URL grammar --------------------------------------------

# ⚠ A handler that guesses at a malformed URL is guessing about which message's
# parts to open.
row S14 "a malformed application URL is parsed leniently" \
  a_malformed_application_url_is_refused \
  'was accepted' \
  's/    let message_id = id\.strip_prefix\(.m.\)\?\.parse\(\)\.ok\(\)\?;/    let message_id = id.trim_start_matches(char::is_alphabetic).parse().unwrap_or(0);/'

# ⚠ Hex, not percent-encoding: a percent-encoded URL nested inside another URL
# is a double-decode away from `..`.
row S15 "the payload decoder accepts odd-length hex" \
  a_malformed_application_url_is_refused \
  'was accepted' \
  's/    if !s\.len\(\)\.is_multiple_of\(2\) \{\n        return None;\n    \}//'

# --- the theme, which is a legibility fault rather than a security one -------

row S16 "the frame document ignores the theme it was given" \
  the_frame_document_takes_its_colours_from_the_apps_theme \
  'both themes produced the same document' \
  's/    let \(fg, link\) = if dark \{/    let (fg, link) = if true {/'

echo
echo "**$pass passed / $fail failed.**"
[ "$fail" -eq 0 ] || exit 1
