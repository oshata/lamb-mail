#!/usr/bin/env bash
# covers: crates apps packaging/build-appimage.sh
# ⚠⚠ BROADENED 2026-08-27 FROM `crates/lm-app crates/lm-oauth crates/lm-search
# crates/lm-store packaging/build-appimage.sh`, WHICH UNDER-DECLARED WHAT THIS
# MEASURES. This harness reads the SHIPPED BINARY, and that binary is linked
# from EVERY crate — so any commit under crates/ can change what the needles
# below see. The old line named five paths and therefore told
# `harness-staleness.sh` that a commit to, say, `lm-sync` left this harness
# "current".
#
# ❗ IT DID EXACTLY THAT, MEASURED: commit d837c10 touched only
# `crates/lm-sync`. `harness-staleness.sh` printed `tripwires ... current` with
# a ✅ while `tripwires.sh` ITSELF REFUSED (exit 2) on the same tree, because
# its own guard below triggers on crates/, apps/ OR build-appimage.sh. The
# tracker and the guard were answering different questions and only the guard
# was right.
#
# ⚠ The cost is real and is the point: this now goes STALE on every crate
# commit. That is honest — the binary must be rebuilt and re-measured before
# these needles mean anything, which is precisely what the guard enforces.
# Declaring less bought a quieter table, not a truer one.
# evidence: docs/spike/tripwires-*.log
# Run from the repo root, on the HOST. Needs a built AppDir in dist/.
#
# The capability tripwires, asserted instead of read by eye.
#
# ⚠⚠ WHY THIS EXISTS. Every one of these lived in `.devenv/viewport.env` as a
# command a human was told to run, and for months the human was me reading the
# counts off a terminal. That is not a check — 2026-08-21 found SEVEN separate
# places where something reported "verified" and meant "never ran", and a
# `grep -c` nobody asserts on is the same shape: a needle that MOVES reports 0,
# and 0 reads exactly like "the capability is absent", which is the answer these
# were written to detect.
#
# ❗ THE HISTORY IS THE ARGUMENT. `code_challenge_method` turned 1 on
# 2026-08-20 and `viewport.env` went on saying the opposite for a day, because
# the file told a reader to grep and nobody re-ran the grep. The OAuth
# escalation was live and undocumented for 24 hours.
#
# ⚠ A tripwire proves the string is IN THE SHIPPED BINARY, which is stronger
# than "the crate compiles": `lto` + `strip` remove unreachable code, so a
# marker only the CALLER emits is what makes "it has a caller" a measurement
# rather than a belief. `lm_blob::Blobs::sweep` sat proven and callerless for
# two sessions and no size check noticed.
set -uo pipefail

# ⚠⚠ ONE HARNESS AT A TIME PER CHECKOUT — see packaging/harness-lock.sh.
# Two Claude sessions drove this tree at once on 2026-08-28 and put a live
# perturbation into a commit. A nested call (perturb-* driving test-matrix)
# inherits the lock and proceeds; an unrelated second runner is refused.
. "$(dirname "${BASH_SOURCE[0]}")/harness-lock.sh"
lm_harness_lock tripwires
cd "$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)" || exit 2

BIN=dist/Lm-mail.AppDir/usr/bin/lm-mail
[ -f "$BIN" ] || { echo "REFUSING: no binary at $BIN — build the AppImage first" >&2; exit 2; }

