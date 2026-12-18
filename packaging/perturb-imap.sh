#!/usr/bin/env bash
# Perturbation harness for `lm-imap` — the wire slice.
#
# Break the thing deliberately, run the check that is supposed to be watching
# it, and require that check to go RED. A check that stays green against broken
# code is not a check.
#
# WHY THIS CRATE NEEDS IT. Every byte `lm-imap` reads was chosen by whoever is
# on the other end of the connection, and 10 §1 puts a mail server in the same
# tier as a sender: reachable by an attacker who needs no account here. Three of
# its failure modes are invisible to an ordinary green test run:
#
#   * a bound that has stopped bounding still passes every test whose input is
#     finite, because a `Cursor` reaches EOF on its own and rescues a reader
#     that would loop forever on a socket;
#   * a literal payload lexed as structure lets the SENDER choose where a
#     response ends, and the parse still succeeds — differently;
#   * a client that ignores a mismatched tag keeps working, and silently
#     attributes the next command's responses to this one.
#
# ⚠️ TWO ROWS GO RED BY HANGING and this harness scores a timeout as RED for
# them. `an_unterminated_line_from_an_endless_source_is_bounded` and
# `a_server_that_never_sends_a_tag_is_given_up_on` can fail in no other way — an
# assertion cannot catch a reader that never returns. That is exactly how
# `lm-mime`'s infinite loop was found, and it is the reason both tests exist in
# a form a finite fixture could not have.
#
# ⚠️ EXIT CODE ALONE IS NOT ENOUGH for the rest. Every non-hang row requires
# `0 passed; 1 failed` — proving the crate still COMPILED and the named test RAN
# and FAILED — plus a specific message. A mutation that stops the crate
# compiling is not a control firing.
#
# ⚠️ A FILTER THAT MATCHES NO TEST is its own verdict, not STILL GREEN. It is
# safe either way, but it names the wrong cause; it cost a round of
# investigation in `perturb-mime.sh` before that was fixed.
#
# Run it INSIDE the build container, from the repo root:
#
#   docker run --rm --network host -v "$PWD:/work" -w /work \
#     lm-mail/build-base:22.04 bash packaging/perturb-imap.sh
#
# ⚠️ THREE OF THE EXPECTED MESSAGES WERE WRONG ON THE FIRST RUN and the harness
# said so rather than scoring them green. In each case the right test failed for
# the right reason at a different assertion than predicted — the re-lexed
# literal dies on `unterminated quoted string`, not on the FETCH assertion that
# follows it. The expectations are the observed strings, which is the only way
# they mean anything.
#
# It edits files in place and restores them on exit, including on Ctrl-C.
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
#     bash packaging/harness-run.sh perturb-imap
. "$(dirname "${BASH_SOURCE[0]}")/lib/in-container.sh"
lm_require_wrapper perturb-imap
export PATH=/root/.cargo/bin:$PATH

CRATE=crates/lm-imap
[ -d "$CRATE/src" ] || { echo "FAIL: $CRATE not found — run from the repo root"; exit 1; }

BAK=$(mktemp -d)
cp -a "$CRATE" "$BAK/lm-imap"
# ⚠⚠ THE `touch` IS LOAD-BEARING AND ITS ABSENCE COST A RUN. `cp -a` preserves
# mtime, so a restored file is OLDER than the artefact cargo built from the
# mutated one — cargo sees nothing to rebuild and the next `cargo test` runs the
# PREVIOUS RUN'S MUTATION. It showed up as a baseline that was red on a tree
# `git status` said was clean, which reads as a flaky test rather than as a
# stale build. Verified: the artefact was newer than the source, and touching
# the tree turned 71 tests green again.
restore() {
  rm -rf "$CRATE"
  cp -a "$BAK/lm-imap" "$CRATE"
  find "$CRATE" -type f -exec touch {} +
}
trap 'restore; rm -rf "$BAK"' EXIT

# ⚠ The consecutive-empty-row integrity check — see the header of the file it
# sources. `$(dirname "${BASH_SOURCE[0]}")` rather than a path relative to the
# cwd, so it resolves however the harness was invoked.
. "$(dirname "${BASH_SOURCE[0]}")/lib/integrity.sh"

pass=0; fail=0
TIMEOUT=120

