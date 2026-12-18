#!/usr/bin/env bash
# Perturbation harness for `lm-sync` — the writer path, 02 §7 steps 4-6.
#
# WHY THIS CRATE NEEDS IT. `lm-sync` is thin, and every line of it is a
# CONVERSION between crates that deliberately do not know about each other.
# Conversions are where things go wrong quietly:
#
#   * `date_received` taken from the `Date:` header instead of INTERNALDATE
#     looks completely normal, and lets a SENDER choose where their mail sorts;
#   * a flag bit in the wrong position breaks every unread count in the
#     application, with nothing to indicate it — 06 §3.2's `idx_msg_unread` is
#     `WHERE (flags & 1) = 0`;
#   * `\Recent` stored as a message flag turns a per-session fact permanent;
#   * an off-by-one in the civil-date arithmetic sorts a message into the wrong
#     day and nothing anywhere complains.
#
# None of those produces an error. All of them produce a plausible mailbox.
#
# ⚠️ Same rules as `perturb-imap.sh`: `0 passed; 1 failed` summed ACROSS TEST
# TARGETS plus a specific message; a filter matching no test is its own verdict;
# and `restore()` touches, because `cp -a` preserves mtime and cargo would
# otherwise run the previous row's mutation.
#
# Run it INSIDE the build container, from the repo root:
#
#   docker run --rm -v "$PWD:/work" -w /work lm-mail/build-base:22.04 \
#     bash packaging/perturb-sync.sh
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
#     bash packaging/harness-run.sh perturb-sync
. "$(dirname "${BASH_SOURCE[0]}")/lib/in-container.sh"
lm_require_wrapper perturb-sync
export PATH=/root/.cargo/bin:$PATH

CRATE=crates/lm-sync
[ -d "$CRATE/src" ] || { echo "FAIL: $CRATE not found — run from the repo root"; exit 1; }