# ⚠⚠ REFUSING ON A STALE BINARY, AND THIS GUARD WAS ADDED AFTER IT BIT.
#
# On 2026-08-26 this script reported **9 passed / 0 failed** against a binary
# built at 16:01, while the newest commit touching `crates/lm-app` was 18:23 —
# two hours and twenty-two minutes of work that was not in the artefact:
#
#   "no suspend integration"                          -> 0
#   "Closing pooled IMAP connections before suspend"  -> 0
#   "sync:progress"                                   -> 2
#
# Every statement it made was TRUE, and about a binary the reader was not
# thinking about. `dist/` is gitignored, so the file is whatever the last build
# left there and nothing anywhere compared it to the source. That is the same
# defect `harness-staleness.sh` exists to catch one layer down — a check that
# has gone stale reporting health — and this suite had no equivalent.
#
# ⚠ REFUSE (exit 2), never warn. A warning above a green summary is read as a
# green summary; the whole argument of this file is that a number nobody
# asserts on is not a check.
# ⚠ `stat` mtime against a COMMIT time, deliberately mixed: the binary has no
# commit (it is gitignored) and the source's mtime is meaningless after a
# checkout. The comparison that matters is "was this built after the last thing
# that could have changed it", and those are the two clocks that answer it.
# ⚠ A build from uncommitted work is NEWER than the last commit and passes —
# correctly. This catches a stale artefact, not an unclean tree.
NEWEST=$(git log -1 --format=%ct -- crates apps packaging/build-appimage.sh 2>/dev/null)
if [ -n "${NEWEST:-}" ]; then
  BUILT=$(stat -c %Y "$BIN" 2>/dev/null || echo 0)
  if [ "$BUILT" -lt "$NEWEST" ]; then
    echo "REFUSING: $BIN was built $(date -d "@$BUILT" '+%F %T'), but the newest commit" >&2
    echo "  touching crates/, apps/ or build-appimage.sh is $(date -d "@$NEWEST" '+%F %T')." >&2
    echo "  Every needle below would be measuring an artefact that predates the code." >&2
    echo "  Rebuild first — see .devenv/viewport.env's BUILD_HINT." >&2
    exit 2
  fi
fi

# ⚠⚠ AND REFUSE ON AN ARTEFACT BUILT FROM DIFFERENT SOURCE — the other half of
# the rule above, added 2026-08-29 after a green that was wrong. The guard above
# is a RECENCY guard: it catches an artefact BEHIND the source and passes one
# that is AHEAD of it. A perturbation harness rebuilds from a perturbed tree and
# then restores crates/, leaving an artefact newer than every commit and built
# from source that no longer exists. See packaging/lib/provenance.sh.
# shellcheck source=packaging/lib/provenance.sh
. "$(dirname "${BASH_SOURCE[0]}")/lib/provenance.sh"
lm_require_artefact_provenance "$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)" "tripwires"

# ⚠⚠ THE SCAN ITSELF IS CHECKED FIRST. If `strings` yields nothing — wrong path,
# unreadable file, a `strings` that is not GNU — every needle below reports 0
# and the run reads as "every capability is absent", which is a catastrophic
# false NEGATIVE dressed as a clean result. Same guard the staleness checker
# needed after it reported a pass over an empty table.
TOTAL=$(strings -n 8 "$BIN" | wc -l)
if [ "$TOTAL" -lt 1000 ]; then
  echo "REFUSING: strings yielded $TOTAL lines from $BIN — the scan is broken, not the binary" >&2
  exit 2
fi

pass=0; fail=0
# check <needle> <mode> <n> <why>
#   mode `min`   — at least n
#   mode `exact` — exactly n
check() {
  local needle="$1" mode="$2" want="$3" why="$4" got
  got=$(strings -n 8 "$BIN" | grep -cE -- "$needle")
  local ok=0
  case "$mode" in
    min)   [ "$got" -ge "$want" ] && ok=1 ;;
    exact) [ "$got" -eq "$want" ] && ok=1 ;;
  esac
  if [ "$ok" = 1 ]; then
    printf '  %-34s %-8s %-3s got %-3s ✓  %s\n' "$needle" "$mode" "$want" "$got" "$why"
    pass=$((pass+1))
  else
    printf '  %-34s %-8s %-3s got %-3s ✗  %s\n' "$needle" "$mode" "$want" "$got" "$why"
    fail=$((fail+1))
  fi
}

echo "tripwires against $BIN ($TOTAL strings)"
echo

# ⚠⚠ Both halves of OAuth. `viewport.env` records that the escalation is IN
# FORCE, not pending, because both of these are non-zero: the app can start an
# authorization AND refresh a token, so a window on :94 can be walked through
# signing in to a real account.
check 'code_challenge_method'    min   1 'PKCE — the only proof-of-possession this app has'
check 'oauth2.googleapis.com'    min   1 'the token endpoint is reachable'
check 'rustls|webpki'            min   1 'TLS is LINKED, not stripped as unreachable'

