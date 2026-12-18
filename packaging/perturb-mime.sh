#!/usr/bin/env bash
# Perturbation harness for `lm-mime` — the header slice.
#
# Break the thing deliberately, run the check that is supposed to be watching
# it, and require that check to go RED. A check that stays green against broken
# code is not a check.
#
# WHY THIS CRATE NEEDS IT MOST. 10 §1 T1 is a sender who can send arbitrary
# MIME, so every byte here was chosen by someone hostile. Two of the failure
# modes are invisible to a normal test run:
#
#   * a display name invented from the address destroys 03 §272's security fact
#     — "was there a display name at all?" — and the list looks perfectly
#     normal afterwards;
#   * a comma split inside a quoted name silently turns one recipient into two.
#
# ⚠️ A ROW CAN GO RED BY HANGING, and this harness scores that as RED rather
# than as a timeout to investigate. `pathological_input_terminates_and_returns_
# something` exists to catch a parser that never returns, and the only way it
# can fail is by not finishing — which is exactly how perturb-store's P3 and P7
# behave. **That is not hypothetical here:** the unperturbed crate hung on
# `"=?"` repeated, because a refused encoded word left the scan at a position it
# never advanced past, and this test is what found it.
#
# ⚠️ EXIT CODE ALONE IS NOT ENOUGH for the rest. Every non-hang row requires
# `0 passed; 1 failed` — proving the crate still COMPILED and the named test RAN
# and FAILED — and a specific message.
#
# Run it INSIDE the build container, from the repo root:
#
#   docker run --rm --network host -v "$PWD:/work" -v lm-mail-cargo:/root/.cargo-reg \
#     -w /work -e CARGO_HOME=/root/.cargo-reg lm-mail/build-base:22.04 \
#     bash packaging/perturb-mime.sh
#
# It edits one file in place and restores it on exit, including on Ctrl-C.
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
#     bash packaging/harness-run.sh perturb-mime
. "$(dirname "${BASH_SOURCE[0]}")/lib/in-container.sh"
lm_require_wrapper perturb-mime
export PATH=/root/.cargo/bin:$PATH

SRC=crates/lm-mime/src/lib.rs
[ -f "$SRC" ] || { echo "FAIL: $SRC not found — run from the repo root"; exit 1; }

BAK=$(mktemp -d)
cp "$SRC" "$BAK/lib.rs"
restore() { cp "$BAK/lib.rs" "$SRC"; }
trap 'restore; rm -rf "$BAK"' EXIT

# ⚠ The consecutive-empty-row integrity check — see the header of the file it
# sources. `$(dirname "${BASH_SOURCE[0]}")` rather than a path relative to the
# cwd, so it resolves however the harness was invoked.
. "$(dirname "${BASH_SOURCE[0]}")/lib/integrity.sh"

pass=0; fail=0
TIMEOUT=90

