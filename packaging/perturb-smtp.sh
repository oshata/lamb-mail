#!/usr/bin/env bash
# Perturbation harness for `lm-smtp` — 04 §7's submission path.
#
# For each perturbation: break the thing deliberately, run the check that is
# supposed to be watching it, and require that check to FAIL. A check that still
# passes against a broken implementation is not a check.
#
# ⚠⚠ WHY THIS CRATE NEEDS ONE. Almost every property below is invisible to a
# working send. A client with no dot-stuffing, no pipelining refusal and no
# cleartext-AUTH guard delivers mail perfectly against a well-behaved server —
# each failure needs either a hostile server or a message nobody happens to
# write. That is the same argument `perturb-oauth`'s header makes, and it is why
# these tests exist at all.
#
# Run it INSIDE the build container, from the repo root:
#
#   docker run --rm --network host -v "$PWD:/work" -w /work \
#     lm-mail/build-base:22.04 bash packaging/perturb-smtp.sh
#
# ❗ That `docker run` line REFUSES, deliberately, and is kept because it
# documents what the wrapper does — a stale hint that refuses is harmless,
# while a stale hint that still works is what put two sessions in one tree on
# 2026-08-28. The wrapper is the only way in:
#
#   bash packaging/harness-run.sh perturb-smtp
#
# It edits crates/lm-smtp/src/lib.rs in place and restores it on exit. If it is
# ever killed with -9, `git diff` that file.
set -uo pipefail

# ⚠⚠ ONE HARNESS AT A TIME PER CHECKOUT — the CONTAINER half of the lock. This
# perturbs `crates/` in the MOUNTED tree, and the lock cannot be taken in here:
# a host `flock` is invisible inside the container.
. "$(dirname "${BASH_SOURCE[0]}")/lib/in-container.sh"
lm_require_wrapper perturb-smtp

LIB=crates/lm-smtp/src/lib.rs
BAK=$(mktemp)
cp "$LIB" "$BAK"
restore() { cp "$BAK" "$LIB"; }
# ⚠⚠ Restore FIRST, remove SECOND, and `EXIT` alone — never `INT TERM`. Both
# rules are measured; see perturb-sortkey.sh for the runs that established them.
trap 'restore; rm -f "$BAK"' EXIT

. "$(dirname "${BASH_SOURCE[0]}")/lib/integrity.sh"
# ⚠⚠ The unfiltered whole-crate baseline — see the header of the file it
# sources. Until 2026-09-04 this harness ran ONLY filtered tests, so a crate that
# was already red read as green and every row below could be a firing control.
. "$(dirname "${BASH_SOURCE[0]}")/lib/baseline.sh"
# ⚠⚠ The row scorer, adopted 2026-09-09. Every row here was scored on
# `rc != 0`, which ticks a control that hung, failed to compile, or was
# never selected. ❗ These five were migrated to lib/baseline.sh together
# in one 2026-09-04 batch and carried the same second defect out of it.
. "$(dirname "${BASH_SOURCE[0]}")/lib/verdict.sh"
# ⚠ ONE literal for the clock and the message that reports it.
LIMIT=300

pass=0; fail=0

run_perturbation() {
  integrity_row_start
  local id="$1" desc="$2" filter="$3" mutator="$4"
  restore
  eval "$mutator"
  if cmp -s "$LIB" "$BAK"; then
    echo "| $id | $desc | \`$filter\` | **HARNESS BUG — mutation did not apply** |"
    fail=$((fail+1)); integrity_empty_row "$LIB"; return
  fi

  local out rc n_run
  out=$(timeout "$LIMIT" cargo test -p lm-smtp "$filter" 2>&1)
  rc=$?
  n_run=$(sed -n 's/^test result: .* \([0-9]\+\) passed; \([0-9]\+\) failed.*/\1 passed, \2 failed/p' <<<"$out" | head -1)

  # ⚠⚠ SCORED ON WHY, NOT ON rc — see lib/verdict.sh. A non-zero exit is four
  # outcomes wearing one face, and only one of them is a firing control.
  local cell
  if cell=$(perturb_verdict "$rc" "$LIMIT" "${expect:-RED}" "$out"); then
    pass=$((pass+1))
  else
    fail=$((fail+1))
  fi
  echo "| $id | $desc | \`$filter\` | $cell |"
  # ❗ From the function body, never a subshell — lib/integrity.sh says why.
  case "$cell" in
    *"DID NOT COMPILE"*|*"FILTER MATCHED NO TEST"*) integrity_empty_row "${LIB:-${SRC:-}}" ;;
  esac
}