# ⚠ A string only `Housekeeping::run` produces, so it answers a question no size
# or dependency check can: is the implementor LINKED, or merely compiled?
check 'housekeeping could not run' min 1 '06 §5 retention sweep has a caller'
# ⚠⚠ 04 §172'S QUEUE HAS A CALLER, WHICH NOTHING ELSE CAN ANSWER. `Maintenance`
# is scheduled and not run on the engine's first iteration, so the first real
# pass is an HOUR after launch — no rig session and no matrix image ever reaches
# it. This string is emitted ONLY by `Housekeeping::run`'s queue branch, so it
# separates "the queue is linked" from "the queue compiles", which is exactly
# the question `lm_blob::Blobs::sweep` needed asked while it sat callerless for
# two sessions.
# ⚠⚠ ASCII ONLY. THE FIRST VERSION OF THIS NEEDLE WAS `attachment text —` AND
# COULD NEVER MATCH: `strings` treats the em dash's bytes (e2 80 94) as
# non-printable and ENDS THE RUN THERE, so the phrase never appears in its
# output even though `grep -a` finds it in the binary. It scored 0 while the
# string was present — a false NEGATIVE, the direction this file's own header
# warns is catastrophic. Keep every needle ASCII.
check 'lm-mail: attachment text' min 1 '04 §172 attachment-text queue has a caller'

# ⚠⚠ EXACTLY 2, and the count is the whole point. One occurrence is the Rust
# `PROGRESS_EVENT` const, the other is the bundled JS listener — so a SINGLE
# check evidences BOTH ends of 02 §5's event in the shipped artefact. A 1 means
# one end was stripped and the other left dangling, which no size check catches.
check 'sync:progress'            exact 2 'emitter AND subscriber both shipped'

# 04 §6's search layer, linked rather than merely compiled.
check 'bm25\(messages_fts'       min   1 'lm-search is LINKED — the SQL its compiler emits'
check 'search_messages'          min   1 'the command half of the search layer'
# Migration 0006's column, which only exists if the split shipped.
check 'cc_addrs'                 min   1 '0006 — to: and cc: are separate columns'

# ⚠⚠ 04 §2.5's SLEEP LISTENER, BOTH ENDS — the `sync:progress` pattern applied
# to a capability whose failure is silent. `Pool::close_all` was proven and
# callerless for a session; these two strings are what make "it has a caller" a
# measurement rather than a belief, and they are on OPPOSITE sides of the seam:
# the first is the reason string handed to logind from `sleep::take_lock`, so it
# ships only if the D-Bus listener is linked; the second is `sync_engine`'s
# degradation message, so it ships only if something CALLS `sleep::spawn`.
# A binary with one and not the other is half a feature, which is exactly the
# state this suite was built to detect.
# ⚠ Both ASCII — no em dash, no arrow. See the attachment-text needle above for
# what happens otherwise.
check 'IMAP connections before suspend' min 1 '04 §2.5 — the inhibitor is LINKED'
check 'no suspend integration'          min 1 'and sync_engine CALLS the listener'

# ❗ A TWELFTH TRIPWIRE, added 2026-08-27 with 04 §2.5's IDLE loop.
#
# ⚠⚠ THIS IS THE CHECK `ImapConnection::idle` NEEDED FOR SIX SESSIONS AND DID
# NOT HAVE. `idle_wait` was proven live 4/4 against real Dovecot in session 8
# and had NO CALLER anywhere in the workspace until today — the eighth
# "proven but callerless" this tree has found, and none of them was caught by a
# test, a size check or a live harness. A test proves the code WORKS; only a
# marker in the shipped artefact proves anything REACHES it.
#
# The string is emitted solely by `lm-app`'s watcher supervisor, on the path
# that reports a stopped watch. So it ships only if `watcher::supervise` is
# linked, which happens only if `sync_engine::spawn` calls `spawn_all`, which
# happens only if the engine starts. `lto` + `strip` would take the whole
# subtree with it otherwise, exactly as they took rustls before the TLS
# transport had a caller.
# ⚠ ASCII, deliberately — `strings` splits on an em dash and would score 0 while
# the string is present. See the attachment-text needle above.
check 'IDLE on account'                 min 1 '04 §2.5 — the IDLE supervisor is LINKED and reachable from main'