baseline() {
  local out rc
  out=$(timeout $TIMEOUT cargo test -p lm-imap 2>&1); rc=$?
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

# score <id> <desc> <filter> <expected-message|HANG> <out> <rc>
score() {
  local id="$1" desc="$2" filter="$3" expect="$4" out="$5" rc="$6"
  # ⚠⚠ HERE RATHER THAN IN `row`, because `score` is the ONE place a row's
  # verdict is decided and it has TWO callers — `row` at the usual site and a
  # direct call for P21, the corpus row. Counting in `row` would have left the
  # corpus row invisible to the streak, which is the same half-application the
  # reset design failed at. See lib/integrity.sh.
  integrity_row_start

  if [ "$expect" = "HANG" ]; then
    if [ "$rc" -eq 124 ]; then
      echo "| $id | $desc | \`$filter\` | RED ✓ (hung, as it must) |"
      pass=$((pass+1))
    else
      echo "| $id | $desc | \`$filter\` | **STILL TERMINATES ✗** |"
      fail=$((fail+1))
    fi
    return
  fi

  if [ "$rc" -eq 124 ]; then
    echo "| $id | $desc | \`$filter\` | **HUNG — not the failure under test ✗** |"
    fail=$((fail+1)); return
  fi

  # ⚠ SUMMED ACROSS TEST TARGETS, not grepped for. `lm-imap` has THREE test
  # binaries (lib, dialogues, adversarial) and `cargo test <filter>` runs the
  # filter against every one of them — so a filter naming an integration test
  # makes the lib target report `0 passed; 0 failed` quite correctly. Grepping
  # for that string scored 15 of 21 rows as "the filter matched no test" on the
  # first run, every one of them wrong. `perturb-mime.sh` cannot hit this
  # because `lm-mime` keeps all its tests in one target.
  local totals totp totf
  totals=$(echo "$out" | grep -oE "[0-9]+ passed; [0-9]+ failed" \
            | awk -F"[ ;]+" "{p+=\$1; f+=\$3} END{print p+0, f+0}")
  totp=${totals%% *}; totf=${totals##* }

  if [ "$totp" = 0 ] && [ "$totf" = 0 ]; then
    echo "| $id | $desc | \`$filter\` | **HARNESS BUG — the filter matched no test** |"
    fail=$((fail+1)); integrity_empty_row "$CRATE"; return
  fi

  local ran=0 said=0
  # Exactly one test ran, and it failed.
  [ "$totp" = 0 ] && [ "$totf" = 1 ] && ran=1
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
    fail=$((fail+1)); integrity_empty_row "$CRATE"
  else
    echo "| $id | $desc | \`$filter\` | **STILL GREEN ✗** |"
    fail=$((fail+1))
  fi
}

# row <id> <desc> <file> <filter> <expected|HANG> <perl-mutation>
row() {
  local id="$1" desc="$2" file="$3" filter="$4" expect="$5" mut="$6"
  restore
  local target="$CRATE/$file"
  perl -0777 -i -pe "$mut" "$target"
  if cmp -s "$target" "$BAK/lm-imap/$file"; then
    echo "| $id | $desc | \`$filter\` | **HARNESS BUG — mutation did not apply** |"
    # ⚠⚠ `integrity_row_start` lives in `score`, and this branch returns BEFORE
    # reaching it — so the row must be counted HERE or a run where every
    # mutation fails to apply would never advance the row number and the
    # streak would never look consecutive. The one place in this estate where
    # the counter and the report are not adjacent; see lib/integrity.sh.
    integrity_row_start
    fail=$((fail+1)); integrity_empty_row "$CRATE"; return
  fi
  local out rc
  out=$(timeout $TIMEOUT cargo test -p lm-imap "$filter" 2>&1); rc=$?
  score "$id" "$desc" "$filter" "$expect" "$out" "$rc"
}

echo "| # | Perturbation | Check that should catch it | Result |"
echo "| --- | --- | --- | --- |"
baseline

# --- the bounds ------------------------------------------------------------

# ⚠ Both checks have to go. Leaving `read_literal`'s in place keeps the literal
# refused with the SAME error, so removing one of the two is correctly a no-op
# — defence in depth working, not a control failing to fire.
row P1 "an oversized literal is read rather than refused" src/reader.rs \
  an_oversized_literal_is_refused_on_the_declared_length \
  'expected LiteralTooLong' \
  's/            if n > self\.limits\.max_literal \{\n                return Err\(Error::LiteralTooLong \{\n                    declared: n,\n                    limit: self\.limits\.max_literal,\n                \}\);\n            \}\n// or die; s/        if n > self\.limits\.max_literal \{\n            return Err\(Error::LiteralTooLong \{\n                declared: n,\n                limit: self\.limits\.max_literal,\n            \}\);\n        \}\n// or die'

# ⚠ `{99999999999999999999999}` becoming a small number is the route from an
# absurd declaration to a short read accepted as a complete one.
row P2 "a literal length wraps instead of refusing" src/reader.rs \
  literal_length_recognises_only_a_trailing_brace_group \
  'assertion' \
  's/        n = n\n            \.checked_mul\(10\)\n            \.and_then\(\|v\| v\.checked_add\(\(d - b.0.\) as u64\)\)\n            \.ok_or\(Error::BadLiteral\)\?;/        n = n.wrapping_mul(10).wrapping_add((d - b\x270\x27) as u64);/'

# ⚠ Every literal here is individually legal. Only the SUM is the attack.
# ⚠ BOTH sum checks have to go, for the same reason as P1: the per-line check at
# the top of the loop catches it one iteration later, so removing one of the two
# is correctly a no-op.
row P3 "the sum of literals on one line is unbounded" src/reader.rs \
  many_small_literals_on_one_line_hit_the_response_bound \
  'expected ResponseTooLong' \
  's/            if total\.saturating_add\(n\) > self\.limits\.max_response \{\n                return Err\(Error::ResponseTooLong \{\n                    total: total\.saturating_add\(n\),\n                    limit: self\.limits\.max_response,\n                \}\);\n            \}\n// or die; s/            if total > self\.limits\.max_response \{\n                return Err\(Error::ResponseTooLong \{\n                    total,\n                    limit: self\.limits\.max_response,\n                \}\);\n            \}\n// or die'

# ⚠ GOES RED BY HANGING. The pre-fill check is the only thing that stops a
# source which never sends a terminator; the post-find check never runs because
# no `\n` is ever found. A finite Cursor hides this completely.
row P4 "the line bound is only checked once a terminator is found" src/reader.rs \
  an_unterminated_line_from_an_endless_source_is_bounded \
  HANG \
  's/            if searched > self\.limits\.max_line \{\n                return Err\(Error::LineTooLong \{\n                    limit: self\.limits\.max_line,\n                \}\);\n            \}\n//'

row P5 "nesting depth is unbounded" src/parse.rs \
  nesting_is_bounded \
  'assertion' \
  's/                    if self\.depth > self\.limits\.max_depth \{/                    if false \&\& self.depth > self.limits.max_depth {/'

row P6 "the token count is unbounded" src/parse.rs \
  a_token_flood_is_bounded \
  'assertion' \
  's/        if self\.emitted > self\.limits\.max_tokens \{/        if false \&\& self.emitted > self.limits.max_tokens {/'

# --- literals are data, not structure --------------------------------------

# ⚠ THE PROPERTY THIS CRATE EXISTS TO KEEP. A message body will contain `)` and
# `"`. If those are lexed, the sender chooses where the response ends and
# therefore what the next response appears to be.
row P7 "a literal payload is re-lexed as line text" src/reader.rs \
  literal_payload_is_never_re_lexed \
  'unterminated quoted string' \
  's/            pieces\.push\(Piece::Literal\(payload\)\);/            pieces.push(Piece::Text(payload));/'

# ⚠ THE FORM THE RECORDING CONTAINED AND A MOCK WOULD NOT: a literal followed by
# more of the same response line. Returning early drops the second section and
# the parse still succeeds.
row P8 "a literal ends the response line" src/reader.rs \
  a_literal_can_be_followed_by_more_of_the_same_response \
  'unterminated FETCH data list' \
  's/            total = total\.saturating_add\(payload\.len\(\) as u64\);\n            pieces\.push\(Piece::Literal\(payload\)\);/            total = total.saturating_add(payload.len() as u64);\n            pieces.push(Piece::Literal(payload));\n            return Ok(Line { pieces });/'

# --- the two grammars ------------------------------------------------------

# ⚠ `[BADCHARSET ([UTF-8])]` nests. Scanning to the first `]` cuts the code in
# half and leaves `)]` as the human-readable message.
row P9 "a bracketed response code is scanned to the first bracket" src/parse.rs \
  a_bracketed_code_may_itself_nest \
  'assertion' \
  's/            b.\]. => \{\n                d -= 1;\n                if d == 0 \{\n                    end = Some\(i\);\n                    break;\n                \}\n            \}/            b\x27]\x27 => {\n                end = Some(i);\n                break;\n            }/'

row P10 "NIL and the string \"NIL\" become the same value" src/parse.rs \
  nil_is_not_the_string_nil \
  'assertion' \
  's/            Token::Atom\(a\) if a\.eq_ignore_ascii_case\("NIL"\) => SExp::Nil,/            Token::Atom(a) if false \&\& a.eq_ignore_ascii_case("NIL") => SExp::Nil,/'

# ⚠ `BODY[HEADER.FIELDS (FROM SUBJECT)]` is ONE item name. Breaking the atom at
# `[` splits the section specifier off and the item becomes a bare `BODY`.
# ⚠ The first draft of this row broke the atom at `[` entirely, which made
# `scan_atom` return an empty string WITHOUT ADVANCING — an infinite loop that
# the token bound turned into `TooManyTokens` before the assertion could fire.
# Red, and for the wrong reason. This mutation ends the bracketed section at the
# first space instead, which is the mistake a hand-written scanner makes.
row P11 "a section specifier ends at the first space" src/parse.rs \
  a_section_specifier_keeps_its_internal_parentheses \
  'assertion' \
  's/                            b.\\r. \| b.\\n. => break,\n                            _ => \{\}/                            b\x27\\r\x27 | b\x27\\n\x27 | b\x27 \x27 => break,\n                            _ => {}/'

# ⚠ Request `<0.12>`, response `<0>`. Measured against a real Dovecot; echoing
# the request back is the natural thing to write by hand.
row P12 "the partial-fetch origin is discarded" src/parse.rs \
  a_partial_fetch_echoes_the_origin_only \
  'no partial fetch in the dialogue' \
  's/    let origin = after_open\n        \.get\(close \+ 1\.\.\)/    let origin = None::<\&str>\n        .and_then(|_: \&str| after_open.get(close + 1..))/'

# ⚠ Dovecot sends MODSEQ before FLAGS on one message and after it on another,
# in one session. Anything positional reads the modseq as flags.
row P13 "FETCH item names are not matched" src/parse.rs \
  fetch_items_are_matched_by_name_not_position \
  'expected FETCHes carrying both FLAGS and MODSEQ' \
  's/        "MODSEQ" => \{/        "MODSEQ" if false => {/'

row P14 "the VANISHED EARLIER marker stays in the uid set" src/parse.rs \
  vanished_separates_the_earlier_marker_from_the_uid_set \
  'assertion' \
  's/            let \(earlier, uids\) = match t\.strip_prefix\(b"\(EARLIER\)"\.as_slice\(\)\) \{\n                Some\(r\) => \(true, lossy\(trim\(r\)\)\),\n                None => \(false, lossy\(t\)\),\n            \};/            let (earlier, uids) = (t.starts_with(b"(EARLIER)"), lossy(t));/'

# ⚠ 04 §2.2 lists extensions this slice does not implement. Refusing an unknown
# untagged response turns "the server supports NOTIFY" into "the connection
# dropped".
row P15 "an unknown untagged response is an error" src/parse.rs \
  an_unknown_untagged_response_is_kept_not_refused \
  'completes' \
  's/        _ => Ok\(Untagged::Other \{\n            name: word,\n            rest: lossy\(trim\(rest\)\),\n        \}\),/        _ => Err(Error::Malformed("unknown untagged response")),/'

# --- the command loop ------------------------------------------------------

# ⚠ GOES RED BY HANGING. Nothing in the grammar separates a busy mailbox from a
# peer that will never send our tag — unsolicited untagged responses are legal
# at nearly any point. A count is the only defence there is.
row P16 "a chattering server is never given up on" src/client.rs \
  a_server_that_never_sends_a_tag_is_given_up_on \
  HANG \
  's/                Response::Untagged\(u\) => \{\n                    if untagged\.len\(\) >= self\.limits\.max_untagged \{\n                        return Err\(Error::TooManyUntagged \{\n                            limit: self\.limits\.max_untagged,\n                        \}\);\n                    \}\n                    untagged\.push\(u\);\n                \}/                Response::Untagged(u) => {\n                    untagged.push(u);\n                }/'

# ⚠ A server answering a tag we never sent has desynchronised the stream.
# Continuing attributes the NEXT command\x27s responses to this one, and local
# state stops matching the mailbox with nothing reporting it.
# ⚠⚠ THIS ROW SILENTLY MOVED ONTO A DUPLICATE ON 2026-08-20 and scored STILL
# GREEN. `AUTHENTICATE` was first written with its own copy of the tag check,
# EARLIER in the file — and a first-occurrence `s///` follows the file, not the
# intent. The duplicate is gone (both paths share `collect_with`), which is the
# right fix; the wrong one would have been a longer pattern here.
row P17 "a mismatched tag is accepted as our completion" src/client.rs \
  a_tag_we_never_sent_ends_the_connection \
  'expected UnexpectedTag' \
  's/                    if got != tag\.0 \{/                    if false \&\& got != tag.0 {/'

# ⚠ RE-ANCHORED 2026-08-20. The branch became a `match` on the SASL challenge
# handler when `AUTHENTICATE` landed, and this row scored "mutation did not
# apply" — the `cmp` guard reporting a re-anchored pattern rather than a green
# that would have looked like a control that did not fire.
row P18 "an unsolicited continuation is read past" src/client.rs \
  an_unsolicited_continuation_is_refused \
  'assertion' \
  's/                    None => return Err\(Error::Malformed\("unsolicited continuation request"\)\),/                    None => {},/'

# ⚠⚠ THE ANCHOR MOVED 2026-08-29 when `Error::Bye` gained its `code` field —
# `farewell` now remembers the BYE's `[BRACKETED]` code as well as its text, so
# the old two-field literal stopped matching and this row reported **HARNESS BUG
# — mutation did not apply**. Caught by the `cmp -s` guard rather than by perl,
# because this row had no `or die`; one has been added, since the two rows in
# `perturb-sync.sh` that DID have it said so louder and sooner.
row P19 "BYE is reported as a bare disconnect" src/client.rs \
  bye_mid_command_is_reported_as_bye_not_as_a_bare_disconnect \
  'expected Bye' \
  's/                return Err\(match self\.farewell\.take\(\) \{\n                    Some\(\(text, code\)\) => Error::Bye \{ text, code \},\n                    None => Error::Eof,\n                \}\)/                return Err(Error::Eof)/ or die'

# ⚠ Why the literal synchronises even against a LITERAL+ server: the payload
# must not go out before the server has had its chance to refuse.
row P20 "the literal payload is sent before the continuation" src/client.rs \
  a_synchronising_literal_refused_before_the_payload_does_not_send_it \
  'the payload was sent despite the refusal' \
  's/                self\.await_continuation\(\)\?;\n                self\.writer\.write_all\(payload\)\?;/                self.writer.write_all(payload)?;\n                self.await_continuation()?;/'


# --- BODYSTRUCTURE and the fetch planner (04 §2.4) --------------------------

# ⚠ Section paths are POSITIONAL and appear nowhere in the response. Getting
# one wrong fetches a real part of the same message, so nothing errors and the
# user sees the wrong body.
row P22 "a nested multipart numbers its children from one" src/bodystructure.rs \
  nested_multiparts_number_from_their_parent \
  'assertion' \
  's/        let child_prefix = if root \{\n            String::new\(\)\n        \} else \{\n            format!\("\{prefix\}\."\)\n        \};/        let child_prefix = String::new();/'

row P23 "a single-part message has no section path" src/bodystructure.rs \
  a_single_part_message_is_section_one \
  'assertion' \
  's/            \/\/ ⚠ A non-multipart top level is ONE part and its section is `1`\.\n            "1"\.to_string\(\)/            String::new()/'

# ⚠ RFC 3501 puts `lines` after `size` for text\/* and an envelope plus `lines`
# for message\/rfc822, so a positional read finds the disposition for one media
# type and misses it for the other.
row P24 "the disposition is read at a fixed offset" src/bodystructure.rs \
  a_disposition_is_found_rather_than_indexed \
  'assertion' \
  's/    let \(disposition, filename\) = find_disposition\(&f\[7\.min\(f\.len\(\)\)\.\.\]\);/    let (disposition, filename) = find_disposition(\&f[9.min(f.len())..10.min(f.len())]);/'

row P25 "the planner inlines every part, attachments included" src/bodystructure.rs \
  a_large_message_fetches_text_and_names_what_it_skipped \
  'assertion' \
  's/        let inline_type = leaf\.media_type == "text";/        let inline_type = true;/'

# ⚠⚠ 04 §2.4: read state is set by explicit user action or by a rule, NEVER as
# a side effect of syncing. One `BODY[` marks mail read as it arrives and
# nothing reports it.
row P26 "the planner stops peeking" src/bodystructure.rs \
  every_fetch_the_planner_asks_for_is_peeked \
  'unpeeked' \
  's/            return "BODY\.PEEK\[\]"\.to_string\(\);/            return "BODY[]".to_string();/'

# --- the sync algorithm (04 §2.3) -------------------------------------------

# ⚠⚠ THE ONLY SILENT FAILURE IN THE CRATE. Every other fault here is a parse
# error or an I/O error; a missed UIDVALIDITY change is a correct server, a
# well-formed response, and every stored UID quietly naming a different message.
# ⚠ Pointed at the unit test, not at the replay. Under this mutation the replay
# takes the incremental branch, sends `UID SEARCH UID 1:*` where the recording
# has `UID SEARCH ALL`, and dies of `Eof` — red for a true reason, but one that
# says nothing about UIDVALIDITY.
row P27 "a UIDVALIDITY change is not treated as a reset" src/sync.rs \
  a_uidvalidity_change_is_a_reset_and_an_unchanged_one_is_not \
  'a changed UIDVALIDITY IS a reset' \
  's/        out\.reset = match prior \{\n            None => true,\n            Some\(p\) => p\.uidvalidity != out\.uidvalidity,\n        \};/        out.reset = false;/'

# ⚠ `* VANISHED (EARLIER) 1:4294967295` is four bytes and 16 GB of u32.
row P28 "a uid set is expanded however wide it is" src/sync.rs \
  a_wide_range_is_never_expanded \
  'expand must REFUSE' \
  's/            if out\.len\(\)\.saturating_add\(count\) > limit \{\n                return None;\n            \}/            if false { return None; }/'

row P29 "an open-ended range starts at zero" src/sync.rs \
  a_star_range_is_open_ended_rather_than_zero \
  'contains(u32::MAX)' \
  's/                    let hi: u32 = if b\.trim\(\) == "\*" \{\n                        u32::MAX\n                    \} else \{/                    let hi: u32 = if b.trim() == "*" {\n                        0\n                    } else {/'

# ⚠ Mailbox names come from the SERVER. A name containing `"` that is not
# escaped ends the string early and turns the rest into command syntax.
row P30 "a mailbox name is not escaped into its quotes" src/sync.rs \
  a_mailbox_name_cannot_break_out_of_its_quotes \
  'assertion' \
  's/if c == .{3} \|\| c == .{4} \{/if false {/'

# --- replay (12 §3.1) -------------------------------------------------------

# ⚠ THE CONTROL ON THE CONTROL. Without the unconsumed check, a client that
# logs in and gives up replays "with no divergence" against a fixture holding a
# whole sync — the vacuous pass the whole mechanism exists to prevent.
row P31 "unconsumed server bytes are not a divergence" src/transcript.rs \
  a_client_that_stops_early_does_not_replay_successfully \
  'stopping early should be a divergence' \
  's/        if remaining > 0 \{\n            return Some\(Divergence::Unconsumed \{ remaining \}\);\n        \}/        if false { return Some(Divergence::Unconsumed { remaining }); }/'

row P32 "the replay does not compare command bytes" src/transcript.rs \
  a_changed_command_is_caught \
  'the divergence should be AT the changed command' \
  's/        if s\.runs\[s\.at\]\.bytes\[off\.\.off \+ n\] != buf\[\.\.n\] \{/        if false {/'

# --- the corpus ------------------------------------------------------------
#
# ⚠ Not a source mutation. A replay suite over an EMPTY directory passes every
# test in it — the loops simply have nothing to iterate. This is the row that
# proves the guard against that is real.
corpus_row() {
  restore
  rm -rf "$CRATE/tests/dialogues/dovecot"
  mkdir -p "$CRATE/tests/dialogues/dovecot"
  local out rc
  out=$(timeout $TIMEOUT cargo test -p lm-imap the_corpus_is_present 2>&1); rc=$?
  score P21 "the recorded corpus is deleted" the_corpus_is_present \
    'expected 11 recorded dialogues' "$out" "$rc"
}
corpus_row

# --- modified UTF-7 (RFC 3501 §5.1.3) --------------------------------------

# ⚠⚠ THE DIFFERENCE FROM STANDARD UTF-7, and it is invisible on most names. A
# decoder using the standard Base64 alphabet gets `Ren&AOk-` exactly right and
# fails only on names whose bits land in the 63rd slot — so it looks correct
# until someone has a Japanese folder.
row U1 "the standard Base64 alphabet is used instead of the modified one" src/mutf7.rs \
  the_sixty_third_symbol_is_a_comma_and_a_slash_is_refused \
  'the alphabets have been conflated' \
  "s/        b',' => 63,/        b'\/' => 63,/"

# ⚠⚠ A lone surrogate replaced rather than refused puts U+FFFD in a mailbox
# PATH — not a display glitch, a path that will never match on the wire.
row U2 "a lone LOW surrogate is replaced with U+FFFD instead of refused" src/mutf7.rs \
  an_unpaired_low_surrogate_is_refused_rather_than_replaced \
  'a low surrogate with nothing before it' \
  's/            \(None, 0xDC00\.\.=0xDFFF\) => return Err\(Mutf7Error::LoneSurrogate\(unit\)\),/            (None, 0xDC00..=0xDFFF) => out.push(char::REPLACEMENT_CHARACTER),/'

# ⚠⚠ THE SECOND UNPAIRED-SURROGATE ARM. U2 above scored STILL GREEN on its first
# run because ONE test was covering two rules in two match arms — neutralising
# this one changed nothing any test could see. The harness found the gap in the
# tests, not in the code.
row U3 "an unpaired HIGH surrogate is replaced with U+FFFD instead of refused" src/mutf7.rs \
  an_unpaired_high_surrogate_is_refused_rather_than_replaced \
  'expected a refusal' \
  's/            \(Some\(h\), _\) => return Err\(Mutf7Error::LoneSurrogate\(h\)\),/            (Some(_h), _) => out.push(char::REPLACEMENT_CHARACTER),/'

# --- FR-2.2's tiers: where a pass learns what CHANGED ----------------------
#
# ⚠⚠ THE FAILURE MODE HERE IS AN EMPTY COLLECTION, WHICH IS ALSO WHAT SUCCESS
# LOOKS LIKE. Every one of these mutations leaves the pass succeeding, the mail
# arriving and `vanished`/`flag_changes` empty — which is indistinguishable
# from a mailbox in which nothing changed. That is why the tier is a VALUE and
# not an assumption, and why these rows exist.

# ⚠⚠ ENABLED, NOT ADVERTISED. `select` carries QRESYNC parameters only when
# QRESYNC was ENABLEd; RFC 7162 lets a server advertise it and decline. A tier
# chosen from the capability list claims a fast path the very next command does
# not take — the pass then succeeds, VANISHED never arrives, and the mailbox
# drifts with nothing anywhere saying so.
row F1 "the QRESYNC tier is chosen from the capability list instead of ENABLE" src/sync.rs \
  qresync_advertised_but_not_enabled_falls_to_the_condstore_tier \
  'assertion' \
  's/        let qresync = self\n            \.enabled\n            \.iter\(\)\n            \.any\(\|e\| e\.eq_ignore_ascii_case\("QRESYNC"\)\);/        let qresync = self.caps.has("QRESYNC");/'

# ⚠⚠ CONDSTORE GIVES FLAGS AND SAYS NOTHING ABOUT DELETIONS. Deriving one tier
# from the other makes a CONDSTORE-only server look as though it had reported
# "nothing was expunged" on every pass, forever.
row F2 "the VANISHED tier is derived from the flag tier" src/sync.rs \
  qresync_advertised_but_not_enabled_falls_to_the_condstore_tier \
  'only QRESYNC reports VANISHED' \
  's/            vanished_source: if qresync \{\n                VanishedSource::Qresync\n            \} else \{\n                VanishedSource::UidScanDeferred\n            \},/            vanished_source: match flag_source {\n                FlagSource::Unavailable => VanishedSource::UidScanDeferred,\n                _ => VanishedSource::Qresync,\n            },/'

# ⚠ CONDSTORE needs a modseq to change SINCE. Without the guard every poll
# sends CHANGEDSINCE 1, which refetches every flag in the mailbox each time.
row F3 "the CONDSTORE tier is taken without a stored modseq" src/sync.rs \
  condstore_without_a_stored_modseq_is_not_a_tier \
  'assertion' \
  's/        \} else if self\.caps\.has\("CONDSTORE"\) && prior\.and_then\(\|p\| p\.highest_modseq\)\.is_some\(\) \{/        } else if self.caps.has("CONDSTORE") {/'

# ⚠⚠ A FETCH carrying FLAGS with NO UID names a SEQUENCE NUMBER, which is a
# different message the moment anything before it is expunged. Keeping it lets
# a store-side caller mark an arbitrary neighbour read.
row F4 "a flag update with no UID survives into the pass" src/sync.rs \
  a_flag_update_with_no_uid_is_dropped_before_a_caller_sees_it \
  'the applicable one keeps one' \
  's/        flag_changes\.retain\(\|f\| f\.uid\.is_some\(\)\);/        flag_changes.retain(|_f| true);/'

# ⚠ A first sync is not "no extensions". Reporting Unavailable here tells a
# caller the mailbox is drifting on the one pass where it cannot be.
row F5 "a reset reports Unavailable instead of FirstSync" src/sync.rs \
  a_reset_reports_first_sync_rather_than_unavailable \
  'assertion' \
  's/        if select\.reset \{\n            return Reconcile \{\n                flag_source: FlagSource::FirstSync,\n                vanished_source: VanishedSource::FirstSync,\n            \};\n        \}/        if select.reset \&\& false {\n            return Reconcile {\n                flag_source: FlagSource::FirstSync,\n                vanished_source: VanishedSource::FirstSync,\n            };\n        }/'

# --- 04 §2.3's fallback deletion check ------------------------------------
#
# ⚠⚠ THIS IS THE MOST DESTRUCTIVE CODE IN THE CRATE. Its output is "every UID we
# hold that the server did not list", and it is applied by UNFILING those
# messages. A SEARCH response that was truncated, misparsed or answered for the
# wrong mailbox produces a SHORT list, which turns straight into "unfile most of
# the mailbox" — with no error, and nothing re-fetches afterwards because the
# UIDs are below UIDNEXT. Every row here is about that.

# ⚠⚠ THE GUARD ITSELF. Without it a one-line SEARCH response empties a mailbox.
row G1 "the scan result is trusted without checking it against EXISTS" src/sync.rs \
  a_short_scan_result_is_refused_rather_than_treated_as_deletions \
  'a short SEARCH must unfile nothing' \
  's/        if \(all\.len\(\) as u64\) < exists as u64 \{\n            return Ok\(None\);\n        \}/        if false {\n            return Ok(None);\n        }/'

# ⚠ The guard is ONE-SIDED on purpose: mail can arrive between SELECT and
# SEARCH, so more UIDs than EXISTS is ordinary. A two-sided check refuses every
# scan on a busy mailbox and the deletions silently stop propagating.
row G2 "the EXISTS guard is made two-sided and refuses ordinary arrivals" src/sync.rs \
  a_scan_that_finds_more_than_exists_is_ordinary_not_a_refusal \
  'more UIDs than EXISTS is ordinary' \
  's/        if \(all\.len\(\) as u64\) < exists as u64 \{/        if (all.len() as u64) != exists as u64 {/'

# ⚠⚠ THE DIRECTION OF THE DIFF. Inverted, it reports every UID the SERVER has
# that we do not — which is new mail — and unfiles nothing while looking busy.
row G3 "the scan diff is taken the wrong way round" src/sync.rs \
  a_uid_scan_finds_what_vanished_without_qresync \
  'UID 2 is the one the server lost' \
  's/        let gone: Vec<u32> = mine\.into_iter\(\)\.filter\(\|u\| !present\.contains\(u\)\)\.collect\(\);/        let mineset: std::collections::BTreeSet<u32> = mine.into_iter().collect();\n        let gone: Vec<u32> = present.iter().copied().filter(|u| !mineset.contains(u)).collect();/'

# ⚠ The known set has to drop what the scan found, or this struct and the store
# disagree about the same mailbox on every later pass.
row G4 "the known set keeps a UID the scan found had vanished" src/sync.rs \
  a_uid_scan_finds_what_vanished_without_qresync \
  'the known set must drop a scanned-away UID' \
  's/            all\.retain\(\|u\| !vanished\.contains\(\*u\)\);/            all.retain(|u| !select.vanished.contains(*u));/'

# ⚠⚠ "NOBODY LOOKED" IS NOT "WE CANNOT TELL". Collapsing them lets the caller
# stamp a fifteen-minute rate limit against a scan that never ran, or against
# one whose answer was refused — either way switching off the only thing that
# could notice.
row G5 "declining the scan is reported as Unavailable rather than deferred" src/sync.rs \
  declining_the_scan_is_reported_as_deferred_not_as_unavailable \
  'declining must read as nobody looked' \
  's/                VanishedSource::UidScanDeferred\n            \},/                VanishedSource::Unavailable\n            },/'

# --- FR-1.4's AUTHENTICATE XOAUTH2 ----------------------------------------
#
# ⚠⚠ WITHOUT THIS MECHANISM GMAIL AND OUTLOOK.COM CANNOT BE USED AT ALL, and
# every failure mode below produces a plausible-looking "authentication failed"
# against a provider that COUNTS failed authentications. There is no local
# symptom to notice.

# ⚠⚠ THREE ROWS (X1, X2, X3) LIVED HERE AND MOVED TO `perturb-sasl` ON
# 2026-09-03, WITH THE CODE THEY PERTURBED. `crates/lm-imap/src/sasl.rs` became
# `lm-sasl` so that `lm-smtp` could use the same base64 and XOAUTH2 encoders
# without an SMTP crate depending on the IMAP one.
#
# ❗ THEY WERE NOT NOTICED UNTIL THIS HARNESS RAN. The extraction compiled, every
# unit test passed, and these three rows went on pointing at a file that no
# longer existed — `Can't open crates/lm-imap/src/sasl.rs`, three times.
# ✅ What caught it was this harness's OWN integrity guard, not a person:
# "REFUSING: 3 consecutive rows produced no result … Rows already printed above
# are unreliable; do not read the summary." A harness that had simply scored
# those rows as failures, or skipped them, would have said nothing useful.
#
# ⚠ The coverage did not disappear — `perturb-sasl` A2, A3 and A4 are these
# three, against the file in its new home. What disappeared was this file's
# claim to cover them, which is the honest thing to remove.

# ⚠⚠ THE FAILURE PATH. A rejected token is reported by a CONTINUATION, and the
# server will not emit the tagged NO until the client sends one more line. A
# client that stops there leaves the connection desynchronised: the NO is read
# as the answer to whatever command runs next, and every response after that is
# attributed to the wrong one — silently.
row X4 "a rejected token abandons the exchange instead of finishing it" src/sync.rs \
  a_rejected_token_is_answered_with_an_empty_line_and_read_to_its_no \
  'the challenge must be answered with an EMPTY line' \
  's/            if sent \{\n                \/\/ The empty response that completes a FAILED exchange\.\n                Vec::new\(\)/            if sent {\n                b"*".to_vec()/'

# ⚠ A server without SASL-IR is not hypothetical. Sending the initial response
# on the command line regardless makes the credential arrive as an unsolicited
# argument the server never asked for.
row X5 "SASL-IR is used whether or not the server advertises it" src/sync.rs \
  xoauth2_without_sasl_ir_answers_the_first_challenge_with_the_credential \
  'the command must carry no initial response' \
  's/        let has_ir = self\.caps\.has\("SASL-IR"\);/        let has_ir = true;/'

# --- the write senders (slice 2b, 2026-09-04) ------------------------------
#
# ⚠⚠ ADDED THE DAY THE CRATE GAINED THEM. The design doc asks for exactly this:
# "a new harness needs to exist the day the crate changes: `perturb-imap`
# already covers `lm-imap`, so the perturbation rows extend rather than a new
# crate appearing uncovered."

# ❗❗ THE ROW THAT MATTERS MOST IN THIS SLICE. Plain EXPUNGE removes EVERY
# \Deleted message in the mailbox, including ones another client marked and has
# not expunged. Removing the gate does not degrade the operation — it replaces a
# targeted delete with a destructive one, on somebody else's mail.
row W1 "the UIDPLUS gate on a targeted expunge is removed" src/sync.rs \
  uid_expunge_without_uidplus_refuses_and_sends_nothing \
  'got Eof' \
  's/        if !self\.caps\.has\("UIDPLUS"\) \{\n            return Err\(Error::Unsupported \{\n                capability: "UIDPLUS",\n                operation: "expunging specific messages",\n            \}\);\n        \}\n//'

# ⚠ The check is BEFORE the copy on purpose: a server that cannot finish the
# sequence must not leave a duplicate behind on its way to failing.
row W2 "a move checks its capabilities only after copying" src/sync.rs \
  a_move_with_neither_capability_refuses_before_it_copies_anything \
  'got Eof' \
  's/        if !self\.caps\.has\("UIDPLUS"\) \{\n            return Err\(Error::Unsupported \{\n                capability: "MOVE or UIDPLUS",\n                operation: "moving specific messages",\n            \}\);\n        \}\n//'

# ⚠⚠ This was a LIVE defect on the read path until 2026-09-04 — SELECT quoted
# the name and did nothing else. Invisible on INBOX, because the two encodings
# agree on pure ASCII.
row W3 "a mailbox name is quoted but not encoded" src/sync.rs \
  select_sends_a_non_ascii_mailbox_as_modified_utf7_not_raw_utf8 \
  'must be modified UTF-7 on the wire' \
  's/        quote\(&crate::mutf7::encode\(name\)\)/        quote(name)/'

# ❗ Standard Base64's alphabet, which this module's header calls "the whole bug
# surface". ⚠⚠ MEASURED: the round-trip test stays GREEN under this mutation —
# only names using index 63 are affected, "and only those" — so this row is the
# only thing in the estate that catches it.
row W4 "the modified Base64 alphabet uses '/' like standard Base64" src/mutf7.rs \
  the_alphabet_uses_a_comma_and_never_a_slash \
  'index 63 must emit a comma' \
  's/        _ => \x27,\x27,/        _ => \x27\/\x27,/'

# ⚠ `.SILENT` suppresses the untagged FETCH carrying the RESULTING flags — the
# only way to see what a message ended up with when another client changed it
# in the same window.
row W5 "a flag store asks the server to stay silent about the result" src/sync.rs \
  uid_store_sends_a_coalesced_set_and_keeps_the_flag_echo \
  'FLAGS.SILENT' \
  's/            StoreMode::Add => "\+FLAGS",/            StoreMode::Add => "+FLAGS.SILENT",/'

# ⚠ `UID STORE  +FLAGS ()` with an empty set is a syntax error. A queue that
# coalesced its way down to nothing must not provoke one.
row W6 "an empty UID set still sends a command" src/sync.rs \
  an_empty_uid_set_sends_no_command_at_all \
  'store: Eof' \
  's/        if uids\.is_empty\(\) \{\n            return Ok\(UidSet::default\(\)\);\n        \}\n        let set = UidSet::from_uids\(uids\)\.to_imap\(\);\n/        let set = UidSet::from_uids(uids).to_imap();\n/ or die'

# ⚠ Without the \Deleted marking the fallback expunges nothing, so the message
# is COPIED and never removed — a silent duplicate rather than a move.
row W7 "the move fallback copies and expunges without marking Deleted" src/sync.rs \
  the_move_fallback_is_copy_then_delete_then_expunge_in_that_order \
  'a store' \
  's/        self\.uid_store_flags\(uids, &\[.*?\], StoreMode::Add, None\)\?;\n//'

# --- the conditional store, RFC 7162 §3.1.3 ---------------------------------
#
# ⚠⚠ WITHOUT `UNCHANGEDSINCE` EVERY FLAG WRITE IS LAST-WRITER-WINS. Two clients
# touching one message means whichever spoke second silently discards the other,
# and neither is told. 04 §8 deferred this at slice 2b design time; it was built
# 2026-09-09 and these rows are what stop it being quietly undone.

# ⚠ The modifier itself. Dropping it leaves a store that always succeeds, which
# is exactly the behaviour this replaced and looks identical in every log.
row W8 "the UNCHANGEDSINCE modifier is never emitted" src/sync.rs \
  a_conditional_store_carries_unchangedsince_when_the_server_can_take_it \
  'sent' \
  's/            Some\(m\) if self\.caps\.has\("CONDSTORE"\) => format!\(" \(UNCHANGEDSINCE \{m\}\)"\),/            Some(_m) if self.caps.has("CONDSTORE") => String::new(),/ or die'

# ❗❗ THE COMPATIBILITY GUARD. `UNCHANGEDSINCE` against a server that never
# advertised CONDSTORE is a SYNTAX ERROR, so sending it unconditionally does not
# make writes safer — it stops them working at all against everything older.
row W9 "the modifier is sent even without the capability" src/sync.rs \
  a_server_without_condstore_gets_no_modifier \
  'sent' \
  's/            Some\(m\) if self\.caps\.has\("CONDSTORE"\) => format!\(" \(UNCHANGEDSINCE \{m\}\)"\),/            Some(m) => format!(" (UNCHANGEDSINCE {m})"),/ or die'

# ❗❗ THE ONE THE WHOLE EXTENSION TURNS ON. A conditional store that changed
# nothing answers `OK [MODIFIED <set>]` — a SUCCESSFUL command. Ignoring the
# code makes every refusal read as a completed write, which is the silent lost
# update in its purest form: the estate would be green and the flag would be
# gone.
row W10 "the MODIFIED response code is ignored" src/sync.rs \
  a_refused_conditional_store_comes_back_as_ok_with_the_refused_uids \
  'uid 7 must be reported refused' \
  's/            Some\(ResponseCode::Modified\(m\)\) => m\.clone\(\),/            Some(ResponseCode::Modified(_m)) => UidSet::default(),/ or die'

# ⚠ Reading only the first element of the set reports one conflict where there
# were four, and the other three become silent lost updates.
row W11 "only the first UID of a MODIFIED set is read" src/parse.rs \
  a_modified_set_with_several_uids_is_read_whole \
  'missing from' \
  's/        "MODIFIED" => ResponseCode::Modified\(crate::UidSet::parse\(args\)\),/        "MODIFIED" => ResponseCode::Modified(crate::UidSet::parse(args.split(\x27,\x27).next().unwrap_or(""))),/ or die'

echo
echo "**$pass passed / $fail failed.**"
[ "$fail" -eq 0 ] || exit 1
