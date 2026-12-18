#!/usr/bin/env bash
# covers: crates/lm-imap/src/sync.rs crates/lm-imap/src/mutf7.rs
#
# Prove slice 2b's WRITE senders against a real Dovecot — 04 §8.
#
# ⚠⚠ THREE RUNS, THREE ADVERTISED CAPABILITY LISTS, AND THAT IS THE WHOLE POINT.
# `imap-writes-2b-design-2026-09-03-s35.md` states the requirement in as many
# words: *"Capability gating must be exercised BOTH ways — Dovecot with `MOVE`
# and Dovecot without — or the fallback path never runs. ❗ A single-server
# harness tests one branch and reports green for both."*
#
#   atomic    MOVE + UIDPLUS   -> one `UID MOVE`
#   fallback  UIDPLUS only     -> COPY, STORE \Deleted, UID EXPUNGE
#   refuse    neither          -> Error::Unsupported, and NOTHING is improvised
#
# ❗ The third run is not padding. Without `UIDPLUS` a targeted expunge is
# impossible, and plain `EXPUNGE` would remove every `\Deleted` message in the
# mailbox INCLUDING ANOTHER CLIENT'S. That the client refuses rather than
# improvising is a security property, and this is the only place it is exercised
# against a server that really does not advertise the capability.
#
# ⚠ The advertised list is narrowed with `imap_capability`, which `lib/dovecot-
# tls.sh` warns REPLACES the list and has no syntax for removing one name — so
# the example's FIRST row asserts the override took, exactly as that header
# asks. A config that silently did not apply would make every later row test the
# wrong branch and still look green.
#
# ⚠ Narrowing the ADVERTISEMENT does not remove Dovecot's ability to perform the
# commands. That is correct for what is under test: the client gates on what the
# server advertises, and this rig is about the client's choice.
#
# Run from the repo root (it drives docker itself):
#   bash packaging/imap-writes-live.sh
set -euo pipefail

IMAGE="dovecot/dovecot:latest"
NAME="lm-imap-writes-live"
USER_NAME="test"
USER_PASS="testpass"

repo="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

# ⚠ Host-run: it `cargo run`s against the MOUNTED checkout. Taken BEFORE any
# temp dir so a refusal leaves nothing behind.
. "$repo/packaging/harness-lock.sh"
lm_harness_lock imap-writes-live
cd "$repo"

work="$(mktemp -d)"
cleanup() {
  docker rm -f "$NAME" >/dev/null 2>&1 || true
  rm -rf "$work"
  rm -f "$repo/dist/tls-test-ca.der"
}
trap cleanup EXIT

# ⚠ A list WITHOUT `MOVE`. Everything the client needs to log in and select is
# still here; only the write capability under test is withheld.
CAPS_BASE="IMAP4rev1 SASL-IR LOGIN-REFERRALS ID ENABLE IDLE LITERAL+ NAMESPACE"