# ❗ A THIRTEENTH, AND IT EXISTS BECAUSE THE TWELFTH WAS WEAKER THAN IT LOOKED.
#
# ⚠⚠ `IDLE on account` is emitted ONLY from the watcher's failure branches. It
# proves the error handling shipped and says NOTHING about the path that
# actually watches a mailbox — a needle that only lights up on the code that
# runs when the feature is broken. Same shape as every other check in this tree
# that answered a different question than its reader thought it asked, and it
# was written that way by accident within an hour of the loop landing.
#
# This one is emitted once per successful CONNECT, after SELECT and immediately
# before the watch begins. The pair together is the same construction as the
# suspend needles above: one for the mechanism, one proving something reaches
# it. A binary with the first and not the second is a watcher that can only
# report its own failure.
check 'IDLE watching account'           min 1 'and its SUCCESS path ships too, not just its error handling'

# ⚠⚠ EXACTLY 2, and this needle exists because the 1 WAS OBSERVED, not imagined.
# One occurrence is the Rust `ACCOUNTS_CHANGED_EVENT` const, the other is the
# bundled JS listener — the same both-ends construction as `sync:progress`.
#
# ❗ MEASURED 2026-08-28 on a deliberately mutated build (the three
# `notify_accounts_changed()` call sites removed), recorded in
# docs/spike/rig-sidebar-2026-08-28-push.log:
#
#     accounts:changed  ->  1     the JS listener alone
#
# `lto` had STRIPPED the Rust const, because a function with no call site is
# unreachable. So a 1 here is precisely "the emitter lost its caller again" —
# the failure that let `idle_wait` sit proven-and-callerless for six sessions
# and the push indicator for one, and which no size check and no unit test can
# see. ⚠ It is the shipped-artefact half of a three-layer story: the unit tests
# prove the code works, this proves both ends are LINKED, and
# `packaging/rig-sidebar.sh` proves the mark actually reaches the sidebar.
check 'accounts:changed'                exact 2 'the push-health ping — emitter AND subscriber both shipped'

# ⚠⚠ EXACTLY 2, the same both-ends construction, for 03 §5's DEFAULT VIEW.
# One occurrence is the `#[tauri::command] list_threads` registration, the other
# is the `invoke(grouped ? "list_threads" : "list_messages", …)` in the bundled
# JS. Migration 0010's `mailbox_threads` is what made this command affordable —
# it was a window function at 344–359 ms a page before, which is why the UI
# could not use it.
#
# ❗ WHY IT IS WORTH A TRIPWIRE, and the argument is different from the two
# above: this feature FAILS SOFT. `store.ts` picks the command with a ternary,
# so a build that lost the Rust half would not error — the grouped toggle would
# simply return nothing or fall back, and the list would look like a list. A
# feature whose failure mode is "slightly different rows" is one nobody reports.
#
# ⚠⚠ AND IT WAS ADDED BECAUSE THE ROADMAP WAS WRONG ABOUT IT, not because
# anything broke. The published page said the grouped list was "not yet wired to
# the UI" — the third false claim found in that document in one session — while
# `store.ts:141` had been invoking it and `App.tsx:62` had `grouped` defaulting
# to TRUE. Reading the source settled it; this makes the shipped artefact settle
# it from now on, which is the only kind of answer that cannot go stale.
check 'list_threads'                    exact 2 '03 §5 default view — the command AND its JS caller both shipped'

