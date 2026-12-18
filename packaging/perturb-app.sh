#!/usr/bin/env bash
# Perturbation harness for `lm-app`'s OAuth IPC — 03 §14 and 10 §2.3.
#
# ⚠⚠ WHY THIS CRATE FINALLY NEEDS ONE. `lm-app` went eight sessions without a
# harness because it was a shell: a window, a menu, some commands. It is not
# that any more. `oauth_ipc` sends an AUTHORIZATION CODE to a token endpoint,
# picks that endpoint from a host it was handed, and decides — in a fixed order
# — whether to open a browser at all.
#
# TWO OF ITS THREE RULES ARE ABOUT WHAT MUST NOT HAPPEN:
#
#   * no browser when the provider is unknown — otherwise a lookalike host
#     sends the user to a consent screen for somebody else's application;
#   * no browser when no client id is registered — otherwise the user completes
#     a consent flow that can only end in `invalid_client`;
#   * and `state` is checked BEFORE the code is taken, because taking the code
#     first has already accepted one delivered by whoever sent the request.
#
# ⚠⚠ A RULE ABOUT WHAT MUST NOT HAPPEN IS UNOBSERVABLE FROM A RETURN VALUE.
# `sign_in_with` takes the browser opener as an argument for exactly that
# reason, and the rows below are the only thing that has ever made those checks
# fire.
#
# ⚠ Same rules as the other harnesses: totals summed ACROSS test targets, a
# filter matching no test is its own verdict, `restore()` touches.
#
# ⚠⚠ NEEDS `--network host` AND THE CARGO VOLUME — `lm-app` pulls `lm-policy`'s
# reqwest, and those crates are not baked into the build image. Without them
# cargo HANGS with no error and no `rustc` process.
#
#   docker run --rm --network host -v "$PWD:/work" -v lm-mail-cargo:/root/.cargo-reg \
#     -w /work -e CARGO_HOME=/root/.cargo-reg lm-mail/build-base:22.04 \
#     bash packaging/perturb-app.sh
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
#     bash packaging/harness-run.sh perturb-app
. "$(dirname "${BASH_SOURCE[0]}")/lib/in-container.sh"
lm_require_wrapper perturb-app
export PATH=/root/.cargo/bin:$PATH

CRATE=crates/lm-app
[ -d "$CRATE/src" ] || { echo "FAIL: $CRATE not found — run from the repo root"; exit 1; }

BAK=$(mktemp -d)
cp -a "$CRATE" "$BAK/lm-app"
restore() {
  rm -rf "$CRATE"
  cp -a "$BAK/lm-app" "$CRATE"
  find "$CRATE" -type f -exec touch {} +
}
trap 'restore; rm -rf "$BAK"' EXIT

# ⚠ The consecutive-empty-row integrity check — see the header of the file it
# sources. This harness is the one the check was written FOR: on 2026-08-26 a
# killed process group left `crates/lm-app` deleted and this script reported
# `**11 passed / 14 failed**` about a subject that no longer existed.
. "$(dirname "${BASH_SOURCE[0]}")/lib/integrity.sh"

pass=0; fail=0
TIMEOUT=90

