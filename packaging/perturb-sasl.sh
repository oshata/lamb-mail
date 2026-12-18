#!/usr/bin/env bash
# Perturbation harness for `lm-sasl` — the base64 and XOAUTH2 encoders.
#
# ⚠⚠ WHY A 144-LINE CRATE NEEDS ONE. Every byte it produces goes on the wire as
# a CREDENTIAL. An encoder that is wrong in a way the local tests do not cover
# fails at sign-in, on the user`s machine, against one provider and not another
# — which presents as "this account works on Outlook and not on Gmail" rather
# than as a formatting bug. Its own header says exactly that about the trailing
# separator.
#
# ❗ It became a separate crate on 2026-09-03 when `lm-smtp` needed it, and that
# is what left it briefly UNCOVERED: these lines were perturbed as part of
# `lm-imap` until they moved. This closes that regression.
#
# Run it INSIDE the build container, from the repo root:
#
#   docker run --rm --network host -v "$PWD:/work" -w /work \
#     lm-mail/build-base:22.04 bash packaging/perturb-sasl.sh
#
# ❗ That `docker run` line REFUSES, deliberately, and is kept because it
# documents what the wrapper does — a stale hint that refuses is harmless,
# while a stale hint that still works is what put two sessions in one tree on
# 2026-08-28. The wrapper is the only way in:
#
#   bash packaging/harness-run.sh perturb-sasl
set -uo pipefail

# ⚠⚠ ONE HARNESS AT A TIME PER CHECKOUT — the CONTAINER half of the lock. This
# perturbs `crates/` in the MOUNTED tree, and a host `flock` is invisible in here.
. "$(dirname "${BASH_SOURCE[0]}")/lib/in-container.sh"
lm_require_wrapper perturb-sasl

LIB=crates/lm-sasl/src/lib.rs
BAK=$(mktemp)
cp "$LIB" "$BAK"
restore() { cp "$BAK" "$LIB"; }
# ⚠ Restore FIRST, remove SECOND, and `EXIT` alone — never `INT TERM`. Both
# rules are measured; perturb-sortkey.sh records the runs that established them.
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
  out=$(timeout "$LIMIT" cargo test -p lm-sasl "$filter" 2>&1)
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
perturb_baseline -p lm-sasl

# A1 — url-safe alphabet instead of standard. ❗ Both produce output that LOOKS
# like base64 and differ only on bytes that map to index 62 or 63, so a fixture
# without one is fooled. perturb-oauth records the same trap from the other
# direction: the standard alphabet is accepted at AUTHORIZE and rejected at
# TOKEN, at the end of a flow the user has already completed.
run_perturbation A1 "base64 uses the url-safe alphabet" \
  "base64_matches_rfc_4648_section_10" \
  "perl -0777 -i -pe 's/0123456789\\+\\/\"/0123456789-_\"/' \"\$LIB\""

# A2 — padding driven by the decoded byte rather than the source length. This is
# the bug the code's own comment warns about: a trailing NUL in the input looks
# like absence and the value is silently truncated. AUTH PLAIN is
# NUL-user-NUL-pass, so this is not a hypothetical shape.
run_perturbation A2 "padding is decided by the byte, not the source length" \
  "a_nul_byte_is_encoded_rather_than_treated_as_absent" \
  "perl -0777 -i -pe 's/out\\.push\\(if chunk\\.len\\(\\) > 2 \\{/out.push(if b[2] != 0 {/' \"\$LIB\""

# A3 — the XOAUTH2 separators become spaces. Accepted by some servers and
# rejected by others, which is the worst failure shape there is.
run_perturbation A3 "XOAUTH2 separators are spaces, not control-A" \
  "the_xoauth2_message_uses_control_a_separators_and_ends_with_two" \
  "perl -0777 -i -pe 's/user=\\{user\\}\\\\x01auth/user={user} auth/' \"\$LIB\""

# A4 — only ONE trailing separator, which this crate's own docs single out: a
# missing one is accepted by some servers and rejected by others, presenting as
# "this account works on Outlook and not on Gmail".
run_perturbation A4 "the XOAUTH2 message ends with one separator, not two" \
  "the_xoauth2_message_uses_control_a_separators_and_ends_with_two" \
  "perl -0777 -i -pe 's/\\{access_token\\}\\\\x01\\\\x01/{access_token}\\\\x01/' \"\$LIB\""

echo
echo "perturbations that correctly went red: $pass; that stayed green: $fail"
[ "$fail" -eq 0 ]