# ⚠⚠ EXACTLY 2 AGAIN, and this one exists because the estate WATCHED THE EXACT
# FAILURE IT ASSERTS AGAINST AND DID NOT SEE IT. On 2026-09-04 the whole M2
# write path — lm-smtp, the operation queue, the six IMAP senders — was proven
# end to end against real servers. It stayed UNREACHABLE for a full day, because
# `Send` in `Compose.tsx` was a `<span>` with no handler. Every harness was
# green. The milestone was built and no person could use it, and nothing in the
# estate was watching for the gap between those two facts.
#
# ❗ The two occurrences are the `#[tauri::command] compose_and_queue`
# registration and the `callHost<number>("compose_and_queue", …)` in the bundled
# JS at `Compose.tsx:140`. `exact 2` is MEASURED, not assumed:
#   strings -n 8 dist/Lm-mail.AppDir/usr/bin/lm-mail | grep -c compose_and_queue
# returned 2 on 2026-09-07 against the binary built the same morning.
#
# ⚠ `mark_message_read` is deliberately NOT given the same tripwire at `exact 2`:
# it counts 3, because its failure path carries an `eprintln!` naming the command
# — a string that exists precisely because the caller drops the error. A linkage
# tripwire has to be told what the SHIPPED count is, not what the wiring implies.
check 'compose_and_queue'               exact 2 'M2 is REACHABLE — the command AND its Send handler both shipped'

# ⚠⚠ THE SAME QUESTION ASKED THE OTHER WAY ROUND, ADDED 2026-09-09.
#
# `compose_and_queue` above asserts a command IS reachable. This asserts two
# commands are NOT PRESENT AT ALL, and it exists because the roadmap used one of
# them as its worked example of the failure it was measuring: *"on the same
# binary `queue_flag_change` counts 1, because it is registered and nothing
# calls it"*. That example sat in the binary for two sessions as an open
# "delete or wire" item.
#
# ❗ A registered Tauri command with no caller is not dead code. It is reachable
# from the webview, and `queue_submission` let anything there queue an arbitrary
# RFC 5322 message with arbitrary envelope recipients on any account — in an app
# that renders hostile HTML mail and has a whole sanitiser layer because of it.
# Both were deleted; the UI sends through `compose_and_queue` and marks read
# through `mark_read`, both narrower.
#
# ⚠ The needles are anchored with `\b` so `enqueue_submission` — which is still
# very much alive in `submit.rs` and is the real implementation — cannot satisfy
# this row by containing the shorter name. MEASURED, not assumed: the count is
# read off the rebuilt binary in the s39 sweep log, not predicted here.
#
# ⚠⚠ An `exact 0` row is vacuously true if the instrument is broken, which is
# the mirror of the hazard the `min` rows carry. It is safe here only because
# the `TOTAL < 1000` guard at the top of this file already refuses a scan that
# read nothing — see that guard's note.
check '\bqueue_submission\b|\bqueue_flag_change\b' exact 0 'no IPC command ships without a caller — both were deleted, not wired'

# ⚠⚠ 10 §4 LAYER 6, AND THIS SUITE IS THE ONLY PLACE THAT CAN WATCH IT.
#
# A link click navigates the body frame to `lmmail-link:`, and a frame's
# navigation is governed by the PARENT window's `frame-src` — which for the
# whole life of this feature did not name that scheme. The click was blocked
# before any handler ran, WebKitGTK logged nothing, and the unit tests all
# passed because they call `serve_link` directly and never go near a webview.
# ❗❗ A test was actively REQUIRING the defect: it asserted the scheme must NOT
# appear in the window CSP. Measured on the rig 2026-08-31 —
# docs/spike/layer6-2026-08-31-s27-summary.log.
#
# ⚠ This needle is the CSP as it ships in the binary, so it fails if the grant
# is dropped, reordered away, or widened past the two schemes.
check "frame-src 'self' lmmail-body: lmmail-link:" min 1 '10 §4 layer 6 — the parent window still admits the click'