baseline() {
  local out rc
  out=$(timeout $TIMEOUT cargo test -p lm-app 2>&1); rc=$?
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
  if cmp -s "$CRATE/$file" "$BAK/lm-app/$file"; then
    echo "| $id | $desc | \`$filter\` | **HARNESS BUG — mutation did not apply** |"
    fail=$((fail+1)); integrity_empty_row "$CRATE"; return
  fi

  local out rc
  out=$(timeout $TIMEOUT cargo test -p lm-app "$filter" 2>&1); rc=$?

  # ⚠⚠ ONE ROW GOES RED BY HANGING AND CAN GO RED NO OTHER WAY. `wait`'s
  # timeout is the thing under test, so removing it makes the test never
  # return — an assertion cannot catch a wait that does not end. Same handling
  # `perturb-imap` gives its two unterminated-read rows, and the same shape
  # that found `lm-mime`'s infinite loop.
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

# --- what must NOT happen ---------------------------------------------------

# ⚠⚠ A LOOKALIKE HOST MUST NOT SELECT A PROVIDER. Reordering the check so the
# browser opens first sends the user to a real Google consent screen for an
# account that is not Google's — and the refusal that follows looks identical to
# the correct one, because it IS the correct one, one step too late.
row A1 "the provider check happens after the browser is opened" src/oauth_ipc.rs \
  an_unknown_host_refuses_without_opening_a_browser \
  'must not send the user to a consent screen' \
  's/    let Some\(kind\) = lm_oauth::providers::for_imap_host\(&req\.host\) else \{/    let _ = open("https:\/\/accounts.google.com\/o\/oauth2\/v2\/auth");\n    let Some(kind) = lm_oauth::providers::for_imap_host(\&req.host) else {/'

# ⚠⚠ A CONSENT FLOW THAT CAN ONLY END IN `invalid_client` wastes the user's time
# and teaches them to distrust the error at the end of it.
row A2 "the client id is checked only after the browser is opened" src/oauth_ipc.rs \
  no_registered_client_id_refuses_without_opening_a_browser \
  'must not be opened' \
  's/    let Some\(id\) = client_id\(kind\) else \{/    let _ = open("https:\/\/accounts.google.com\/o\/oauth2\/v2\/auth");\n    let Some(id) = client_id(kind) else {/'

# ⚠⚠ STATE BEFORE CODE. Taking the code first has already accepted one delivered
# by whoever sent the request — the CSRF `state` exists to stop. ⚠ The test
# supplies a wrong state WITH a present code, because a check that only rejected
# a missing code would pass against the wrong order.
row A3 "the code is taken before the state is checked" src/oauth_ipc.rs \
  a_wrong_state_is_refused_even_when_a_code_is_present \
  'a wrong state must be refused' \
  's/    if !attempt\.state_matches\(redirect\.state\.as_deref\(\)\.unwrap_or_default\(\)\) \{/    if let Some(c) = redirect.code.clone() {\n        return Ok(c);\n    }\n    if !attempt.state_matches(redirect.state.as_deref().unwrap_or_default()) {/'

# ⚠ A state comparison that accepts anything is a sign-in that works perfectly
# and is forgeable by anything running as this user.
row A4 "the state comparison accepts any value" src/oauth_ipc.rs \
  a_wrong_state_is_refused_even_when_a_code_is_present \
  'a wrong state must be refused' \
  's/    if !attempt\.state_matches\(redirect\.state\.as_deref\(\)\.unwrap_or_default\(\)\) \{/    if false {/'

# --- what must be reported, and how -----------------------------------------

# ⚠⚠ THE USER DECLINING IS NOT A TIMEOUT AND NOT A FAILURE. `SignInRejected` is
# the variant the UI renders differently on purpose; reporting `Failed` sends
# them to debug a network they did not have a problem with.
row A5 "a declined sign-in is reported as a generic failure" src/oauth_ipc.rs \
  a_declined_sign_in_is_reported_as_a_rejection_not_a_failure \
  'expected SignInRejected' \
  's/        return Err\(SetupOutcome::SignInRejected \{\n            detail: format!\("the provider refused the sign-in: \{err\}"\),\n        \}\);/        return Err(SetupOutcome::Failed {\n            detail: format!("the provider refused the sign-in: {err}"),\n        });/'

# ⚠ The provider TOLD us what happened. Reporting a state mismatch instead hides
# it behind a scarier message the user cannot act on.
row A6 "a state mismatch is reported ahead of the providers own error" src/oauth_ipc.rs \
  a_provider_error_is_reported_before_a_state_mismatch \
  'a state mismatch must not hide it' \
  's/    if let Some\(err\) = redirect\.error \{/    if !attempt.state_matches(redirect.state.as_deref().unwrap_or_default()) {\n        return Err(SetupOutcome::Failed {\n            detail: "the sign-in came back with the wrong state and was discarded".into(),\n        });\n    }\n    if let Some(err) = redirect.error {/'

# --- the client id ----------------------------------------------------------

# ⚠⚠ GOOGLE AND MICROSOFT ARE DIFFERENT REGISTRATIONS. One shared variable
# silently sends one provider the other identifier, which is `invalid_client` on
# every sign-in against exactly one of the two.
row A7 "both providers read the same client id variable" src/oauth_ipc.rs \
  the_two_providers_read_different_variables \
  'assertion' \
  's/        Kind::Microsoft => "LM_MAIL_OAUTH_CLIENT_ID_MICROSOFT",/        Kind::Microsoft => "LM_MAIL_OAUTH_CLIENT_ID_GOOGLE",/'

# ⚠ A blank value is not a client id. Treating one as configured sends
# `client_id=` empty and turns a missing configuration into a provider error.
row A8 "a blank client id counts as configured" src/oauth_ipc.rs \
  an_unset_client_id_is_none_and_a_blank_one_is_too \
  'whitespace is not a client id' \
  's/    std::env::var\(key\)\.ok\(\)\.filter\(\|v\| !v\.trim\(\)\.is_empty\(\)\)/    std::env::var(key).ok()/'

# ⚠ The authority only. A host_of that returned the whole URL would build an
# allowlist entry matching nothing, which looks exactly like a working policy.
row A9 "host_of returns more than the authority" src/oauth_ipc.rs \
  the_host_of_a_provider_url_is_the_authority_only \
  'assertion' \
  's/        \.and_then\(\|rest\| rest\.split\(.\/.\)\.next\(\)\)/        .map(|rest| rest)/'

# --- 10 §2.3's re-consent half: the identity check --------------------------
#
# ⚠⚠ ADDED 2026-08-21 (session 16). A1-A9 are all the SIGN-IN path. The identity
# check and the re-consent ordering had tests and the rig but no control that
# had been made to fire — which HANDOFF had recorded as the largest untested
# surface in this crate.
#
# ❗ The loop this closes has no exit without it: the address on an account is
# whatever the user TYPED, the consent screen is where they choose which account
# to authorise, and nothing compared the two. Type alice@, pick bob@, and every
# later sync fails with `Auth::Expired` — which invites a re-consent, which
# reproduces it exactly.
#
# ⚠ `or die` on every mutator, as with perturb-oauth's I-rows.

# ⚠⚠ A COMPARISON THAT ACCEPTS ANYTHING REFUSES NOTHING. The provider enforces
# the token/user binding, so nothing is corrupted and no mail leaks — the whole
# value here is in WHEN the user is told and WHAT they are told.
row C1 "the identity comparison accepts any address" src/oauth_ipc.rs \
  a_mismatch_is_refused_and_names_both_addresses \
  'a different account must be refused' \
  "s/    if id\.matches\(expected_email\) \{/    if true {/ or die"

# ⚠⚠ A MISMATCH IS THE USER'S TO FIX AND MUST NOT PRESENT AS A SYSTEM FAULT.
# `Failed` reads as "the application is broken"; `SignInRejected` reads as
# "choose the other account". The remedy differs and so must the wording.
row C2 "a mismatch is reported as a system failure" src/oauth_ipc.rs \
  a_mismatch_is_user_fixable_not_a_system_failure \
  'assertion' \
  "s/    Some\(SetupOutcome::SignInRejected \{\n        \/\/ ⚠ BOTH addresses, always\./    Some(SetupOutcome::Failed {\n        \/\/ ⚠ BOTH addresses, always./ or die"

# ⚠⚠ THE CHECK FAILS OPEN ON PURPOSE. A provider is entitled to omit the claim,
# and refusing a sign-in because the CHECK could not run would break every
# account on a provider that does. Failing closed here looks safer and is the
# change that breaks Outlook.com.
row C3 "a provider that sent no identity is refused" src/oauth_ipc.rs \
  a_provider_that_sent_no_identity_is_not_refused \
  'the check must degrade, never gate' \
  "s/    let id = identity\?;/    let Some(id) = identity else { return Some(SetupOutcome::SignInRejected { detail: String::new() }) };/ or die"

# ⚠⚠ PLACEMENT, ASSERTED ON THE SOURCE BECAUSE A RETURN VALUE CANNOT SHOW IT.
# Refusing AFTER `store_account` leaves a credential in the keyring for an
# account the user has just been told failed — and the account row is created
# too, so the next launch syncs it.
# ❗ This row perturbs the ORDER, which is the only thing the assertion reads.
row C4 "the identity check runs after the account is stored" src/oauth_ipc.rs \
  the_identity_check_runs_before_anything_is_stored \
  'the identity check must run BEFORE the keyring is written' \
  "s/    if let Some\(refusal\) = identity_mismatch\(exchanged\.identity\.as_ref\(\), &req\.email\) \{\n        return refusal;\n    \}\n\n    match landing \{\n        Landing::Create => store_account\(writer, req, exchanged\.record, now\),/    match landing {\n        Landing::Create => store_account(writer, req, exchanged.record, now),/ or die"

# --- the capability that gates EVERY event the app emits --------------------
#
# ⚠⚠ WHAT THIS ROW DOES AND DOES NOT PROVE, STATED PLAINLY. It guards the
# GRANT. It cannot guard the BEHAVIOUR: a denied `listen` is a runtime refusal
# inside a webview, and no unit test in this workspace can reach one — which is
# precisely why the missing grant survived `tsc`, 792 tests and 74/74 on nine
# images, and was found only by driving the rig.
# ❗ Without the grant, `App.tsx` receives NOTHING — not `sync:progress`, and not
# `lm://link-clicked`, which had been subscribed since 10 §4 layer 6 landed and
# had never once fired.
row C5 "the event-listen grant is dropped from the capability" capabilities/window-controls.json \
  the_capability_grants_the_event_listen_command \
  'the frontend cannot subscribe to ANY event without this grant' \
  's/    "core:event:allow-listen",\n// or die'

# --- 03 §9 point 2's grouped suggestions -----------------------------------

# ⚠⚠ THE ROW MIGRATION 0006 EARNED. Before it, To and Cc shared one indexed
# column and this row could not have been written: a person suggested as `cc:`
# and a person suggested as `to:` compiled to the SAME query, so swapping the
# fields changed nothing observable. Now the field a suggestion carries is the
# field it searches, and getting it wrong offers the user a pill that finds
# mail they did not ask for.
# ❗ Nothing errors. The list looks correct — right name, right address, right
# group heading — and only the results are wrong.
row C6 "a recipient is suggested with the sender's field" src/suggest.rs \
  a_person_suggests_the_field_they_were_actually_in \
  'Ada was in To, not Cc' \
  's/            items\.push\(person\(field, &display, addr\.as_deref\(\)\)\);/            items.push(person("from", \&display, addr.as_deref()));/ or die'

# ⚠⚠ A DISPLAY NAME IS ATTACKER-CONTROLLED TEXT OUT OF A MAIL HEADER. Without
# the escaping, a `%` in one person's name turns their suggestion into a
# wildcard over every message in the store — and `_` matches any character, so
# a name with an underscore quietly over-matches too.
# ⚠ The pattern is BOUND either way, so this is not injection; it is the
# LIKE metacharacter class, which binding does not neutralise.
row C7 "LIKE metacharacters in a header name are not escaped" src/suggest.rs \
  a_percent_in_a_name_is_a_character_not_a_wildcard \
  'LIKE metacharacter leaked' \
  's/if matches!\(c, .%..*?\) \{/if false {/ or die'

# ⚠ `json_each` RAISES on a value that is not JSON. `to_addrs` is a TEXT column
# and nothing in the schema forces its contents, so one bad row must not turn
# the whole suggestion list into an error — the field would simply stop
# suggesting, with no indication why.
row C8 "a malformed address column is not filtered before json_each" src/suggest.rs \
  a_malformed_address_column_does_not_break_the_list \
  'a bad row must not fail the query' \
  's/              WHERE m\.\{col\} IS NOT NULL AND json_valid\(m\.\{col\}\)/              WHERE m.{col} IS NOT NULL/ or die'

# --- 03 §9 point 5's smart mailboxes ----------------------------------------
#
# ⚠⚠ ADDED 2026-08-26. `smart.rs` shipped with six tests and NO control that
# had been made to fire. Its refusals are the interesting part: a saved search
# that matches everything is a sidebar row claiming to be a filter and is not,
# and that failure is silent — the row appears, it opens, it shows mail.

# ⚠ THE EXPECTED MESSAGE IS `expect_err`'s, NOT THE ASSERTION'S, and the first
# draft of this row got that wrong — the harness reported RED-WRONG-REASON and
# was right. With the termless check disabled, `""` is STILL refused by the
# empty-predicate branch above it, so the test survives its first two
# assertions and dies where `save` unexpectedly SUCCEEDS. The failing line is
# not the one that names the rule being broken.
#
# ⚠⚠ `from:` WITH NO VALUE IS DROPPED BY THE GRAMMAR and parses to zero terms,
# so it compiles to a query matching the whole store. This is the row that
# distinguishes "refused because empty" from "refused because useless" — the
# string is not empty, so only the termless check can catch it.
row S1 "a predicate whose every term is dropped is accepted" src/smart.rs \
  an_empty_or_termless_search_is_refused \
  'termless must refuse' \
  's/    if lm_search::parse\(predicate\)\.terms\.is_empty\(\) \{/    if false {/ or die'

# ⚠ A nameless row in the sidebar is unclickable and unremovable.
row S2 "a smart mailbox may be saved with no name" src/smart.rs \
  an_empty_or_termless_search_is_refused \
  'a name is required' \
  's/    if name\.is_empty\(\) \{/    if false {/ or die'

# ⚠⚠ "UNIQUE constraint failed: smart_mailboxes.name" IS NOT A SENTENCE FOR A
# USER. The duplicate name is the single most likely refusal — a person saves
# "Unread" twice — and it is the one the naming row has to render verbatim.
row S3 "a duplicate name reaches the UI as the SQLite error" src/smart.rs \
  a_duplicate_name_is_reported_in_words_a_user_can_act_on \
  'UNIQUE constraint failed' \
  's/        if e\.to_string\(\)\.contains\("UNIQUE"\) \{/        if false {/ or die'

# ⚠ Two reads of the same list must agree. A sidebar section that reorders
# between renders is one the user cannot build muscle memory against.
row S4 "the list order is not the section order" src/smart.rs \
  the_list_order_is_stable \
  'left == right' \
  's/ORDER BY sort_order, id/ORDER BY id DESC/ or die'

# ⚠⚠ THE DELETE IS THE DESTRUCTIVE ONE. A `remove` that drops the predicate
# from its WHERE clause deletes every saved search in the store, and the only
# visible symptom is a section that empties itself.
row S5 "remove deletes every row rather than the one asked for" src/smart.rs \
  removing_one_leaves_the_others \
  'left == right' \
  's/DELETE FROM smart_mailboxes WHERE id = \?1/DELETE FROM smart_mailboxes WHERE ?1 = ?1/ or die'

# ⚠ The round trip is the whole argument for storing the query STRING instead
# of 06 §3.7's AST: what comes back must be what the user typed, and must still
# parse into the same terms.
row S6 "the stored predicate is not the text that was saved" src/smart.rs \
  a_saved_search_comes_back_as_the_text_that_was_saved \
  'left == right' \
  's/rusqlite::params!\[name, predicate, now\]/rusqlite::params![name, name, now]/ or die'

# ⚠⚠ THIS ROW EXISTS BECAUSE THE BRANCH IT BREAKS HAD NO CONTROL AT ALL.
# Measured 2026-08-26: `if predicate.is_empty()` replaced by `if false` left
# every test in this crate green, because the termless check below it refuses
# `""` as well. The branch was not redundant — it produces a DIFFERENT sentence,
# and §9 point 5's naming row shows that sentence to the user — but nothing
# asserted which of the two came back. The test now asserts the message; this
# row is what proves that assertion can fail.
row S7 "an empty predicate is refused with the termless wording" src/smart.rs \
  an_empty_or_termless_search_is_refused \
  'an empty search must say so' \
  's/    if predicate\.is_empty\(\) \{/    if false {/ or die'

# ---------------------------------------------------------------------------
# 04 §2.1's pool ceiling as a LIVE fact — src/watch_reserve.rs and the decision
# in src/sync_engine.rs, added 2026-08-28 with the registry itself.
#
# ⚠⚠ WHY THESE ROWS EXIST. `Runner.pool_ceiling` was a launch-time constant
# applied to every account's pool, and its own comment said so: *"including one
# whose watcher thread failed to spawn or has since exited"*. That account
# polled a slot short for the life of the process to leave room for a watcher
# that did not exist, and nothing in the tree could tell — the decision was
# inline in a `Runner` nothing constructs outside a running application.
# ❗ The perturbations below were run once by hand before these rows existed.
# A perturbation run that lives only in a session's scrollback is a perturbation
# run nobody can repeat, which is the same as not having done it.

# ⚠⚠ THE DEFECT ITSELF, RESTORED. One ceiling for every account, watcher or no
# watcher. This is exactly what the code did before `watch_reserve` existed.
row R1 "the pool ceiling is global again — tightened for accounts with no watcher" src/sync_engine.rs \
  an_account_with_no_watcher_gets_the_whole_configured_ceiling \
  'held back for a watcher that does not exist' \
  's/    if crate::watch_reserve::reserved\(account_id\) \{/    if true {/ or die'

# ⚠⚠ THE RESTART RACE. `start_or_restart` does not join the old watcher threads,
# so old and new watchers for ONE account overlap by construction. Collapse the
# generation and the exiting old watcher hands back the live new one's slot — a
# release that looks correct in every log and is wrong.
row R2 "every reservation shares one generation, so an old watcher releases the new one's" src/watch_reserve.rs \
  an_old_watcher_exiting_does_not_release_the_new_ones_reservation \
  'must not hand back a slot the new one is using' \
  's/    let generation = next_generation\(\);/    let generation = 1;/ or die'

# ⚠ THE ABSENCE `lm_sync::watch` RECORDED, restored: the guard stops releasing,
# so every permanent watcher exit leaks its reservation for the life of the
# process. ⚠ A guard rather than a call at each `return` is what also covers a
# panic — the exit no explicit call can reach.
row R3 "the Drop guard releases nothing — the reservation outlives the watcher" src/watch_reserve.rs \
  a_reservation_is_held_until_it_is_dropped \
  'the guard must release on drop' \
  's/            release\(t\);/            let _ = t;/ or die'

# ⚠⚠ THE BRANCH THAT WAS LIVE AND HAD NO TEST UNTIL `reserve_then_start` was
# extracted. `spawn_all` reports a failed spawn and carries on, so the account
# kept its pool tightened for the life of the process to leave room for a
# watcher that never started. Nothing could reach it: a caller needs a policy, a
# TLS config, a credential store, a store handle and a channel just to call
# `spawn_all`, and nothing outside a running application has those.
row R4 "a watcher that failed to spawn keeps its reservation for ever" src/watcher.rs \
  a_watcher_that_never_started_gives_its_reservation_back \
  'kept its account' \
  's/            crate::watch_reserve::release\(ticket\);/            let _ = ticket;/ or die'

# ⚠ THE CONTROL FOR R4, and it is not optional: a `reserve_then_start` that
# released on BOTH arms would satisfy R4's test perfectly while handing away the
# slot of every watcher that is actually running.
row R5 "the reservation is released even when the watcher DID start" src/watcher.rs \
  a_watcher_that_started_keeps_its_reservation \
  'was given away' \
  's/        Ok\(\(\)\) => Ok\(\(\)\),/        Ok(()) => { crate::watch_reserve::release(ticket); Ok(()) },/ or die'

# --- the outbound queue drain -----------------------------------------------
#
# ⚠⚠ THESE ROWS EXIST BECAUSE `drain_account` HAD NO OFFLINE COVERAGE AT ALL
# UNTIL 2026-09-09. All four of its tests were `#[ignore]`d live rigs, so
# `cargo test` never reached it and this harness had nothing to mutate — the
# function that decides whether a pooled connection survives and whether the
# rest of an account's queue gets drained was outside the estate entirely.
# ❗ The real defect of 2026-09-07 went straight through that hole. It was
# caught by a live rig built the same day; had that rig been built a week later,
# nothing here would have said a word. Q1 and Q2 are that defect, restored.
#
# ⚠ Q1 and Q2 split it deliberately. The bug had TWO halves and one mutation
# cannot show both: it dropped a healthy connection (Q1) AND it abandoned every
# other queued operation for the account that pass (Q2). A row that only proved
# the first would leave the worse half unguarded.

# ⚠⚠ A CAPABILITY REFUSAL IS RAISED BY A LOCAL CHECK BEFORE A BYTE IS SENT, so
# the socket is pristine. Treating it like a mid-command protocol error throws
# away a connection that was never touched.
row Q1 "a capability refusal is treated as fatal to the connection" src/imap_ops.rs \
  a_capability_refusal_fails_only_its_own_row_and_the_drain_carries_on \
  'cannot have poisoned the socket' \
  's/                let unsupported = matches!\(e, lm_imap::Error::Unsupported \{ \.\. \}\);/                let unsupported = false;/ or die'

# ⚠⚠ THE WORSE HALF. One row asking for a capability the server does not have
# must not silently strand every other operation the account had queued — mail
# the user asked to move, flag or delete, dropped for a pass with no error
# anywhere that names them.
row Q2 "a capability refusal abandons the rest of the account's queue" src/imap_ops.rs \
  a_capability_refusal_fails_only_its_own_row_and_the_drain_carries_on \
  "the rest of the account's queue must still drain" \
  's/                if unsupported \{\n                    continue;\n                \}/                if unsupported {\n                    break;\n                }/ or die'

# ⚠⚠ AND THE RULE THAT STILL HOLDS, which is the other reason the fix was kept
# narrow. A write that failed mid-command leaves the socket in a state the next
# caller must not inherit; making EVERY error continue would return a poisoned
# connection to the pool.
#
# ❗❗ THE ANCHOR IS THE COMMENT ABOVE THE LINE, AND IT HAS TO BE. `drain_account`
# has TWO `healthy = false; break;` pairs — this one at sixteen spaces and the
# SELECT arm's at twenty-eight — and a pattern written with sixteen spaces
# matches the LAST SIXTEEN of the twenty-eight, so the first version of this row
# silently mutated the other arm. It scored STILL GREEN, which is the harness
# working: the row said what it perturbed and the suite disagreed.
# ⚠ That accident is also what found Q8 below. The SELECT arm had no test at
# all, and nothing would have said so.
row Q3 "a protocol error returns the connection to the pool anyway" src/imap_ops.rs \
  a_tagged_refusal_from_the_server_still_stops_the_pass \
  'unclaimed and unstamped' \
  's/the next caller must not inherit\.\n                healthy = false;\n                break;/the next caller must not inherit.\n                continue;/ or die'

# ⚠⚠ THE OTHER ARM, AND IT IS NOT THE SAME RULE WEARING A DIFFERENT HAT. A
# refused SELECT means every UID command that follows addresses the wrong
# mailbox or none — continuing past it is how a flag, a move or a delete lands
# on somebody else's message, on a UID that exists in both.
# ⚠ Anchored on TWENTY-EIGHT spaces, which is safe in the direction the leading
# whitespace grows: a longer run cannot match inside a shorter one.
row Q8 "a mailbox that would not select is stepped over instead of stopping the pass" src/imap_ops.rs \
  a_select_the_server_refuses_stops_the_pass_without_touching_the_next_row \
  'a mailbox that would not select must keep' \
  's/                            healthy = false;\n                            break;/                            continue;/ or die'

# ⚠ `Submit` belongs to `crate::submit` and goes out over SMTP on its own
# thread. Claiming it here marks it InFlight on a connection that will never
# dispatch it, and the SMTP side then skips it as somebody else's — a queued
# message that is never sent and never reported.
row Q4 "a Submit row is claimed by the IMAP drain" src/imap_ops.rs \
  a_submit_row_is_stepped_over_without_being_claimed \
  'the SMTP dispatcher must still find it unclaimed' \
  's/matches!\(op\.kind, OpKind::Submit\)/false/ or die'

# ⚠⚠ FAIL AND DEFER ARE THE DISTINCTION THE WHOLE QUEUE IS BUILT ON. A socket
# that died mid-command is not a verdict; failing it discards the user's
# operation because the network blinked.
row Q5 "a closed connection fails the row instead of deferring it" src/imap_ops.rs \
  a_socket_that_dies_mid_command_defers_the_row_instead_of_failing_it \
  'deferred rows come back' \
  's/        E::Eof => defer\("the server closed the connection"\.into\(\)\),/        E::Eof => Outcome::Fail { text: "the server closed the connection".into() },/ or die'

# ⚠ A row whose mailbox is gone names something that will never exist again.
# Leaving it InFlight strands it for ever — `requeue_in_flight` would return it
# to Pending on the next start and it would strand again.
row Q6 "an operation whose mailbox is gone is left claimed rather than failed" src/imap_ops.rs \
  an_operation_naming_a_mailbox_that_is_gone_fails_and_the_drain_continues \
  'is terminal, not a retry' \
  's/                        record\(\n                            store,\n                            id,\n                            &Outcome::Fail \{\n                                text: format!\("mailbox \{mailbox_id\} no longer exists"\),\n                            \},\n                        \);\n                        continue;/                        continue;/ or die'

# ⚠⚠ THE SELECT HAPPENS IN THE DRAIN, NOT IN `dispatch`. Every UID command
# addresses the selected mailbox, so a drain that skipped it would flag, move or
# delete a message in whatever mailbox the sync pass happened to leave selected
# — on the right UID, in the wrong mailbox, silently.
row Q7 "the mailbox is not selected before the UID command" src/imap_ops.rs \
  the_happy_path_selects_the_mailbox_then_completes_the_row \
  'a SELECT' \
  's/            if !matches!\(op\.kind, OpKind::Append \| OpKind::CreateMailbox\) \{/            if false {/ or die'

# --- conflict-aware flag writes (RFC 7162) ----------------------------------
#
# ⚠⚠ The wire half lives in `lm-imap` and is guarded by `perturb-imap` W8-W11.
# These rows guard the half that decides what a refusal MEANS, which is the part
# a reader is most likely to "simplify".

# ❗❗ THE ROW THE FEATURE EXISTS FOR. The server answered OK and changed
# nothing. Recording `Complete` is a silent lost update: the row disappears and
# the user's flag is never set, on a server that reported success.
row K1 "a refused conditional store is recorded as completed" src/imap_ops.rs \
  a_refused_conditional_store_defers_the_row_instead_of_completing_it \
  'deferred, not completed' \
  's/            Ok\(a\) if a\.conflicted => \{/            Ok(a) if false \&\& a.conflicted => {/ or die'

# ⚠ The bound must be the mailbox we are WRITING to. Hoisting the read outside
# the loop, or reading a constant, sends one mailbox modseq for every row after
# the first — and a bound that is too HIGH silently restores last-writer-wins.
row K2 "the UNCHANGEDSINCE bound is not read from the row's own mailbox" src/imap_ops.rs \
  a_flag_change_carries_unchangedsince_when_the_server_has_condstore \
  'the mailbox modseq must be the bound' \
  's/        let since = op\.mailbox_id\.and_then\(\|m\| mailbox_modseq\(store, m\)\);/        let since = Some(u64::MAX);/ or die'

# ⚠ A NULL modseq is what a server without CONDSTORE leaves behind. Turning it
# into a bound rather than None makes every conditional store succeed, which is
# the lost update arriving through the store instead of the wire.
row K3 "a missing modseq becomes a bound instead of no condition" src/imap_ops.rs \
  a_mailbox_with_no_modseq_sends_no_condition \
  'UNCHANGEDSINCE' \
  's/        \.filter\(\|v\| \*v > 0\)/        .or(Some(1))/ or die'

# ⚠⚠ THE DELIBERATE ASYMMETRY, guarded so it is not tidied into consistency.
# `Delete` is destructive intent about a message the user was looking at;
# refusing it because another client added a label would leave mail the user
# asked to remove sitting in the mailbox, and every retry would refuse again.
# ⚠ Anchored on text carrying NO BACKSLASHES. The first version matched the
# `&["\\Deleted"]` argument, and that escaping had to survive a shell
# single-quoted string on its way into a perl regex; it did not, and the row
# scored HARNESS BUG. `StoreMode::Add, None)` is unique to this arm in the
# non-test source — the SetFlags arm passes `unchanged_since`, and the only
# other match is a test further down, which perl's first-match `s///` cannot
# reach before this one.
#
# ⚠⚠ AND THIS COMMENT LIVES ABOVE THE `row` CALL, NEVER INSIDE IT. Placed
# between the backslash continuations it ended the command, `row` was invoked
# with five arguments instead of six, and the harness died with
# `$6: unbound variable` after three rows had already passed. That is the third
# hazard from this repo's own quoting list to fire in one day.
row K4 "Delete is made conditional like SetFlags" src/imap_ops.rs \
  a_delete_is_never_made_conditional \
  'Delete is unconditional' \
  's/                \.uid_store_flags\(&\[uid\], &\[(.*?)\], StoreMode::Add, None\)/                .uid_store_flags(\&[uid], \&[$1], StoreMode::Add, unchanged_since)/ or die'

# --- user-facing message actions (SetFlags, Move, Delete) -------------------

row M1 "SetFlags drops pending flag deltas when another flag is toggled offline" src/imap_ops.rs \
  flagging_then_marking_read_offline_merges_pending_flag_deltas \
  'merged SetFlags must keep Flagged alongside Seen' \
  's/    let delta = merge_pending_flag_delta\(&tx, account_id, resolved_mb, uid, &add, &remove\)\?;/    let delta = FlagDelta { add: add.iter().map(|s| s.to_string()).collect(), remove: remove.iter().map(|s| s.to_string()).collect() };/ or die'

row M2 "move_locally leaves the source mailbox row behind on archive" src/imap_ops.rs \
  archiving_moves_locally_preserves_sort_keys_updates_mailbox_threads_and_queues_move \
  'source mailbox must no longer hold archived message' \
  's/    conn\.execute\(\n        "DELETE FROM message_mailboxes WHERE message_id = \?1 AND mailbox_id = \?2",/    conn.execute(\n        "DELETE FROM message_mailboxes WHERE message_id = -999 AND mailbox_id = ?2",/ or die'

row M3 "deleting from Trash tries to Move to Trash instead of queuing Delete" src/imap_ops.rs \
  deleting_from_trash_marks_deleted_unfiles_and_queues_delete \
  'deleting from Trash must queue Delete, not Move' \
  's/        if trash_id != src_mb \{/        if true {/ or die'

row M4 "toggling Seen skips threads.unread_count recompute" src/imap_ops.rs \
  toggling_seen_updates_local_bit_and_thread_unread_count \
  'threads.unread_count must update' \
  's/    if seen\.is_some\(\) \{/    if false {/ or die'

# --- compose reply / forward / cc / bcc -------------------------------------

row D1 "ReplyAll includes self in Cc" src/compose.rs \
  reply_all_includes_other_recipients_in_cc_and_excludes_self \
  'ReplyAll Cc must include other recipients and exclude self' \
  's/                if lc == self_lc \|\| !seen\.insert\(lc\) \{/                if !seen.insert(lc) { let _ = \&self_lc;/ or die'

row D2 "build_full_message omits In-Reply-To header" src/compose.rs \
  cc_and_threading_headers_are_emitted_and_sanitized_against_crlf \
  'In-Reply-To must be emitted and sanitized' \
  's/    if let Some\(irt\) = draft\.in_reply_to\.as_deref\(\)\.and_then\(clean_msg_id\) \{/    if let Some(irt) = None::<String> { let _ = \&draft.in_reply_to;/ or die'

row D3 "build_envelope drops bcc recipients" src/compose.rs \
  bcc_reaches_smtp_envelope_and_never_appears_in_rfc5322_headers \
  'envelope must include bcc recipients' \
  's/    for addr in to\.iter\(\)\.chain\(cc\.iter\(\)\)\.chain\(bcc\.iter\(\)\) \{/    for addr in to.iter().chain(cc.iter()) { let _ = bcc;/ or die'

row D4 "enqueue_submission_held skips operations::hold" src/submit.rs \
  enqueue_submission_held_is_not_ready_until_hold_expires_and_can_be_cancelled \
  'a held submission must not be ready before the undo window expires' \
  's/    if hold > 0 && out\.coalesced_into\.is_none\(\) \{/    if false { let _ = hold;/ or die'

row D5 "cancel_submission deletes non-Submit rows" src/submit.rs \
  cancel_submission_does_not_cancel_in_flight_or_non_submit_rows \
  'cancel_submission must refuse non-Submit rows' \
  's/AND kind = \S+ AND state =/AND state =/ or die'

row D6 "multipart/alternative omits text/plain alternative" src/compose.rs \
  rich_text_produces_multipart_alternative_with_plain_and_html_and_parses_via_lm_mime \
  'multipart/alternative must include a text/plain part' \
  's/    out\.extend_from_slice\(format!\("--\{boundary\}\\r\\n"\)\.as_bytes\(\)\);\n    append_text_part\(out, "text\/plain; charset=utf-8", plain\);/    let _ = plain;/ or die'

row D7 "provider_auto_saves_sent misses Gmail" src/submit.rs \
  enqueue_sent_append_skips_gmail_and_office365_providers \
  'auto-saving provider must not queue a duplicate Sent APPEND' \
  's/h\.eq_ignore_ascii_case\("imap\.gmail\.com"\)/false/ or die'

row D8 "OpKind::Append drops structured IMAP flags" src/imap_ops.rs \
  append_structured_target_passes_flags_to_imap_append \
  'structured AppendTarget must forward IMAP flags' \
  's/\.append\(&parsed\.mailbox, &flag_refs, op\.payload\.clone\(\)\)/.append(&parsed.mailbox, &[], op.payload.clone())/ or die'

row D9 "save_attachment_to_dir ignores message_id scope" src/body.rs \
  save_attachment_sanitizes_path_traversal_and_enforces_message_scope \
  'save_attachment must enforce message_id scope' \
  's/WHERE id = \?1 AND message_id = \?2/WHERE id = ?1 AND ?2 = ?2/ or die'

row D10 "StopEvaluating allows subsequent rules to run" src/rules.rs \
  stop_evaluating_halts_subsequent_rules \
  'StopEvaluating must prevent later rules from running' \
  's/                RuleAction::StopEvaluating => \{\n                    stop = true;\n                    break;\n                \}/                RuleAction::StopEvaluating => {\n                    stop = false;\n                    break;\n                }/ or die'

row D11 "Bayes training mode auto-moves below 200 corrections" src/junk.rs \
  bayes_training_mode_does_not_auto_move_below_200_corrections \
  'training mode must not auto-move mail below 200 corrections' \
  's/training_mode: stats\.corrections < TRAINING_MIN_CORRECTIONS,/training_mode: false,/ or die'

row D12 "retry_submission requeues non-Failed rows" src/submit.rs \
  outbox_retry_requeues_only_failed_submit_rows \
  'retry_submission must only requeue Failed Submit rows and clear last_error' \
  's/WHERE id = \?1 AND kind = \x27Submit\x27 AND state = \x27Failed\x27/WHERE id = ?1 AND kind = '\''Submit'\''/ or die'

row D13 "message_imip skips organizer alignment check" src/calendar.rs \
  imip_spoof_alignment_warning_and_rsvp_preserves_sequence \
  'spoofed ORGANIZER vs From must be flagged unaligned' \
  's/    let inv = parse_imip\(&raw_ical, sender_addr\.as_deref\(\), auth_results\.as_deref\(\)\)\?;/    let _ = (\&sender_addr, \&auth_results); let inv = parse_imip(\&raw_ical, None, None)?;/ or die'

row D14 "save_event skips occurrence cache invalidation on update" src/calendar.rs \
  default_calendars_and_event_crud_roundtrip_x_props_and_invalidates_cache \
  'cache invalidation must return updated event start_utc' \
  's/"DELETE FROM occurrences WHERE event_id = \?1"/"DELETE FROM occurrences WHERE event_id = -999 AND ?1 = ?1"/ or die'

row D15 "suggest_recipients drops thread participant bonus" src/contacts.rs \
  previous_recipients_upsert_and_clear_and_ranked_suggestions_honor_thread_bonus \
  'same-thread participant must rank first above VIP' \
  's/                    in_same_thread: true,/                    in_same_thread: false,/ or die'

row D16 "AI features run even when disabled globally" src/ai.rs \
  ai_is_disabled_by_default_and_refuses_when_off \
  'must refuse when disabled' \
  's/    if !settings\.enabled \{/    if false {/ or die'

row D17 "local-only egress mode permits hosted AI profiles" src/ai.rs \
  local_only_egress_blocks_hosted_profiles_and_allows_local \
  'local-only gate must refuse hosted profile' \
  's/    if settings\.egress_mode == "local-only" && !is_local \{/    if false {/ or die'

row D18 "monthly AI spend cap is ignored pre-request" src/ai.rs \
  monthly_budget_cap_blocks_hosted_requests_pre_flight \
  'exceeded budget cap must block pre-request' \
  's/        settings\.monthly_cap_micros,\n        is_local,/        None::<i64>,\n        is_local,/ or die'

row D19 "MCP server config accepts inline plaintext secrets" src/ai.rs \
  mcp_server_config_refuses_inline_secrets_and_accepts_handles \
  'inline secret must be refused' \
  's/        validate_env_no_inline_secrets\(&map\)\?;/        let _ = &map;/ or die'

row D20 "tainted mail write executes under Auto without approval card" src/automation.rs \
  tainted_mail_automation_requires_approval_card_and_executes_with_undo \
  'tainted mail write must require approval card' \
  's/    let tainted = !message_ids\.is_empty\(\) \|\| trigger_kind == "mail" \|\| trigger_kind == "rule_action";/    let _ = (\&message_ids, \&trigger_kind); let tainted = false;/ or die'

row D21 "dry-run mutates store instead of recording would_execute" src/automation.rs \
  dry_run_records_would_execute_without_mutating_store \
  'dry-run must record would_execute without mutating store' \
  's/    if is_dry_run && is_write \{/    let _ = is_dry_run; if false \&\& is_write \{/ or die'

row D22 "expired approval card is accepted instead of rejected" src/automation.rs \
  expired_approval_is_refused_and_marks_run_denied \
  'expired approval must be refused after 10 minutes' \
  's/WHERE state = \x27pending\x27 AND expires_at <= \?1/WHERE state = \x27pending\x27 AND 1 = 0 AND expires_at <= ?1/ or die'

row D23 "audit_log retention sweep deletes rows newer than 90 days" src/automation.rs \
  audit_log_retention_enforces_90_day_floor_and_exports_jsonl_csv \
  'retention sweep must never delete rows newer than 90 days' \
  's/    let effective_days = configured_retention_days\.max\(floor\);/    let _ = floor; let effective_days = configured_retention_days;/ or die'

row D24 "automation allows mail_delete(permanent=true)" src/automation.rs \
  automation_structurally_refuses_permanent_delete_and_short_cron \
  'permanent delete must be structurally refused' \
  's/    if let Some\(reason\) = is_forbidden_invocation\(&tool_name, &args\) \{/    if let Some(reason) = { let _ = is_forbidden_invocation(\&tool_name, \&args); None::<\&str> } \{/ or die'

row D25 "re-importing mbox duplicates messages instead of skipping Message-ID" src/importer.rs \
  mbox_import_ingests_threads_blobs_and_deduplicates_on_reimport \
  're-import must deduplicate by Message-ID' \
  's/            if message_already_imported\(conn, account_id, msgid\)\? \{/            if false \&\& message_already_imported(conn, account_id, msgid)? {/ or die'

row D26 "update check ignores local-only egress mode" src/updater.rs \
  update_check_is_blocked_in_local_only_egress_mode \
  'local-only egress must block update checks' \
  's/    if settings\.egress_mode == "local-only" \{/    if false \&\& settings.egress_mode == "local-only" {/ or die'

row D27 "update payload verifier accepts mismatched SHA-256" src/updater.rs \
  update_verification_rejects_bad_sha256_or_missing_signature \
  'mismatched SHA-256 must abort update as security event' \
  's/    if !actual\.eq_ignore_ascii_case\(expected_sha256_hex\.trim\(\)\) \{/    let _ = \&actual; if false \&\& !actual.eq_ignore_ascii_case(expected_sha256_hex.trim()) {/ or die'

row D28 "uninstall deletes mail data directory without confirmation" src/updater.rs \
  uninstall_removes_desktop_entry_and_protects_data_without_confirmation \
  'uninstall must not delete data directory without explicit confirmation' \
  's/    if confirm_purge_data && data_dir\.exists\(\) \{/    let _ = confirm_purge_data; if data_dir.exists() {/ or die'

row D29 "vcard import drops contact birthday" src/importer.rs \
  vcard_export_and_import_roundtrips_contacts_and_birthdays \
  'vcard import must populate contact_addresses and birthday' \
  's/                birthday: vc\.birthday,/                birthday: None,/ or die'

echo
echo "**$pass passed / $fail failed.**"
[ "$fail" -eq 0 ] || exit 1