baseline() {
  local out
  out=$(timeout $TIMEOUT cargo test -p lm-mime 2>&1)
  if [ $? -eq 124 ]; then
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

# row <id> <description> <test-filter> <expected-message|HANG> <perl-mutation>
row() {
  # ⚠ Every row, including ones that return early — this is what makes
  # "the last three rows" mean the last three rows. See lib/integrity.sh.
  integrity_row_start
  local id="$1" desc="$2" filter="$3" expect="$4" mut="$5"
  restore
  perl -0777 -i -pe "$mut" "$SRC"
  if cmp -s "$SRC" "$BAK/lib.rs"; then
    echo "| $id | $desc | \`$filter\` | **HARNESS BUG — mutation did not apply** |"
    fail=$((fail+1)); integrity_empty_row "$SRC"; return
  fi

  local out rc
  out=$(timeout $TIMEOUT cargo test -p lm-mime "$filter" 2>&1); rc=$?

  if [ "$expect" = "HANG" ]; then
    if [ $rc -eq 124 ]; then
      echo "| $id | $desc | \`$filter\` | RED ✓ (hung, as it must) |"
      pass=$((pass+1))
    else
      echo "| $id | $desc | \`$filter\` | **STILL TERMINATES ✗** |"
      fail=$((fail+1))
    fi
    return
  fi

  if [ $rc -eq 124 ]; then
    echo "| $id | $desc | \`$filter\` | **HUNG — not the failure under test ✗** |"
    fail=$((fail+1)); return
  fi

  # ⚠ A filter that matches NOTHING is a harness bug, and it used to be scored
  # as STILL GREEN — which is a failure, so it was safe, but it named the wrong
  # cause and cost a round of investigation. A typo in a test name is not a
  # control that failed to fire.
  if echo "$out" | grep -q "0 passed; 0 failed"; then
    echo "| $id | $desc | \`$filter\` | **HARNESS BUG — the filter matched no test** |"
    fail=$((fail+1)); integrity_empty_row "$SRC"; return
  fi

  local ran=0 said=0
  echo "$out" | grep -q "0 passed; 1 failed" && ran=1
  echo "$out" | grep -qF "$expect" && said=1

  if [ "$ran" = 1 ] && [ "$said" = 1 ]; then
    echo "| $id | $desc | \`$filter\` | RED ✓ |"
    pass=$((pass+1))
  elif [ "$ran" = 1 ]; then
    echo "| $id | $desc | \`$filter\` | **RED, WRONG REASON ✗** — no \"$expect\" |"
    echo "$out" | grep -A3 "panicked at" | head -6 | sed 's/^/      /'
    fail=$((fail+1))
  elif echo "$out" | grep -qE "^error(\[|:)"; then
    echo "| $id | $desc | \`$filter\` | **DID NOT COMPILE ✗** (not a control firing) |"
    echo "$out" | grep -E "^error" | head -3 | sed 's/^/      /'
    fail=$((fail+1)); integrity_empty_row "$SRC"
  else
    echo "| $id | $desc | \`$filter\` | **STILL GREEN ✗** |"
    fail=$((fail+1))
  fi
}

echo "| # | Perturbation | Check that should catch it | Result |"
echo "| --- | --- | --- | --- |"
baseline

# --- termination -----------------------------------------------------------

# ⚠ THE BUG THIS CRATE ACTUALLY SHIPPED WITH FOR AN HOUR. A refused encoded word
# left the scan at a `=?` it never advanced past. Goes red by HANGING.
row P1 "the literal scan can fail to advance" \
  pathological_input_terminates_and_returns_something \
  HANG \
  's/        let run_start = i;\n        i \+= 1;\n        while i < value\.len\(\)/        let run_start = i;\n        while i < value.len()/'

# --- limits ----------------------------------------------------------------

# ⚠ THE EVASION: fold every 70 bytes and a per-line cap is unbounded.
row P2 "the length limit is applied per line, not unfolded" \
  the_length_limit_applies_across_folds_not_per_line \
  'no length-limit quirk' \
  's/    if value\.len\(\) >= limits\.max_header_bytes \{\n        quirks\.set\(Quirks::HEADER_LENGTH_LIMIT\);\n        return;\n    \}/    if false {\n        quirks.set(Quirks::HEADER_LENGTH_LIMIT);\n        return;\n    }\n    let limits = Limits { max_header_bytes: usize::MAX, ..limits };/'

row P3 "the header count limit drops the body offset" \
  the_header_count_limit_truncates_rather_than_failing \
  'the body offset survived the limit' \
  's/            out\.quirks\.set\(Quirks::HEADER_COUNT_LIMIT\);\n            dropping = true;\n            pos = next;\n            continue;/            out.quirks.set(Quirks::HEADER_COUNT_LIMIT);\n            break;/'

# --- line structure --------------------------------------------------------

row P4 "a bare CR is ordinary data" \
  a_bare_cr_ends_a_line_rather_than_swallowing_the_block \
  'no BARE_CR quirk' \
  's/                return \(&input\[from\.\.i\], i \+ 1, Eol::Cr\);/                { i += 1; continue; }/'

row P5 "a duplicate singleton is not recorded" \
  a_duplicate_singleton_is_recorded_and_the_first_wins \
  'no DUPLICATE_SINGLETON quirk' \
  's/        if SINGLETON_HEADERS\.contains\(&lower\.as_str\(\)\) && seen_lower\.contains\(&lower\) \{/        if false {/'

# --- RFC 2047 --------------------------------------------------------------

# ⚠ `_` is a space in an encoded word and NOT in body quoted-printable. The
# classic way subjects come out with underscores in them.
row P6 "underscore is not a space in an encoded word" \
  base64_and_quoted_printable_words_decode \
  'assertion' \
  's/                out\.push\(b. .\);/                out.push(0x5fu8);/'

row P7 "same-charset words are decoded separately" \
  a_multibyte_character_split_across_two_words_is_recovered \
  'the split sequence was not rejoined' \
  "s/            if !pending\\.is_empty\\(\\) && charset\\.eq_ignore_ascii_case\\(&pending_charset\\) \\{/            if false \&\& !pending.is_empty() \&\& charset.eq_ignore_ascii_case(\&pending_charset) {/"

row P8 "whitespace between encoded words is kept" \
  whitespace_between_two_encoded_words_is_a_separator_and_is_dropped \
  'assertion' \
  's/        if only_space && last_was_word && i < value\.len\(\) \{/        if false {/'

row P9 "a word that does not decode is dropped" \
  a_word_that_does_not_decode_is_kept_verbatim_and_recorded \
  'the raw word was lost' \
  's/                out\.push_str\(&windows1252\(&value\[i\.\.end\]\)\);/                {}/'

# ⚠ Retargeted 2026-08-18. The test this row named was renamed when
# `encoding_rs` arrived and a known label stopped being mangled; the row then
# matched NO TEST, which the harness now reports as its own verdict rather than
# as a control that failed to fire.
row P10 "a label no registry knows drops its bytes" \
  a_label_no_registry_knows_falls_back_to_windows_1252 \
  'the bytes were dropped rather than mangled' \
  's/            quirks\.set\(Quirks::UNKNOWN_CHARSET\);\n            windows1252\(bytes\)\n        \}\n    \}\n\}/            quirks.set(Quirks::UNKNOWN_CHARSET);\n            String::new()\n        }\n    }\n}/'

row P11 "0x80-0x9F is read as ISO-8859-1 rather than Windows-1252" \
  windows_1252_maps_the_range_that_iso_8859_1_leaves_undefined \
  'assertion' \
  's/            0x80\.\.=0x9F => HIGH\[\(\*b - 0x80\) as usize\],/            0x80..=0x9F => char::from(*b),/'

row P12 "a stray equals in a QP word is dropped" \
  a_stray_equals_in_a_quoted_printable_word_is_data_not_a_dropped_byte \
  'assertion' \
  's/                    _ => \{\n                        out\.push\(b.=.\);\n                        i \+= 1;\n                    \}/                    _ => { i += 1; }/'

# --- addresses -------------------------------------------------------------

# ⚠ 03 §272: the address is omitted when it merely repeats the display name, so
# inventing a name from the address makes that rule silently wrong.
row P13 "a missing display name is invented from the address" \
  a_missing_display_name_is_none_and_is_not_invented_from_the_address \
  'a display name was invented' \
  's/        let \(name, q\) = display_name\(name_bytes\);\n        quirks\.0 \|= q\.0;\n        addr\.name = name;\n        return \(addr, quirks\);/        let (name, q) = display_name(name_bytes);\n        quirks.0 |= q.0;\n        addr.name = name.or_else(|| addr.addr.clone());\n        return (addr, quirks);/'

row P14 "an empty display name becomes Some(\"\")" \
  a_missing_display_name_is_none_and_is_not_invented_from_the_address \
  'a display name was invented' \
  's/    if decoded\.is_empty\(\) \{\n        \(None, quirks\)\n    \} else \{\n        \(Some\(decoded\), quirks\)\n    \}/    (Some(decoded), quirks)/'

# ⚠ Splitting on every comma silently turns one recipient into two.
row P15 "the list splits on commas inside quoted names" \
  a_comma_inside_a_quoted_name_does_not_split_the_list \
  'assertion' \
  's/if !in_quote && comment == 0 && angle == 0 => \{\n                out\.push\(std::mem::take\(&mut cur\)\);/if true => {\n                out.push(std::mem::take(\&mut cur));/'

row P16 "group members are dropped instead of flattened" \
  group_syntax_is_flattened_to_its_members_and_recorded \
  'assertion' \
  's/                if !cur\.iter\(\)\.all\(\|c\| c\.is_ascii_whitespace\(\)\) \{\n                    out\.push\(std::mem::take\(&mut cur\)\);\n                \} else \{\n                    cur\.clear\(\);\n                \}/                cur.clear();/'

row P17 "an unterminated angle bracket loses the address" \
  an_unterminated_angle_bracket_is_recovered_and_recorded \
  'assertion' \
  's/            None => \{\n                quirks\.set\(Quirks::UNTERMINATED_ADDRESS\);\n                \(&chunk\[open \+ 1\.\.\], &chunk\[\.\.open\]\)\n            \}/            None => {\n                quirks.set(Quirks::UNTERMINATED_ADDRESS);\n                (\&chunk[0..0], \&chunk[..open])\n            }/'

# --- the MIME tree ---------------------------------------------------------

# ⚠⚠ THE SMUGGLING CASE. A delimiter counts only at the START of a line
# (RFC 2046 §5.1.1). Matched anywhere, a crafted body splits itself into parts a
# loose scanner never saw.
row P18 "a boundary is matched anywhere, not just at a line start" \
  a_boundary_string_inside_a_line_does_not_split_the_message \
  'the body split itself' \
  's/        if at_line_start && input\[pos\.\.\]\.starts_with\(db\) \{/        if input[pos..].starts_with(db) {/'

row P19 "the parameter split ignores quoting" \
  a_semicolon_inside_a_quoted_parameter_does_not_split_it \
  'assertion' \
  's/            b.;. if !in_quote && comment == 0 => out\.push\(std::mem::take\(&mut cur\)\),/            _unused if true => out.push(std::mem::take(\&mut cur)),/'

row P20 "RFC 2231 pieces are joined in header order, not index order" \
  rfc2231_continuations_are_reassembled_in_index_order \
  'assertion' \
  's/        pieces\.sort_by_key\(\|\(i, _, _\)\| \*i\);//'

row P21 "the body decoder treats underscore as a space" \
  underscore_is_a_space_in_a_word_and_a_literal_in_a_body \
  'assertion' \
  's/fn quoted_printable_body\(input: &\[u8\]\) -> Vec<u8> \{/fn quoted_printable_body(input0: \&[u8]) -> Vec<u8> {\n    let input: Vec<u8> = input0.iter().map(|b| if *b == 0x5fu8 { 0x20u8 } else { *b }).collect();\n    let input = \&input[..];/'

row P22 "quoted-printable bodies are not decoded at all" \
  a_soft_line_break_in_a_quoted_printable_body_vanishes \
  'assertion' \
  's/        if input\[i\] != b... \{\n            out\.push\(input\[i\]\);/        if true {\n            out.push(input[i]);/'

# RFC 2046: the CRLF before a delimiter belongs to the delimiter, not the body.
row P23 "the line ending before a delimiter is kept in the body" \
  part_bodies_exclude_the_delimiter_and_its_line_ending \
  'assertion' \
  's/            Some\(\(next_line, _, _\)\) => trim_one_eol\(input, \*body_start, \*next_line\),/            Some((next_line, _, _)) => *next_line,/'

row P24 "the depth limit is not enforced" \
  the_depth_limit_stops_descending_and_keeps_the_part_as_a_leaf \
  'no DEPTH_LIMIT quirk' \
  's/    if depth >= limits\.max_depth \{/    if false {/'

row P25 "the part count limit is not enforced" \
  the_part_count_limit_truncates_the_tree_rather_than_failing \
  'no PART_COUNT_LIMIT quirk' \
  's/        if \*parts_left == 0 \{\n            quirks\.set\(Quirks::PART_COUNT_LIMIT\);\n            break;\n        \}\n        \*parts_left -= 1;/        if *parts_left > 0 { *parts_left -= 1; }/'

# ⚠ Per part the budget bounds nothing: 500 x 100 MB is 50 GB.
row P26 "the decoded-size budget is not spent" \
  the_decoded_size_budget_is_spent_across_the_whole_message \
  'the budget was not enforced across parts' \
  's/    \*budget -= decoded\.len\(\);/    let _ = \&budget;/'

row P27 "a multipart with no boundary loses its body" \
  a_multipart_with_no_boundary_is_kept_as_a_leaf \
  'the body was lost with the structure' \
  's/        quirks\.set\(Quirks::MISSING_BOUNDARY\);\n        return part;\n    \};/        quirks.set(Quirks::MISSING_BOUNDARY);\n        part.body = (0, 0);\n        return part;\n    };/'

row P28 "a duplicated parameter lets the last one win" \
  a_duplicated_parameter_is_recorded_and_the_first_wins \
  'no MALFORMED_PARAMETER quirk for a duplicate' \
  's/        if ct\.params\.iter\(\)\.any\(\|\(k, _\)\| \*k == name\) \{\n            \/\/ A duplicated parameter\./        if false {\n            \/\/ A duplicated parameter./'

row P29 "a base64 body with one stray byte is discarded" \
  a_base64_body_with_junk_in_it_decodes_as_far_as_it_can \
  'the whole part was discarded over one stray byte' \
  's/                base64_lossy\(raw\)/                Vec::new()/'

row P30 "an unterminated multipart throws its parts away" \
  an_unterminated_multipart_keeps_what_is_there_and_records_it \
  'the part was thrown away' \
  's/    if !closed \{\n        quirks\.set\(Quirks::UNTERMINATED_MULTIPART\);\n    \}/    if !closed {\n        quirks.set(Quirks::UNTERMINATED_MULTIPART);\n        return part;\n    }/'

# --- charset detection, 04 §4 rule 4 ---------------------------------------

row P31 "the declared charset is ignored" \
  a_declared_charset_is_used_and_named \
  'assertion' \
  's/    if let Some\(label\) = declared \{/    if let Some(label) = None::<\&str> { let _ = declared;/'

# ⚠ The chain is a FALLBACK chain. Second-guessing the sender produces a
# different order of wrongness, invisibly.
row P32 "a badly-decoding declaration falls through to detection" \
  a_declared_charset_wins_even_when_it_decodes_badly \
  'detection overrode the sender' \
  's/                if had_errors \{\n                    quirks\.set\(Quirks::CHARSET_MISDECLARED\);\n                \}/                if had_errors { quirks.set(Quirks::CHARSET_MISDECLARED); }\n                if had_errors { return decode_text(bytes, None, content_language); }/'

row P33 "an unrecognised label is read as Windows-1252 instead of detected" \
  a_label_no_registry_knows_falls_through_to_detection \
  'no CHARSET_DETECTED quirk' \
  's/            quirks\.set\(Quirks::UNKNOWN_CHARSET\);\n        \}\n    \}\n\n    \/\/ 2 and 3\./            quirks.set(Quirks::UNKNOWN_CHARSET);\n            return (DecodedText { text: windows1252(bytes), charset: "windows-1252".into(), source: CharsetSource::Fallback, had_errors: false }, quirks);\n        }\n    }\n\n    \/\/ 2 and 3./'

row P34 "the Content-Language hint is dropped" \
  a_content_language_is_used_as_a_hint_and_reported_as_one \
  'assertion' \
  's/    let hint = content_language\.and_then\(tld_hint\);/    let hint: Option<String> = { let _ = content_language; None };/'

# ⚠ 04 §4 rule 4 is explicit: NEVER a UTF-8 fallback. It turns legacy mail into
# a field of U+FFFD that cannot be undone.
row P35 "detection is replaced by a UTF-8 assumption" \
  undeclared_latin_text_does_not_become_a_field_of_replacement_characters \
  'produced U+FFFD' \
  's/    let enc = detector\.guess\(hint\.as_deref\(\)\.map\(\|s\| s\.as_bytes\(\)\), true\);/    let enc = encoding_rs::UTF_8;/'

row P36 "the language hint always takes the primary subtag" \
  the_language_hint_is_a_region_subtag_when_there_is_one \
  'assertion' \
  's/    let candidate = region\.unwrap_or\(primary\);/    let candidate = primary; let _ = region;/'

# The RFCs define the order: a body is base64 of ENCODED TEXT, not text of
# encoded base64.
row P37 "the charset is applied before the transfer-encoding" \
  part_text_undoes_the_transfer_encoding_before_the_charset \
  'assertion' \
  's/        let \(decoded, q\) = decode_text\(&raw, declared, language\.as_deref\(\)\);/        let (decoded, q) = decode_text(\&input[part.body.0..part.body.1], declared, language.as_deref());/'

row P38 "a misdeclared charset is not recorded" \
  a_declared_charset_wins_even_when_it_decodes_badly \
  'no CHARSET_MISDECLARED quirk' \
  's/                if had_errors \{\n                    quirks\.set\(Quirks::CHARSET_MISDECLARED\);\n                \}/                if false { quirks.set(Quirks::CHARSET_MISDECLARED); }/'

row P39 "encoded words go back to ignoring the charset table" \
  a_known_charset_label_is_decoded_correctly_rather_than_mangled \
  'koi8-r is a label the registry knows' \
  's/    match encoding_rs::Encoding::for_label\(c\.as_bytes\(\)\) \{/    match None::<\&\x27static encoding_rs::Encoding> {/'

# ⚠ text/plain is preferred not for taste: an HTML preview needs tag stripping,
# and tag stripping on attacker-chosen markup is a parser of its own.
row P40 "text/html is taken as the body over text/plain" \
  text_plain_is_preferred_over_text_html_even_when_html_comes_first \
  'assertion' \
  's/            \.find\(\|p\| p\.content_type\.full\(\) == "text\/plain"\)/            .find(|p| false \&\& p.content_type.full() == "text\/plain")/'

echo
echo "**$pass passed / $fail failed.**"
[ "$fail" -eq 0 ] || exit 1