# ⚠⚠ NFR-1'S STOPWATCH, BOTH ENDS — the `sync:progress` pattern applied to a
# measurement surface. EXACTLY 2: one occurrence is the Rust command Tauri
# registers, the other is the bundled JS that calls it. A 1 means one end
# shipped without the other, which is precisely how a report that nobody
# receives looks — and "cold start to interactive" cannot be measured at all
# without both.
check 'ui_ready'                 exact 2 'NFR-1 — the core command AND the UI caller both shipped'
# ⚠ NFR-3's headless entry point. Until 2026-08-31 this binary could sync,
# reindex and sweep from the command line and could not answer a QUERY, so the
# only way to time search was to re-implement its SQL somewhere else — timing a
# question the product does not ask.
check 'search-once:'             min   1 'NFR-3 — the store side of search is measurable without a window'

# ---------------------------------------------------------------------------
# ⚠⚠ THE 19th TRIPWIRE IS A DIFFERENT KIND, AND NEEDS ITS OWN INSTRUMENT CHECK
# ---------------------------------------------------------------------------
# Every row above is `strings $BIN | grep -c`. This one is a filesystem
# predicate about the BUNDLE, which nothing in this estate had ever asserted:
# `tripwires` reads usr/bin/lm-mail and nothing else, `perturb-selftest-gate`
# covers lm-app and host.ts, `perturb-sandbox` covers lm-app and lm-relocate.
# ❗ So the AppDir's file list was unasserted in BOTH directions — a binary that
# appears ships silently, one that vanishes goes unnoticed. WebKitGTK's
# developer browser `MiniBrowser` shipped that way for weeks and was found by a
# `du` during an unrelated size analysis, not by any check.
#
# ⚠ This harness's `# covers:` line already names packaging/build-appimage.sh,
# which is what decides the bundle's contents, so no coverage change is needed.
#
# ⚠⚠ REFUSE IF THE DIRECTORY IS ABSENT, for the same reason `TOTAL < 1000`
# guards the scan above: a wrong path makes `find` return 0 and a `min` row
# would then be vacuously true forever. This particular row is `exact`, so 0
# would fail loudly — the guard is for the NEXT row somebody adds.
LX="dist/Lm-mail.AppDir/usr/libexec/webkit2gtk-4.1"
if [ ! -d "$LX" ]; then
  echo "REFUSING: no WebKit helper directory at $LX — the instrument is broken," >&2
  echo "  not the bundle. Every count below would read 0." >&2
  exit 2
fi

# check_count <label> <mode> <n> <got> <why>
# ⚠ Takes a COMPUTED number rather than a needle; `check` cannot express this.
check_count() {
  local label="$1" mode="$2" want="$3" got="$4" why="$5" ok=0
  case "$mode" in
    min)   [ "$got" -ge "$want" ] && ok=1 ;;
    exact) [ "$got" -eq "$want" ] && ok=1 ;;
  esac
  if [ "$ok" = 1 ]; then
    printf '  %-34s %-8s %-3s got %-3s ✓  %s\n' "$label" "$mode" "$want" "$got" "$why"
    pass=$((pass+1))
  else
    printf '  %-34s %-8s %-3s got %-3s ✗  %s\n' "$label" "$mode" "$want" "$got" "$why"
    fail=$((fail+1))
  fi
}

# ❗ `exact`, NEVER `min`. `min 3` passes with MiniBrowser present, which is the
# exact situation that went unnoticed — the failure to catch is an ADDITION, so
# the bound has to be an upper one. `exact` also catches a REMOVAL, where the
# symptom is otherwise a webview that never appears with no clue why.
# ⚠ An upstream WebKit release adding a legitimate fourth helper WILL fail this,
# and that is correct: shipping a new executable inside the bundle should be a
# decision somebody makes, not something a base-image bump does quietly.
# ⚠ `-maxdepth 1` deliberately: injected-bundle/ holds a .so that is not an exec
# target, and counting it would make the number describe two kinds of thing.
check_count 'webkit helper executables' exact 3 \
  "$(find "$LX" -maxdepth 1 -type f -executable | wc -l)" \
  'the dir WebKit execs helpers from, and lm-relocate copies WHOLE to the user cache'

echo
echo "**$pass passed / $fail failed.**"
[ "$fail" -eq 0 ] || exit 1