BAK=$(mktemp -d)
cp -a "$CRATE" "$BAK/lm-sync"
restore() {
  rm -rf "$CRATE"
  cp -a "$BAK/lm-sync" "$CRATE"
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
  out=$(timeout $TIMEOUT cargo test -p lm-sync 2>&1); rc=$?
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

# row <id> <desc> <file> <filter> <expected> <perl-mutation>
row() {
  # ⚠ Every row, including ones that return early — this is what makes
  # "the last three rows" mean the last three rows. See lib/integrity.sh.
  integrity_row_start
  local id="$1" desc="$2" file="$3" filter="$4" expect="$5" mut="$6"
  restore
  perl -0777 -i -pe "$mut" "$CRATE/$file"
  if cmp -s "$CRATE/$file" "$BAK/lm-sync/$file"; then
    echo "| $id | $desc | \`$filter\` | **HARNESS BUG — mutation did not apply** |"
    fail=$((fail+1)); integrity_empty_row "$CRATE"; return
  fi

  local out rc
  out=$(timeout $TIMEOUT cargo test -p lm-sync "$filter" 2>&1); rc=$?

  if [ $rc -eq 124 ]; then
    echo "| $id | $desc | \`$filter\` | **HUNG — not the failure under test ✗** |"
    fail=$((fail+1)); return
  fi

  local totals totp totf
  totals=$(echo "$out" | grep -oE "[0-9]+ passed; [0-9]+ failed" \
            | awk -F"[ ;]+" "{p+=\$1; f+=\$3} END{print p+0, f+0}")
  totp=${totals%% *}; totf=${totals##* }

  if [ "$totp" = 0 ] && [ "$totf" = 0 ]; then
    echo "| $id | $desc | \`$filter\` | **HARNESS BUG — the filter matched no test** |"
    fail=$((fail+1)); integrity_empty_row "$CRATE"; return
  fi

  local ran=0 said=0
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

echo "| # | Perturbation | Check that should catch it | Result |"
echo "| --- | --- | --- | --- |"
baseline

# --- the server's clock ----------------------------------------------------

# ⚠⚠ THE ONE THAT MATTERS MOST. 04 §2.3 makes date_received the SERVER's clock
# precisely so a sender cannot choose where their mail sorts by lying in one
# line of text. Taking the header instead produces a mailbox that looks fine.
row S1 "date_received is taken from the Date: header" src/lib.rs \
  date_received_is_the_servers_clock_not_the_date_header \
  'date_received tracked the Date: header' \
  's/    let date_received = summary\n        \.internal_date\n        \.as_deref\(\)\n        \.and_then\(parse_internaldate\)\n        \.ok_or\(SkipReason::NoInternalDate\)\?;/    let date_received = {\n        let m = lm_mime::parse_message(\&raw, lm_mime::Limits::default());\n        let d = lm_ingest::from_mime(\&raw, \&m, Delivery { account_id, mailbox_ids: vec![mailbox_id], date_received: 0, remote_ids: vec![], thread_id: None, flags: 0, flag_colours: 0 }, 1 << 20);\n        d.date_sent.unwrap_or(0)\n    };/'

# ⚠ The offset is FROM UTC, so it is subtracted. The wrong sign is a two-hour
# error that looks entirely plausible in a message list.
row S2 "the timezone offset is added instead of subtracted" src/lib.rs \
  internaldate_parses_the_format_imap_actually_uses \
  'assertion' \
  's/    Some\(days_from_civil\(year, month, day\) \* 86_400 \+ hour \* 3600 \+ minute \* 60 \+ second - offset\)/    Some(days_from_civil(year, month, day) * 86_400 + hour * 3600 + minute * 60 + second + offset)/'

# ⚠ The obvious `(year - 1970) * 365 + leaps` arithmetic is wrong across
# century boundaries — 1900 was not a leap year and 2000 was. A date_received
# wrong by a day sorts the message into the wrong place, silently.
#
# ⚠⚠ The first version of this row perturbed the `era` branch — `if y >= 0 { y }
# else { y - 399 }` — and came back STILL GREEN. That branch only differs for
# NEGATIVE years, and no INTERNALDATE has one, so the mutation was a no-op
# rather than a control that failed to fire. It perturbs the century correction
# instead, which 2100 exercises: divisible by 4, not a leap year.
row S3 "the century correction is dropped from the leap-year rule" src/lib.rs \
  internaldate_parses_the_format_imap_actually_uses \
  'assertion' \
  's/    let doe = yoe \* 365 \+ yoe \/ 4 - yoe \/ 100 \+ doy;/    let doe = yoe * 365 + yoe \/ 4 + doy;/'

row S4 "the month table is off by one" src/lib.rs \
  internaldate_parses_the_format_imap_actually_uses \
  'assertion' \
  's/        \.map\(\|i\| i as i64 \+ 1\)\?;/        .map(|i| i as i64)?;/'

# --- 06 §3.2's bitfield ----------------------------------------------------

# ⚠⚠ `idx_msg_unread` is `WHERE (flags & 1) = 0`. Moving \Seen off bit 0 breaks
# every unread count in the application and nothing reports it.
row S5 "the \\\\Seen bit moves off bit 0" src/lib.rs \
  flags_reach_the_bitfield_and_recent_does_not \
  'assertion' \
  's/    pub const SEEN: i64 = 1 << 0;\n    pub const ANSWERED: i64 = 1 << 1;/    pub const SEEN: i64 = 1 << 1;\n    pub const ANSWERED: i64 = 1 << 0;/'

# ⚠ \Recent is a PER-SESSION property, not a property of the message. Storing
# it makes a transient fact permanent.
row S6 "\\\\Recent is stored as a message flag" src/lib.rs \
  flags_reach_the_bitfield_and_recent_does_not \
  'must not become a stored flag' \
  's/(\s+)"(.{2})seen" => SEEN,/$1"$2recent" => SEEN,\n$1"$2seen" => SEEN,/'

# --- threading and the store ------------------------------------------------

# ⚠ Threading runs over the CLOSURE of what was written, not the batch: a reply
# whose parent is already stored has to be able to join that parent's thread,
# and a batch-only view cannot see it.
row S7 "threading runs over the batch instead of its closure" src/lib.rs \
  the_reply_is_threaded_with_its_parent \
  'nothing was threaded' \
  's/    let closure = lm_ingest::threading_closure\(conn, &out\.message_ids\)\?;\n    out\.threads_written = lm_ingest::thread_messages\(conn, &closure\)\?;/    out.threads_written = 0;/'

# ⚠ A message with no whole body is SKIPPED, not stored empty. Storing it would
# put a row in the list with no content and no explanation.
# ⚠ The expected string moved 2026-08-19 when a fourth message joined the
# recorded corpus and the assertion became "three of four". A harness row keyed
# on an assertion MESSAGE is re-anchored by any edit to that message — the same
# hazard as a reflowed source pattern, and it scores RED-WRONG-REASON rather
# than green, which is the check doing its job.
row S8 "a message with no body is stored empty instead of skipped" src/lib.rs \
  a_message_with_no_body_is_skipped_and_named \
  'three of four should store' \
  's/    let raw = body\.whole\.clone\(\)\.ok_or\(SkipReason::NoWholeBody\)\?;/    let raw = body.whole.clone().unwrap_or_default();/'

# --- the engine loop -------------------------------------------------------
#
# ⚠ The expected strings below are matched with `grep -qF` — FIXED strings. A
# `.` written as a wildcard for `§` or an apostrophe is matched literally and
# scores RED-WRONG-REASON against a control that fired perfectly. That happened
# to E2 and E6 on the first run of these rows.
#
# ⚠ These target src/engine.rs, not src/lib.rs. The harness restores the whole
# crate directory and touches afterwards, so a second mutated file needs no
# change to the machinery — but note that any edit to engine.rs can re-anchor
# these patterns exactly as a rustfmt reflow re-anchored perturb-ingest P29.

# ⚠⚠ THE ONE THAT WAS A REAL DEFECT. `choose` ended in `.min(self.idle_ceiling)`
# when this module was first written, which capped every wait at 60 s: a
# fifteen-minute backoff became fifteen wake-ups that each found the breaker
# still open and slept again. The loop LOOKED like it was sleeping on 02 §8's
# ladder and was sleeping on a constant, and both eventually retry at roughly
# the right time — only an assertion on the durations asked for separates them.
row E1 "the idle ceiling clamps the backoff instead of being its fallback" src/engine.rs \
  the_backoff_ladder_is_02_8s_and_the_loop_actually_sleeps_on_it \
  'NOT wrapping back to 30' \
  's/\.min\(\)\n                    \.unwrap_or\(self\.idle_ceiling\);/.min()\n                    .unwrap_or(self.idle_ceiling)\n                    .min(self.idle_ceiling);/'

# ⚠⚠ A setup error must not become a backoff. A missing credential fails every
# pass and will still be missing in fifteen minutes; the breaker cannot clear it
# and would present it as "my mail is slow" rather than as the configuration
# error it is.
row E2 "every fault counts against the breaker, not just the server's" src/engine.rs \
  a_non_server_fault_never_opens_the_breaker \
  'credential fault tripped 02' \
  's/                if fault\.server_fault \{\n                    rt\.breaker\.on_failure\(now\);\n                \} else \{/                if true \{\n                    rt.breaker.on_failure(now);\n                \} else \{/'

# ⚠⚠ ...and the mirror image, which is the subtler half. Treating a non-server
# fault as a success releases a backoff earned by real connection failures,
# because every pass then "succeeds" at failing early and the backoff never
# holds.
row E3 "a non-server fault is treated as a success and clears the backoff" src/engine.rs \
  a_non_server_fault_does_not_clear_an_existing_backoff \
  'neither open, clear, nor restart' \
  's/                if fault\.server_fault \{\n                    rt\.breaker\.on_failure\(now\);\n                \} else \{/                if fault.server_fault \{\n                    rt.breaker.on_failure(now);\n                \} else \{\n                    rt.breaker.on_success();/'

# ⚠⚠ 02 §8's "running only when the queue is otherwise idle" is a property of
# the WHOLE queue. Computed per account, backfill for one account runs while
# another has an interactive fetch waiting — precisely the case the rule exists
# to prevent, and the one a per-account view cannot see.
row E4 "the idle gate is computed per account instead of across all of them" src/engine.rs \
  backfill_is_withheld_while_a_blocked_account_still_has_work \
  'the idle gate did not fire' \
  's/    fn queue_is_idle\(&self\) -> bool \{/    fn queue_is_idle(\&self) -> bool \{\n        return true;/'

# ⚠ An interval means "at most this long between polls", not "this many polls".
# Getting it wrong does not present as a burst — coalescing hides that — it
# leaves next_due permanently BEHIND now, so enqueue_due fires every iteration,
# choose computes a zero wait, and the loop spins at full speed doing nothing.
row E5 "a missed interval is carried forward so next_due drifts behind now" src/engine.rs \
  a_missed_interval_owes_one_round_not_a_burst_of_catch_up_rounds \
  'next_due is behind' \
  's/            rt\.next_due = now \+ rt\.interval;/            rt.next_due += rt.interval;/'

# ⚠ Reconfiguring must not rebuild an account that is already present:
# adding one account would then clear every other account's backoff, so
# opening Settings retries everything at once.
row E6 "configure rebuilds an account that is already present" src/engine.rs \
  reconfiguring_keeps_an_existing_accounts_backoff \
  'adding account 2 cleared account 1' \
  's/            match self\.accounts\.get_mut\(&p\.account_id\) \{\n                Some\(rt\) => \{/            match None::<\&mut Runtime> \{\n                Some(rt) => \{/'

# ⚠⚠ A refused UIDVALIDITY change is an outcome, not a failure. The server did
# nothing wrong and will refuse identically after any backoff.
row E7 "a refused UIDVALIDITY change is counted as a breaker failure" src/engine.rs \
  a_refused_uidvalidity_change_is_counted_but_does_not_open_the_breaker \
  'three refusals opened 02' \
  's/            Ok\(report\) => \{\n                rt\.breaker\.on_success\(\);/            Ok(report) => \{\n                if report.refused \{ rt.breaker.on_failure(now); \} else \{ rt.breaker.on_success(); \}/'

# ⚠⚠ THE `Command::Outbound` ARM, WHICH HAD NO TEST AT ALL UNTIL 2026-09-07.
# `engine.rs`'s own header had recorded `Priority::Outbound` as a priority with
# no producer; when one arrived in `lm-app` on 2026-09-04 the arm receiving it
# was still never exercised, because the producer is a global-singleton channel
# send and nothing could reach it from below.
#
# ❗ TWO ROWS, NOT ONE, AND THE SECOND IS THE POINT. E8 alone is satisfied by
# ANY priority above `Periodic` — including `Interactive`, which would let a
# background drain preempt the thing a person is actually waiting for. One row
# pins the floor and the other pins the ceiling; either alone leaves the arm
# free to be wrong in the direction the other watches.
row E8 "a queued write is scheduled at the polling priority" src/engine.rs \
  an_outbound_command_outranks_a_periodic_poll \
  'the mailbox with queued writes is promoted ahead of the ordinary poll' \
  's/Command::Outbound\(t\) => self\.enqueue\(t, Priority::Outbound\)/Command::Outbound(t) => self.enqueue(t, Priority::Periodic)/'

row E9 "a queued write preempts the user's own refresh" src/engine.rs \
  a_users_refresh_still_outranks_an_outbound_drain \
  'the interactive refresh runs before the queued writes' \
  's/Command::Outbound\(t\) => self\.enqueue\(t, Priority::Outbound\)/Command::Outbound(t) => self.enqueue(t, Priority::Interactive)/'

# --- mailbox discovery -----------------------------------------------------
#
# ⚠ Until 2026-08-20 NOTHING in the product wrote a mailboxes row, so a real
# account resolved no watched path and stored nothing with no error. These rows
# guard the rules that make the write safe to repeat.

# ⚠⚠ THE MOST EXPENSIVE ONE IF IT REGRESSES. Discovery runs on every pass. If
# the upsert rewrites the row's sync state, uid_validity/uid_next go NULL,
# `load_state` reports "never synced", and the account re-fetches every message
# in the mailbox on every launch — with no error anywhere.
row M1 "the discovery upsert also rewrites the mailbox's sync state" src/mailbox.rs \
  rediscovery_does_not_reset_the_mailboxs_sync_state \
  'discovery reset the mailbox' \
  's/              name        = excluded\.name,/              name        = excluded.name,\n              uid_validity = NULL, uid_next = NULL, highest_modseq = NULL,/'

# ⚠⚠ 04 §2.2: "The user's assignment always wins and is never overwritten by a
# later detection pass." Without the CASE, the user's Sent folder moves back
# every time the app starts.
row M2 "a rediscovery overwrites the user's own role assignment" src/mailbox.rs \
  a_user_assigned_role_survives_rediscovery \
  "overwrote the user's own role" \
  's/              role        = CASE WHEN mailboxes\.role_source = .user.\n                                 THEN mailboxes\.role ELSE excluded\.role END,/              role        = excluded.role,/'

# ⚠⚠ The path is the WIRE form and the leaf is decoded. Storing the decoded name
# as the path makes every non-ASCII mailbox unopenable while looking perfectly
# correct in the sidebar.
row M3 "the decoded name is stored as the path" src/mailbox.rs \
  the_path_stays_on_the_wire_and_only_the_leaf_is_decoded \
  'the path was decoded' \
  's/            path: path\.to_string\(\),/            path: decoded.clone(),/'

# ⚠ A \Noselect node stored as an ordinary mailbox is a sidebar folder that
# fails to open, and the failure reads as a sync bug rather than as a mailbox
# that was never selectable.
row M4 "a \\\\Noselect hierarchy node is stored as a real mailbox" src/mailbox.rs \
  a_noselect_node_is_skipped_and_named \
  'assertion failed' \
  's/            \.any\(\|a\| a\.eq_ignore_ascii_case\("..Noselect"\)\)/            .any(|_a| false)/'

# --- 04 §2.3's OTHER half: flags and expunges on mail we ALREADY have -------
#
# ⚠⚠ WHY THESE MATTER MORE THAN THEY LOOK. Every row above is about mail
# ARRIVING. Until 2026-08-20 that was the only thing `apply` could do:
# `select.vanished` was ignored and `messages.flags` was never rewritten on a
# stored row, so a message read or deleted in another client never changed here
# — and NOTHING went red, because the pass succeeded and new mail kept landing.
# The failure mode of this whole feature is silence, which is precisely the
# shape a perturbation harness exists to catch.
#
# ⚠ Expected strings are matched with `grep -qF`. No apostrophes, no §, no
# brackets — see the E2/E6 note above.

# ⚠⚠ FR-2.8: "server wins for flags on divergence". An OR can only ever ADD
# bits, so a message marked read on another device could never come back to
# unread — and every other assertion in the suite passes, because SETTING a
# flag works perfectly. This is the one direction replacement expresses and
# accumulation cannot.
row R1 "a flag change is OR-ed into the stored bitfield instead of replacing it" src/reconcile.rs \
  clearing_a_flag_server_side_clears_it_locally \
  'an empty FLAGS list means no flags' \
  's/UPDATE messages SET flags = \?1 WHERE id = \?2/UPDATE messages SET flags = flags | ?1 WHERE id = ?2/'

# ⚠⚠ `lm_ingest::thread_messages` computes `unread_count` ONCE, at threading
# time. Rewriting `messages.flags` afterwards without this leaves the rollup
# describing the flags a message had when it arrived — a message shown read
# beside a thread still shown bold, with nothing to say which one is lying.
row R2 "the thread unread rollup is not recomputed after a flag change" src/reconcile.rs \
  the_thread_unread_rollup_follows_a_flag_change \
  'one thread must be recounted' \
  's/    out\.threads_recounted = recount_threads\(conn, &touched\)\?;/    out.threads_recounted = 0;/'

# ⚠⚠ 06 §3.2's `idx_msg_unread` is `WHERE (flags & 1) = 0`, and this is the
# SECOND place that expression appears. S5 guards the MAPPING; this guards the
# READ-BACK, which is a different line and can go wrong on its own.
row R3 "the thread recount reads the wrong flag bit" src/reconcile.rs \
  the_thread_unread_rollup_follows_a_flag_change \
  'two of three read leaves one unread' \
  's/AND \(m\.flags & 1\) = 0\)/AND (m.flags \& 2) = 0)/'

# ⚠⚠ THE UID SPACE IS PER MAILBOX. Dropping the mailbox from the lookup marks a
# message in some OTHER folder read, and both folders look plausible afterwards.
row R4 "the flag lookup is not scoped to the mailbox the UID belongs to" src/reconcile.rs \
  flags_do_not_cross_mailboxes \
  'the UID must resolve inside its own mailbox' \
  's/WHERE mailbox_id = \?1 AND uid = \?2"/WHERE (mailbox_id = ?1 OR 1 = 1) AND uid = ?2"/'

# ⚠⚠ ORDER IS LOAD-BEARING. `message_mailboxes` is reached THROUGH
# `message_remote_ids` — the UID is only in the latter. Deleting the remote-id
# rows first leaves the subquery matching nothing, so the memberships stay: a
# mailbox that keeps showing mail the server expunged, with the UID mapping
# already gone so the next pass cannot notice either.
row R5 "the UID mapping is deleted before the membership it is needed to find" src/reconcile.rs \
  a_vanished_uid_leaves_the_mailbox_and_takes_its_uid_mapping_with_it \
  'one membership must be removed' \
  's/        out\.unfiled \+= unfile\.execute\(p\)\?;\n        forget\.execute\(p\)\?;/        forget.execute(p)?;\n        out.unfiled += unfile.execute(p)?;/'

# ⚠⚠ The whole track, from the driver end: a pass that fetches nothing must
# still reconcile. Skipping it is exactly the state this session started in, and
# it produces no error anywhere.
row R6 "a pass applies new mail and skips the reconciliation" src/driver.rs \
  a_flag_set_on_the_server_reaches_a_message_the_store_already_had \
  'the reconciliation must run on a pass that fetched nothing' \
  's/        reconciled = crate::reconcile::apply_flags\(conn, mbid, &pass\.flag_changes\)\?;/        reconciled = crate::reconcile::Reconciled::default();/'

# ⚠⚠ R7 IS RETIRED, NOT DELETED QUIETLY. It read "a refused UIDVALIDITY change
# reconciles anyway" and guarded the early return that refused a reset outright.
# 04 §2.3 step 2 is CARRIED OUT as of 2026-08-20, so there is no refusal branch
# for it to mutate — the row scored "mutation did not apply", which is the `cmp`
# guard reporting a premise that no longer exists rather than a control that
# stopped firing. The property it defended — a reset pass must reconcile
# NOTHING, because every UID in it names the old validity — is now Z8.


# ⚠⚠ INSERT BEFORE RECONCILE. A QRESYNC SELECT volunteers FETCH FLAGS for
# everything changed since the stored modseq, INCLUDING UIDs the same pass is
# about to insert. Reconciling first resolves those through rows that do not
# exist yet, so every one scores flags_unknown and the message keeps whatever
# the envelope pass carried.
row R8 "the reconciliation runs before the messages it names are inserted" src/driver.rs \
  a_flag_volunteered_for_a_uid_arriving_in_the_same_pass_still_lands \
  'the UID must resolve' \
  's/    let applied = crate::apply\(conn, blobs, account_id, mbid, pass, now, dedupe\)\?;/    let early = crate::reconcile::apply_flags(conn, mbid, \&pass.flag_changes)?;\n    let applied = crate::apply(conn, blobs, account_id, mbid, pass, now, dedupe)?;/ or die; s/        reconciled = crate::reconcile::apply_flags\(conn, mbid, &pass\.flag_changes\)\?;/        reconciled = early;/ or die'

# --- 04 §2.3's rate limit, and the stamp that arms it ----------------------

# ⚠⚠ NULL IS DUE. Treating "never scanned" as "recently scanned" means a fresh
# account never sweeps for deletions at all — and every observable behaviour is
# correct, because new mail still arrives.
row T1 "a mailbox that has never been scanned is treated as recently scanned" src/driver.rs \
  a_mailbox_never_scanned_is_due \
  'a NULL stamp means never scanned' \
  's/    Ok\(match last \{\n        None => true,/    Ok(match last {\n        None => false,/'

# ⚠ 04 §2.3: once per 15 min per mailbox "because it is expensive". Removing the
# limit puts a full UID SEARCH ALL on every poll of every mailbox — on the
# engine 30-second floor, roughly the worst thing this client could do to a
# server, and nothing in the app would look wrong.
row T2 "the fifteen-minute rate limit is dropped and every pass scans" src/driver.rs \
  the_scan_is_rate_limited_to_fifteen_minutes \
  'one second short of the interval must NOT scan' \
  's/        Some\(t\) => now\.saturating_sub\(t\) >= UID_SCAN_INTERVAL_SECS,/        Some(_t) => true,/'

# ⚠⚠ A SCAN THAT COULD NOT BE BELIEVED MUST NOT ARM THE RATE LIMIT. Stamping on
# Unavailable buys a server that answers badly fifteen minutes of silence — the
# mailbox keeps showing expunged mail and the one thing that could notice is
# switched off by the failure itself.
row T3 "the rate limit is stamped even when the scan was refused" src/driver.rs \
  only_a_believed_scan_stamps_the_rate_limit \
  'wrong stamp after a' \
  's/    if pass\.reconcile\.vanished_source == lm_imap::VanishedSource::UidScan \{/    if pass.reconcile.vanished_source != lm_imap::VanishedSource::FirstSync {/'

# ⚠⚠ THE DECIDED SET, NOT THE RAW ONE. A scan-derived expunge never appears in a
# VANISHED response, so a driver reading `select.vanished` applies the QRESYNC
# path and silently does nothing on every server that needs the scan — which is
# every server without QRESYNC, Gmail included.
row T4 "the driver applies the raw VANISHED field instead of the decided set" src/driver.rs \
  a_scan_derived_vanished_set_is_applied_even_though_select_said_nothing \
  'the scan result must be applied' \
  's/    let vanished = crate::reconcile::apply_vanished\(conn, mbid, &pass\.vanished\)\?;/    let vanished = crate::reconcile::apply_vanished(conn, mbid, \&pass.select.vanished)?;/'

# --- the OAuth credential check, which runs BEFORE the socket --------------

# ⚠⚠ THERE IS NO REFRESH YET, so an expired token is a doomed sign-in. On the
# engine retry ladder that is a LOOP of them against a provider that counts
# failed authentications — which is how a rate-limit or a lockout is earned,
# with the app showing nothing but "authentication failed".
row Y1 "an expired OAuth token is sent to the server instead of refused" src/driver.rs \
  an_expired_oauth_token_is_refused_by_name_rather_than_sent \
  'expected a credential refusal' \
  's/                if \*expires_at <= now \{/                if false {/'

# ⚠ The boundary, from the other side. A check that refuses every OAuth account
# also passes the expired-token test — which is exactly the state this code was
# in before the mechanism landed.
row Y2 "the expiry comparison is inverted and refuses live tokens" src/driver.rs \
  a_live_oauth_token_gets_past_the_credential_check_and_reaches_the_socket \
  'a live token must reach the socket' \
  's/                if \*expires_at <= now \{/                if *expires_at > now {/'

# --- 10 §2.3's Auth::Expired ------------------------------------------------
#
# ⚠⚠ THE FAILURE MODES HERE ARE OPPOSITE AND BOTH ARE QUIET. Marking too
# EAGERLY takes a working account out of the rotation until somebody notices;
# marking too LATE (or not at all) asks a provider to reject a dead grant once
# per interval, for ever, which is the lockout the clause forbids. Neither shows
# up as an error in the app.

# ⚠⚠ FIRST FAILURE WINS. Overwriting on every later pass makes "expired since"
# creep forward for ever, so a user deciding whether to act is always told the
# problem started moments ago.
row A1 "the expiry timestamp is overwritten on every later failure" src/account.rs \
  a_second_failure_does_not_move_the_timestamp_forward \
  'the first failure is when it broke' \
  's/        if state\.auth_expired_at\.is_none\(\) \{\n            state\.auth_expired_at = Some\(at\);\n        \}/        state.auth_expired_at = Some(at);/'

# ⚠ Clearing must take `last_error` with it, or an account that now works keeps
# a stale explanation beside it — the same stale-claim shape this tree keeps
# finding in module headers.
row A2 "re-consent clears the marker but leaves the stale reason" src/account.rs \
  re_consent_clears_the_marker_and_the_reason \
  'assertion' \
  's/        state\.auth_expired_at = None;\n        state\.last_error = None;/        state.auth_expired_at = None;/'

# ⚠⚠ The engine reads this to decide whether to poll AT ALL. A predicate stuck
# at false puts a dead account back in the rotation and the lockout loop
# resumes, silently.
row A3 "needs_reconsent always answers false" src/account.rs \
  a_marked_account_reports_that_it_needs_reconsent \
  'the engine reads this to decide whether to poll at all' \
  's/    pub fn needs_reconsent\(&self\) -> bool \{\n        self\.state\.auth_expired_at\.is_some\(\)\n    \}/    pub fn needs_reconsent(\&self) -> bool {\n        false\n    }/'

# ⚠ The expiry MIRROR must survive the marker, or a refresh that becomes
# possible again cannot be planned.
row A4 "marking an account destroys the expiry mirror beside it" src/account.rs \
  marking_preserves_the_expiry_mirror_beside_it \
  'assertion' \
  's/        if state\.auth_expired_at\.is_none\(\) \{/        state.token_expires_at = None;\n        if state.auth_expired_at.is_none() {/'

# ⚠⚠ ONLY `NeedsReconsent` may mark. Marking on ANY credential failure means a
# locked keyring or a D-Bus hiccup takes a working account out of the rotation
# until somebody notices — the opposite failure, equally quiet.
row A5 "any credential failure marks the account, not just a permanent one" src/driver.rs \
  a_transient_credential_failure_does_not_mark_the_account \
  'a locked keyring must not take an account out of the rotation' \
  's/            if let CredentialError::NeedsReconsent\(reason\) = &e \{/            if let CredentialError::Unavailable(reason) | CredentialError::NeedsReconsent(reason) = \&e {/'

# --- 04 §2.3 step 2: a mailbox recreated server-side ------------------------
#
# ⚠⚠ THIS WAS A PERMANENT REFUSAL FOR THREE SESSIONS, and the refusal was right:
# applying a reset without dropping the local UIDs first inserts a SECOND COPY
# of every message in the mailbox. The rows below are what make dropping them
# safe enough to do.

# ⚠⚠ THE DEDUPE KEY IS A SECURITY PROPERTY, NOT AN OPTIMISATION DETAIL. A
# Message-ID is chosen by the SENDER. Keyed on it alone, an attacker who knows
# an id a legitimate message will carry — mailing lists generate predictable
# ones — can deliver one first and have the real message deduped away after the
# next reset. Silently, on a message the user was supposed to read.
row Z1 "the reset dedupe keys on Message-ID alone" src/reset.rs \
  a_matching_message_id_with_a_different_date_or_size_is_not_a_match \
  'a different INTERNALDATE is a different message' \
  's/          WHERE account_id = \?1 AND message_id_hdr = \?2\n            AND date_received = \?3 AND size_bytes = \?4/          WHERE account_id = ?1 AND message_id_hdr = ?2\n            AND (?3 IS NOT NULL) AND (?4 IS NOT NULL)/'

# ⚠ A message with no Message-ID has no identity to match on. Matching those
# together collapses every anonymous message sharing a date and size onto one
# row — which for a mailing list digest is most of them.
row Z2 "a message with no Message-ID is matched anyway" src/reset.rs \
  a_message_with_no_message_id_never_matches \
  'an empty Message-ID is not an identity' \
  's/    let Some\(mid\) = message_id_hdr\.filter\(\|m\| !m\.is_empty\(\)\) else \{\n        return Ok\(None\);\n    \};/    let mid = message_id_hdr.unwrap_or("");/'

# ⚠⚠ THE SAME MESSAGE IN TWO ACCOUNTS IS TWO MESSAGES. They have different
# flags and different mailboxes, and collapsing them makes one account's reset
# re-file the other account's rows.
row Z3 "the reset dedupe matches across accounts" src/reset.rs \
  a_match_does_not_cross_accounts \
  'assertion' \
  's/          WHERE account_id = \?1 AND message_id_hdr = \?2/          WHERE (account_id = ?1 OR 1 = 1) AND message_id_hdr = ?2/'

# ⚠⚠ THE BODIES ARE WHAT STEP 2 PRESERVES. Deleting the messages here throws
# away exactly what the clause exists to keep, and the re-sync then downloads
# the whole mailbox again — silently, because the result still looks right.
row Z4 "dropping local UIDs deletes the messages too" src/reset.rs \
  dropping_local_uids_keeps_the_messages_themselves \
  'deleting here would throw away what step 2 preserves' \
  's/    let remote_ids = conn\.execute\(/    conn.execute("DELETE FROM messages WHERE id IN (SELECT message_id FROM message_remote_ids WHERE mailbox_id = ?1)", [mailbox_id])?;\n    let remote_ids = conn.execute(/'

# ⚠ Another mailbox'"'"'s UIDs must survive. A drop that is not scoped takes the
# whole account'"'"'s mail out of every folder it is in.
row Z5 "the drop is not scoped to the mailbox" src/reset.rs \
  dropping_local_uids_clears_one_mailbox_and_leaves_the_other \
  'only this mailbox may be dropped' \
  's/        "DELETE FROM message_remote_ids WHERE mailbox_id = \?1",\n        \[mailbox_id\],/        "DELETE FROM message_remote_ids WHERE (mailbox_id = ?1 OR 1 = 1)",\n        [mailbox_id],/'

# ⚠ The ordering columns are copied from `messages` on relink. Left NULL the
# message sorts at one end of every list with nothing to say why.
row Z6 "relinking leaves the ordering columns NULL" src/reset.rs \
  relinking_copies_the_ordering_columns \
  'assertion' \
  's/         SELECT \?1, \?2, sender_sort_key_a, sender_sort_key_b, sender_display, \?3\n           FROM messages WHERE id = \?1/         SELECT ?1, ?2, NULL, NULL, NULL, ?3 FROM messages WHERE id = ?1/'

# ⚠⚠ DEDUPE IS RESET-ONLY. On an incremental pass every UID is above uidnext, so
# a matching envelope means a genuinely duplicated delivery the user is entitled
# to see twice. Always-on dedupe SUPPRESSES a real message.
row Z7 "the reset dedupe is applied to every pass" src/lib.rs \
  an_identical_second_delivery_is_stored_twice_when_dedupe_is_off \
  'must be stored, not collapsed onto the first' \
  's/        if dedupe == reset::Dedupe::AfterReset \{/        if true {/'

# ⚠⚠ A RESET PASS MUST RECONCILE NOTHING — every UID in it is stated against the
# OLD uidvalidity.
row Z8 "a reset pass reconciles the old uidvaliditys UIDs" src/driver.rs \
  a_uidvalidity_change_resets_the_mailbox_and_reconciles_nothing \
  'a reset pass must reconcile nothing' \
  's/    if !pass\.select\.reset \{/    if true {/'

# --- 02 §5's `sync:progress` — the event path ------------------------------
#
# ⚠⚠ ADDED 2026-08-21 (session 16). The event path landed with eight unit tests
# and no perturbation rows. Every rule in it is an ORDERING, and an ordering is
# invisible in the contents of the event list an implementation produces — which
# is exactly the shape that needs a control rather than an assertion.
#
# ⚠ `or die` on every mutator, as with `perturb-oauth`'s I-rows. `cmp` alone
# cannot see a partially applied multi-substitution; P2 below IS one.

# ⚠⚠ THE ORDERING THE WHOLE EVENT EXISTS FOR. Announced after the network
# instead of before it, 03 §223's `syncing` dot lights only once there is
# nothing left to report — dark for exactly the period it describes, and a first
# sync is the longest such period there is.
# ❗ Note what the check is: the RUNNER reads the recorder from inside the pass.
# A test inspecting only the final event list passes against an implementation
# that emits both phases back to back afterwards.
# ⚠⚠ THIS MUTATION'S ANCHOR BROKE ON 2026-08-28 AND THE HARNESS SAID SO. The
# `Phase::Started` emit gained a `local:` field (the second breaker), the
# substitution below stopped matching, and the row reported
# "HARNESS BUG — mutation did not apply" instead of going green.
# ❗ THAT IS `or die` EARNING ITS PLACE. Without it the substitution would have
# changed nothing, the test would have passed for the ordinary reason, and the
# row would have read RED ✓ — a control that never fired, reported as a control
# that did. Exactly the failure this file's header warns about.
# ⚠ The cost is stated rather than glossed: a mutation spelled out as literal
# source text is BRITTLE BY CONSTRUCTION, and every field added to this payload
# will break it again. That is the trade — brittle and loud beats robust and
# vague, because the failure mode of a loose regex is a mutation that quietly
# matches the wrong thing.
row P1 "the pass is not announced before the network" src/engine.rs \
  a_pass_announces_itself_before_the_network_not_after \
  'the pass should already have been announced' \
  "s/                    progress\.emit\(SyncProgress \{\n                        account_id: id,\n                        mailbox_id: job\.target\.mailbox_id,\n                        phase: Phase::Started,\n                        breaker: self\.breaker_state\(id\),\n                        local: self\.local_state\(id\),\n                    \}\);\n// or die"

# ⚠⚠ THE BREAKER IS THE STATE THE PASS PRODUCED, NOT THE ONE IT ENTERED. Read
# one line earlier, the event announcing the THIRD consecutive failure carries
# `Closed` — the sidebar goes back to looking healthy at the exact moment it
# stops being so, and every individual event still looks entirely reasonable.
# ⚠ TWO substitutions, which is why `or die` is load-bearing here rather than
# decorative: half of this mutation compiles and scores STILL GREEN.
row P2 "the breaker is read before the pass updates it" src/engine.rs \
  a_failure_carries_the_breaker_state_it_produced_not_the_one_before_it \
  'assertion' \
  "s/        let phase = match result \{/        let before = rt.breaker.state();\n        let phase = match result {/ or die; s/            phase,\n            breaker: self\.breaker_state\(id\),/            phase,\n            breaker: before,/ or die"

# ⚠⚠ 04 §2.3 step 2's refusal is NOT a failure, and the event must not make it
# one. A red dot on an account that is working teaches the user to ignore the
# dot — the same argument `account_status` makes for not lighting `error` on a
# transient `last_error`.
row P3 "a refusal is reported as a failure" src/engine.rs \
  a_refusal_is_reported_as_finished_not_failed \
  'assertion' \
  "s/                Phase::Finished \{\n                    stored: report\.stored,\n                    refused: report\.refused,\n                \}/                Phase::Failed { detail: String::new(), server_fault: false }/ or die"

# ⚠ An event that names the wrong mailbox attributes progress to the wrong row.
# The two ids are both `i64`, so this compiles and renders a plausible sidebar.
row P4 "the event carries the account id as its mailbox id" src/engine.rs \
  each_event_names_the_mailbox_its_pass_was_for \
  'assertion' \
  "s/        let mailbox_id = job\.target\.mailbox_id;/        let mailbox_id = job.target.account_id;/ or die"

# ⚠ `stored` is what the UI renders as progress. Always-zero is the failure that
# looks like a sync doing nothing while it is in fact working.
row P5 "the finished event always reports zero stored" src/engine.rs \
  a_finished_pass_reports_what_it_stored \
  'assertion' \
  "s/                    stored: report\.stored,\n                    refused: report\.refused,/                    stored: 0,\n                    refused: report.refused,/ or die"


# --- 04 §2.1's connection pool, added 2026-08-26 ----------------------------

# ⚠⚠ THE PROPERTY THE POOL EXISTS FOR. A rested connection may have been dropped
# by the server, a NAT or a suspend, and nothing about a dead socket is visible
# until something is written to it. By `lm-imap`'s rule 3 every protocol error is
# FATAL to the connection, so handing out a dead one does not cost a retry — it
# costs the whole pass. A pool that cannot tell live from dead is strictly worse
# than opening fresh every time, which is what it replaced.
row L1 "the pool hands out connections without checking they are alive" src/pool.rs \
  a_dead_rested_connection_is_replaced_not_handed_out \
  'a dead connection was handed out' \
  's/            if alive\(&mut r\.conn\) \{/            if true {/ or die'

# ⚠⚠ THE LEAK THIS DESIGN WAS RESHAPED TO PREVENT. `Lease::drop` releases the
# slot, so an error path needs no cooperation from the caller. With the earlier
# take/give_back/discard shape, one missed `discard()` on one `?` leaked a slot
# — fine for an hour, dead by the afternoon, and only on the unhappy path.
# ⚠ The expected string is `Exhausted`, not the test's own "slots leaked"
# message: with the leak planted the pool runs out on the THIRD take and the
# test dies inside the loop, before it ever reaches its assertion. Predicted
# wrong first time; the harness said RED-WRONG-REASON and was right.
row L2 "a dropped lease does not release its slot" src/pool.rs \
  repeated_failures_do_not_exhaust_the_pool \
  'Exhausted' \
  's/        self\.out\.fetch_sub\(1, Ordering::SeqCst\);/        \/* leak *\/;/ or die'

# ⚠⚠ 04 §2.1: "Interactive | Reserved slot so a user action never queues behind
# a backfill." Without it, a backfill holding every connection makes opening a
# message wait for a page of mail nobody is looking at — the application feeling
# slow precisely when someone is watching it.
row L3 "a background pass can take the reserved interactive slot" src/pool.rs \
  an_interactive_use_gets_the_reserved_slot_and_background_does_not \
  'a background use took the reserved slot' \
  's/            Use::Background => self\.max,/            Use::Background => self.max + 1,/ or die'

# ⚠⚠ GMAIL'S LIMIT IS 15 AND IT DROPS THE OLDEST CONNECTION WHEN EXCEEDED —
# silently killing whatever an IDLE loop is sitting on. 04 §2.1 says a server's
# advertised limit LOWERS our ceiling; letting it raise one turns a server's
# generosity into our own rate-limiting.
# ⚠ THE ANCHOR MOVED 2026-08-28 and the harness said so rather than scoring a
# pass: `limit_to` is now written in terms of `set_max`, so the old literal
# `self.max = self.max.min(advertised);` no longer exists and this row reported
# **HARNESS BUG — mutation did not apply**. That is `or die` earning its place
# for the second time in two sessions.
# ⚠⚠ AND IT MOVED AGAIN 2026-08-29, for the third time, when the reactive
# connection limit split the pool's ceiling into `configured` (recomputed every
# pass) and `server_limit` (learned from `NO [LIMIT]`, never widened). `limit_to`
# now clamps `configured`, and `set_max` writes `configured` and defers the
# eviction to `apply()`. Both rows reported **HARNESS BUG — mutation did not
# apply** rather than scoring a pass, which is the third time that guard has
# been the thing that noticed.
row L4 "an advertised connection limit can raise our ceiling" src/pool.rs \
  an_advertised_limit_lowers_the_ceiling_and_never_raises_it \
  'raised our ceiling' \
  's/            self\.set_max\(self\.configured\.min\(advertised\)\);/            self.set_max(advertised);/ or die'

# ⚠⚠ A PASS IS ALL-OR-NOTHING. Take the transaction away and `apply_pass` is
# back to committing its messages and then, if `reconcile` or `save_state`
# fails, leaving them behind with `uid_next` unmoved — after which `engine.rs`
# requeues the job and the retry stores every one of them a second time.
# ❗ Measured before the fix, not predicted:
#   `status=Incremental relinked=[] stored=[5,6,7,8] before=4 after=8`.
# ⚠ Two substitutions, because removing the `BEGIN` without removing the
# `COMMIT` does not compile — and a mutation that does not compile is a row that
# reports HARNESS BUG instead of the red it is here to produce.
row L6 "a pass is no longer one transaction, so a failure leaves its messages behind" src/driver.rs \
  a_pass_that_fails_before_saving_its_state_stores_nothing \
  'left its messages behind' \
  's/    let tx = conn\n        \.unchecked_transaction\(\)\n        \.map_err\(crate::SyncError::Sqlite\)\?;\n    let conn: &rusqlite::Connection = &tx;\n//; s/    tx\.commit\(\)\.map_err\(crate::SyncError::Sqlite\)\?;\n// or die'

# ⚠⚠ THE OTHER HALF, AND THEY MUST BOTH HOLD AT ONCE. `set_max` exists so a
# watcher's reservation can be GIVEN BACK — `lm_app::watch_reserve` releases it
# and the account's pool has to widen again. A `set_max` that could only lower
# would leave the account permanently a slot short, which is the exact defect
# item 2 removed, restored one level down where nothing else would catch it.
row L5 "the ceiling can only be lowered, so a released reservation never comes back" src/pool.rs \
  set_max_raises_as_well_as_lowers \
  'the slot did not come back' \
  's/        self\.configured = max\.max\(1\);/        self.configured = self.configured.min(max.max(1));/ or die'

# ---------------------------------------------------------------------------
# 04 §2.5's IDLE watcher — src/watch.rs, added 2026-08-27 with the loop itself.
#
# ⚠⚠ WHY THESE ROWS EXIST AT ALL. Every branch of the watcher is reachable
# against a fake and almost none of it is reachable against a real server:
# `Refresh` needs 29 minutes, and the DONE-on-every-branch ordering cannot be
# provoked to order. `imap-idle-live` covers what a server CAN show us — the
# arrival and the cancellation latency — and these cover what it cannot.

# ⚠⚠ IF EVERY UNTAGGED RESPONSE PUSHED, IDLE WOULD BE A POLL WITH EXTRA STEPS
# and more open sockets than polling needs. The filter is the feature.
row W1 "any untagged response counts as a mailbox change" src/watch.rs \
  an_untagged_that_is_not_a_mailbox_change_pushes_nothing \
  'a RECENT is not a mailbox change' \
  's/if untagged\.iter\(\)\.any\(lm_imap::is_mailbox_change\) \{/if !untagged.is_empty() {/ or die'

# ⚠⚠ A CONNECTION LEFT INSIDE IDLE IS OPEN, AUTHENTICATED AND DEAF. The
# `Woken` branch hands it back for reuse, so a missing DONE does not merely
# leak tidiness — it returns a socket that answers nothing.
row W2 "DONE is skipped when the wait says stop" src/watch.rs \
  done_is_sent_on_the_cancelled_branch_too \
  'DONE must follow the wait even when the wait says stop' \
  's/    let done = conn\.idle_done\(tag\);/    let done = if matches!(woke, Ok(lm_imap::Woke::Activity(_)) | Ok(lm_imap::Woke::Refresh)) { conn.idle_done(tag) } else { Ok(()) };/ or die'

# ⚠ A watcher started as the machine suspends must not open a mailbox it is
# about to abandon: on a slow server that SELECT is the round trip that
# overruns logind's InhibitDelayMaxSec.
row W3 "cancellation is not checked before the SELECT" src/watch.rs \
  cancellation_is_checked_before_the_select \
  'nothing may be sent when cancelled before the start' \
  's/    if cancelled\(\) \{\n        return Stopped::Cancelled;\n    \}\n\n    if let Err\(e\) = conn\.select_for_watch/    if let Err(e) = conn.select_for_watch/ or die'

# ⚠⚠ REPORTING THE DONE'S ERROR NAMES THE SYMPTOM, NOT THE CAUSE. A DONE
# written to an already-broken socket fails too, and the wait is what actually
# went wrong — this is the diagnosis-quality row.
row W4 "the DONE's error is reported instead of the wait's" src/watch.rs \
  a_wait_failure_wins_over_a_done_failure \
  "the wait's error must win" \
  's/        Err\(e\) => return Err\(Stopped::Failed\(e\)\),\n    \};\n    done\.map_err\(Stopped::Failed\)\?;/        Err(e) => { done.map_err(Stopped::Failed)?; return Err(Stopped::Failed(e)); }\n    };/ or die'

# ⚠ The NOOP is what discovers a socket that died during a 29-minute silence.
# Swallowing its failure re-IDLEs on a dead connection and waits another 29
# minutes to notice.
row W5 "a failed NOOP on the refresh branch is swallowed" src/watch.rs \
  a_failed_noop_on_the_refresh_branch_stops_the_watch \
  'a NOOP failure must stop the watch' \
  's/        lm_imap::Woke::Refresh => conn\.noop\(\)\.map_err\(Stopped::Failed\),/        lm_imap::Woke::Refresh => { let _ = conn.noop(); Ok(()) },/ or die'

# ⚠⚠ NOT A STYLE ROW. `poll` is the worst-case cancellation latency and the
# suspend path has InhibitDelayMaxSec to finish in. A default that crept up to
# seconds would suspend with the IDLE socket open, and the only symptom would
# be a stale connection after resume.
row W6 "the default poll interval creeps up to seconds" src/watch.rs \
  the_default_poll_is_well_under_loginds_inhibit_delay \
  'too close to the inhibit delay' \
  's/            poll: Duration::from_millis\(200\),/            poll: Duration::from_secs(3),/ or die'

echo
echo "**$pass passed / $fail failed.**"
[ "$fail" -eq 0 ] || exit 1