echo "| # | Perturbation | Check that should catch it | Result |"
echo "| --- | --- | --- | --- |"
perturb_baseline -p lm-smtp

# S1 — the STARTTLS attack class itself. Bytes pipelined between the 220 and the
# handshake are attacker-chosen cleartext; a client that keeps its buffer runs
# them under the authority of the session it is about to encrypt. ❗ A server
# that does NOT attack is indistinguishable, which is the whole problem.
run_perturbation S1 "Pipelined cleartext is drained instead of refused" \
  "a_server_that_pipelines_before_the_handshake_is_refused_not_drained" \
  "perl -0777 -i -pe 's/    if pipelined != 0 \{/    if false {/' $LIB"

# S2 — AUTH PLAIN and AUTH LOGIN are base64, not encryption. Without this guard
# the credential goes out in the clear against any server that offers them on
# port 25, and the sign-in SUCCEEDS, so nothing looks wrong.
run_perturbation S2 "AUTH is allowed on a cleartext transport" \
  "authentication_is_refused_on_a_cleartext_transport" \
  "perl -0777 -i -pe 's/        if !self\.encrypted \{/        if false {/' $LIB"

# S3 — RFC 5321 §4.5.2. A body line beginning with `.` terminates the message
# and the REST OF THE MAIL IS READ AS COMMANDS. Silent truncation, and only for
# messages that happen to contain such a line.
run_perturbation S3 "Dot-stuffing is dropped" \
  "a_body_line_beginning_with_a_dot_is_stuffed" \
  "perl -0777 -i -pe 's/            if at_line_start && b == b\x27.\x27 \{/            if false {/' $LIB"

# S4 — the command sent hopefully. A server that never offered STARTTLS is told
# what we wanted, and a client that then proceeds has announced its intention to
# upgrade to something that will not.
run_perturbation S4 "STARTTLS is attempted without being advertised" \
  "starttls_is_not_even_attempted_when_it_is_not_advertised" \
  "perl -0777 -i -pe 's/    if !plain\.capabilities\(\)\.has\(\"STARTTLS\"\) \{/    if false {/' $LIB"

# S5 — 04 §7: "never silently retry a 5xx; a permanent rejection retried in a
# loop is how users get blocked by their provider." If everything is transient,
# the queue that does not exist yet will retry a 550 forever.
run_perturbation S5 "Every rejection is classified as transient" \
  "a_4xx_is_transient_and_a_5xx_is_permanent" \
  "perl -0777 -i -pe 's/        self\.code >= 500/        false/' $LIB"

# S6 — RFC 3207 §4.2's discard rule, from the other side: no EHLO after the
# handshake at all. The session then runs on an EMPTY capability list, which
# fails open in a subtle way — no AUTH mechanism is known, no 8BITMIME, and
# nothing says why.
# ⚠ Anchored on `encrypted: true` because `s.ehlo()?;` appears in BOTH
# constructors and only `after_starttls` is the one under test here.
run_perturbation S6 "after_starttls never re-issues EHLO" \
  "after_starttls_re_issues_ehlo_and_starts_from_an_empty_capability_list" \
  "perl -0777 -i -pe 's/(encrypted: true,.*?)        s\.ehlo\(\)\\?;/\$1/s' $LIB"

# S7 — the EHLO greeting line treated as a capability. `has()` then answers true
# for whatever the server chose to call itself, and a server naming itself
# `STARTTLS` would be believed.
run_perturbation S7 "The EHLO greeting line is parsed as a capability" \
  "a_multiline_reply_is_one_reply_and_the_greeting_is_not_a_capability" \
  "perl -0777 -i -pe 's/                \.skip\(1\)\n                \.map\(\|l\| l\.trim\(\)/                .skip(0)\n                .map(|l| l.trim()/s' $LIB"

# S8 — an OAuth account silently falling back to a password mechanism. There is
# no password to fall back to, so it would send an EMPTY credential and report
# whatever the server says about it.
run_perturbation S8 "An OAuth credential falls back to a password mechanism" \
  "an_oauth_credential_refuses_a_server_without_xoauth2" \
  "perl -0777 -i -pe 's/                if !offers\(\"XOAUTH2\"\) \{/                if false {/' $LIB"

echo
echo "perturbations that correctly went red: $pass; that stayed green: $fail"
[ "$fail" -eq 0 ]
