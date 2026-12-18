#!/usr/bin/env bash
# Perturbation harness for `lm-tls` — the transport, 04 §2.1.
#
# ⚠⚠ WHY: this crate decides whether a socket is opened at all and whether the
# certificate on the other end is checked. Both properties are INVISIBLE to a
# working connection — a client that skips the egress policy and one that
# honours it connect identically to a host that was going to be allowed, and a
# client with verification disabled talks to a real server perfectly.
#
# ❗ It became a separate crate on 2026-09-03 when `lm-smtp` needed it, and that
# is what left it briefly UNCOVERED: these lines were perturbed as part of
# `lm-imap` until they moved. This closes that regression.
#
# ⚠⚠ THREE ROWS, AND THE SHORTFALL IS NAMED RATHER THAN PADDED. Two of this
# crate's tests — `an_empty_trust_store_is_refused_rather_than_trusting_nothing`
# and `a_server_name_that_cannot_be_verified_is_rejected_early` — assert against
# an error VALUE and against `rustls`'s own `ServerName`, not against this
# crate's code paths, so breaking the production check they describe does not
# make them fail. That is a real gap. A fourth row that perturbed something no
# test watches would report a harness bug, and a row that perturbed the test
# itself would prove nothing; naming the gap is the honest option.
#
# Run it INSIDE the build container, from the repo root:
#
#   docker run --rm --network host -v "$PWD:/work" -w /work \
#     lm-mail/build-base:22.04 bash packaging/perturb-tls.sh
#
# ❗ That `docker run` line REFUSES, deliberately, and is kept because it
# documents what the wrapper does — a stale hint that refuses is harmless,
# while a stale hint that still works is what put two sessions in one tree on
# 2026-08-28. The wrapper is the only way in:
#
#   bash packaging/harness-run.sh perturb-tls

set -uo pipefail

# ⚠⚠ ONE HARNESS AT A TIME PER CHECKOUT — the CONTAINER half of the lock. This
# perturbs `crates/` in the MOUNTED tree, and a host `flock` is invisible in here.
. "$(dirname "${BASH_SOURCE[0]}")/lib/in-container.sh"
lm_require_wrapper perturb-tls

LIB=crates/lm-tls/src/lib.rs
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
  out=$(timeout "$LIMIT" cargo test -p lm-tls "$filter" 2>&1)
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
perturb_baseline -p lm-tls

# T1 — the egress policy is not consulted. ❗ 10 §5's whole point is that the
# check happens BEFORE the socket: a policy consulted after connecting has
# already leaked the connection it existed to prevent, because the TCP handshake
# is the observable event and a passive observer has already seen it.
run_perturbation T1 "the egress policy is never asked" \
  "a_host_the_policy_refuses_never_reaches_a_socket" \
  "perl -0777 -i -pe 's/    policy\n        \.check_endpoint\(host, port\)\n        \.map_err\(ConnectError::Denied\)\?;/    let _ = (\&policy, port);/s' \"\$LIB\""

# T2 — rustls' verification override becomes reachable from production code.
# ⚠ The scanner strips comment lines, so this has to be real code to trip it —
# which is the point: the check must see a CALL, not a mention.
run_perturbation T2 "rustls' dangerous() override appears in production code" \
  "the_module_exposes_no_way_to_disable_verification" \
  "perl -0777 -i -pe 's/pub const MIN_VERSION: &str = \"TLSv1\.2\";/pub const MIN_VERSION: \&str = \"TLSv1.2\";\nconst _PERTURBED: \&str = \"dangerous()\";/' \"\$LIB\""

# T3 — the OTHER needle. Two assertions live in that one test and only one of
# them is exercised by T2; a scanner that had lost the second would still pass
# T2 and would miss a hand-rolled verifier entirely.
run_perturbation T3 "a custom certificate verifier appears in production code" \
  "the_module_exposes_no_way_to_disable_verification" \
  "perl -0777 -i -pe 's/pub const MIN_VERSION: &str = \"TLSv1\.2\";/pub const MIN_VERSION: \&str = \"TLSv1.2\";\nconst _PERTURBED: \&str = \"set_certificate_verifier\";/' \"\$LIB\""

echo
echo "perturbations that correctly went red: $pass; that stayed green: $fail"
[ "$fail" -eq 0 ]