total_wrong=0
for mode in atomic fallback refuse; do
  case "$mode" in
    # ⚠ No override at all: whatever this image advertises is what a real
    # deployment gets, and the example asserts it really is MOVE + UIDPLUS.
    atomic)   export DOVECOT_EXTRA_CONF="" ;;
    fallback) export DOVECOT_EXTRA_CONF="imap_capability = $CAPS_BASE UIDPLUS" ;;
    refuse)   export DOVECOT_EXTRA_CONF="imap_capability = $CAPS_BASE" ;;
  esac

  echo
  echo "============================================================"
  echo "==> $mode"
  echo "============================================================"

  # ⚠ Brings up a FRESH container each time — `dovecot_tls_up` removes the
  # previous one by name first. Three runs against one long-lived server could
  # not differ in what it advertises.
  . "$repo/packaging/lib/dovecot-tls.sh"
  dovecot_tls_up

  [ -n "${port:-}" ] || {
    echo "FAIL: dovecot-tls.sh did not set \$port for mode $mode" >&2
    exit 1
  }
  echo "==> Dovecot TLS on 127.0.0.1:$port ($mode)"

  set +e
  docker run --rm --network host -v "$PWD:/work" -w /work lm-mail/build-base:22.04 \
    bash -c "cargo run -q --release --example writes -p lm-imap -- 127.0.0.1 $port $USER_NAME $USER_PASS dist/tls-test-ca.der $mode"
  rc=$?
  set -e
  [ "$rc" -eq 0 ] || total_wrong=$((total_wrong + 1))

  # ── THE QUEUE, not just the senders ──────────────────────────────────────
  #
  # ⚠⚠ The example above calls the SENDERS directly. This drives the whole path
  # — enqueue -> ready -> mark_in_flight -> select -> dispatch -> apply_outcome
  # — so the outbound seam's claim check and its outcome recording are exercised
  # against a real server rather than a canned session. It asserts on the
  # SERVER's flags afterwards, not on our own row: "Done" proves the queue's
  # bookkeeping, not that anything happened.
  #
  # ⚠ Once, in the `atomic` tier. A flag change needs neither MOVE nor UIDPLUS,
  # so running it three times would repeat one branch rather than add one.
  #
  # ⚠ A `--ignored` TEST rather than an example, and not by preference:
  # `drain_account` lives in `lm-app`, which is `[[bin]]` with no library
  # target, so nothing outside the crate can name it.
  # ⚠⚠ THE CA PATH IS ABSOLUTE. `cargo test` runs the test binary with the
  # PACKAGE root as cwd where `cargo run` uses the workspace root — the same
  # trap `packaging/smtp-live.sh` records hitting.
  # ⚠⚠ WHICH RIG RUNS IN WHICH TIER IS A DESIGN DECISION, NOT A ROTA. Each one
  # is placed where it drives a branch nothing else reaches:
  #
  #   atomic    flag change  — needs neither MOVE nor UIDPLUS; the plain path.
  #             expunge      — UID EXPUNGE is UIDPLUS-gated WITH NO FALLBACK, on
  #                            purpose: a plain EXPUNGE removes every \Deleted
  #                            message in the mailbox rather than the one asked
  #                            for, so falling back would delete mail the user
  #                            never selected. This is where UIDPLUS is real.
  #   fallback  move         — ❗ THE ONE WORTH THE MOST. With UIDPLUS but no
  #                            MOVE, uid_move cannot be one command: it COPYs,
  #                            sets \Deleted and expunges. Three round trips
  #                            with two places to leave a duplicate behind, and
  #                            04 §8's whole reason for preferring MOVE is that
  #                            the alternative can half-succeed. Running it in
  #                            `atomic` would exercise the single-command path
  #                            the example above already covers.
  #   refuse    none         — ⚠⚠ AND THE REASONING HERE CHANGED WHEN THE RIG
  #                            WAS ADDED, not just the count. This tier used to
  #                            drain nothing, on the argument that the EXAMPLE
  #                            already asserts the refusal. That was wrong about
  #                            WHOSE refusal: the example asserts the SENDER
  #                            refuses before touching the wire; this asserts
  #                            what the QUEUE does with that refusal — Failed
  #                            with not_before NULL, i.e. permanent, because a
  #                            capability that will never appear must not become
  #                            an infinite retry. Different layer, different
  #                            failure, and the store records the two outcomes
  #                            distinctly enough to tell them apart.
  case "$mode" in
    atomic)   queue_rigs="a_queued_flag_change_reaches_a_real_server a_queued_expunge_reaches_a_real_server" ;;
    fallback) queue_rigs="a_queued_move_reaches_a_real_server" ;;
    refuse)   queue_rigs="a_queued_move_without_the_capability_fails_permanently" ;;
    *)        queue_rigs="" ;;
  esac

  if [ -n "$queue_rigs" ] && [ "$rc" -eq 0 ]; then
    for filter in $queue_rigs; do
      echo
      echo "==> the QUEUE ($filter), drained onto the same Dovecot"
      set +e
      qout=$(docker run --rm --network host -v "$PWD:/work" -w /work \
        -e "WRITES_LIVE_HOST=127.0.0.1" -e "WRITES_LIVE_PORT=$port" \
        -e "WRITES_LIVE_USER=$USER_NAME" -e "WRITES_LIVE_PASS=$USER_PASS" \
        -e "WRITES_LIVE_CA=/work/dist/tls-test-ca.der" \
        lm-mail/build-base:22.04 \
        bash -c "cargo test -q --release -p lm-app -- --ignored --nocapture $filter" 2>&1)
      qrc=$?
      set -e
      printf '%s\n' "$qout"

      # ❗❗ A FILTER THAT MATCHES NOTHING EXITS 0. Measured 2026-09-07 against
      # this very image: `cargo test -- --ignored a_test_that_does_not_exist`
      # prints "0 passed; 0 failed" and returns 0. Every rig above is selected
      # by a NAME, so renaming one — or mistyping it here — would remove the
      # check and report it as passing, which is the estate's oldest rule
      # ("never trust a filtered test run") applied to its own live rigs.
      # ⚠ `1 passed` exactly, not `>= 1`: each filter is meant to select ONE
      # rig, and a filter that broadened to match several would mean the tiers
      # are no longer running what this file says they run.
      # ⚠ ONLY WHEN CARGO SUCCEEDED, and the first draft of this guard got that
      # wrong on 2026-09-07: a rig that RAN AND FAILED was reported as
      # "did not run exactly one test", which sends the reader looking for a
      # renamed filter instead of at the assertion that actually fired. A
      # failing test reports itself; the hole this guards is the SILENT one —
      # cargo exiting 0 having run nothing.
      if [ "$qrc" -eq 0 ] && ! printf '%s\n' "$qout" | grep -qE '^test result: ok\. 1 passed'; then
        echo "   ✗ '$filter' matched no test — the rig proved nothing, and said nothing"
        qrc=1
      fi
      [ "$qrc" -eq 0 ] || total_wrong=$((total_wrong + 1))
    done
  fi

  echo
  echo "==> server-side log ($mode)"
  docker logs "$NAME" 2>&1 | grep -viE "starting up|Info: Dovecot" | tail -8 || true
done

docker run --rm -v "$PWD:/work" -w /work lm-mail/build-base:22.04 \
  chown -R "$(id -u):$(id -g)" /work >/dev/null 2>&1 || true

echo
echo "**$((7 - total_wrong)) of 7 checks passed (3 capability tiers + 4 queue drains).**"
[ "$total_wrong" -eq 0 ]
