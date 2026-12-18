#!/usr/bin/env bash
# Perturbation harness for `lm-oauth` — 10 §2.3's authorization-code flow.
#
# WHY THIS CRATE NEEDS ONE MORE THAN MOST. Every failure mode here is a
# SECURITY property that a working sign-in does not exercise:
#
#   * `code_challenge_method=plain` is ACCEPTED by both Google and Microsoft, so
#     a flow that fell back to it signs in perfectly and has given away the only
#     proof-of-possession this application has — it embeds no client secret;
#   * the standard base64 alphabet produces a challenge both providers accept at
#     the AUTHORIZE step and reject at the TOKEN step, at the end of a flow the
#     user has already completed;
#   * a `state` compared with `==` still refuses every wrong value, and leaks the
#     right one a byte at a time to anything running as this user;
#   * a listener on `0.0.0.0` publishes the one-time authorization code to the
#     local network, and works exactly as well as one on 127.0.0.1.
#
# None of those produces an error. All of them produce a working sign-in.
#
# ⚠ Same rules as `perturb-sync.sh`: totals summed ACROSS test targets, a filter
# matching no test is its own verdict, and `restore()` touches because `cp -a`
# preserves mtime.
#
# ⚠⚠ RUN IT WITH THE CARGO VOLUME AND `--network host`. `lm-oauth` pulls
# `lm-policy`, which owns the workspace's reqwest — those crates are NOT baked
# into the build image, so a plain `docker run --rm` has no registry for them
# and cargo hangs trying to fetch with no network. That cost two 45-minute
# stalls on 2026-08-20.
#
#   docker run --rm --network host -v "$PWD:/work" -v lm-mail-cargo:/root/.cargo-reg \
#     -w /work -e CARGO_HOME=/root/.cargo-reg lm-mail/build-base:22.04 \
#     bash packaging/perturb-oauth.sh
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
#     bash packaging/harness-run.sh perturb-oauth
. "$(dirname "${BASH_SOURCE[0]}")/lib/in-container.sh"
lm_require_wrapper perturb-oauth
export PATH=/root/.cargo/bin:$PATH

CRATE=crates/lm-oauth
[ -d "$CRATE/src" ] || { echo "FAIL: $CRATE not found — run from the repo root"; exit 1; }

BAK=$(mktemp -d)
cp -a "$CRATE" "$BAK/lm-oauth"
restore() {
  rm -rf "$CRATE"
  cp -a "$BAK/lm-oauth" "$CRATE"
  find "$CRATE" -type f -exec touch {} +
}
trap 'restore; rm -rf "$BAK"' EXIT

# ⚠ The consecutive-empty-row integrity check — see the header of the file it
# sources. `$(dirname "${BASH_SOURCE[0]}")` rather than a path relative to the
# cwd, so it resolves however the harness was invoked.
. "$(dirname "${BASH_SOURCE[0]}")/lib/integrity.sh"

pass=0; fail=0
TIMEOUT=90

baseline() {
  local out rc
  out=$(timeout $TIMEOUT cargo test -p lm-oauth 2>&1); rc=$?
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
  if cmp -s "$CRATE/$file" "$BAK/lm-oauth/$file"; then
    echo "| $id | $desc | \`$filter\` | **HARNESS BUG — mutation did not apply** |"
    fail=$((fail+1)); integrity_empty_row "$CRATE"; return
  fi

  local out rc
  out=$(timeout $TIMEOUT cargo test -p lm-oauth "$filter" 2>&1); rc=$?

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

# --- PKCE, which is the only proof-of-possession this application has --------

# ⚠⚠ THE ONE THAT MATTERS MOST. Both providers ACCEPT `plain`, so this signs in
# perfectly and hands the proof-of-possession to anyone who can intercept the
# authorization code. No client secret is embedded — PKCE is the whole defence.
row O1 "the PKCE method falls back to plain" src/lib.rs \
  the_authorize_url_demands_s256_and_carries_no_secret \
  'assertion' \
  's/            q\.append_pair\("code_challenge_method", "S256"\);/            q.append_pair("code_challenge_method", "plain");/'

# ⚠⚠ THE VERIFIER MUST NEVER REACH THE BROWSER. Sending it as the challenge
# signs in against both providers — `plain` semantics by accident — and puts the
# secret in a URL, browser history and the provider's logs.
row O2 "the verifier is sent as the challenge" src/lib.rs \
  the_authorize_url_demands_s256_and_carries_no_secret \
  'the browser must receive the CHALLENGE, never the verifier' \
  's/            q\.append_pair\("code_challenge", &self\.challenge\(\)\);/            q.append_pair("code_challenge", \&self.verifier);/'

# ⚠ RFC 7636 §4.2: the hash is over the ASCII of the verifier. Hashing anything
# else gives a challenge accepted at the authorize step and rejected at the
# token step — at the end of a flow the user has completed.
row O3 "the S256 challenge hashes the wrong bytes" src/lib.rs \
  the_s256_challenge_matches_rfc_7636_appendix_b \
  'assertion' \
  's/        base64url\(&Sha256::digest\(self\.verifier\.as_bytes\(\)\)\)/        base64url(self.verifier.as_bytes())/'

# ⚠⚠ `+`, `/` and `=` are not URL-unreserved. The standard alphabet is the
# classic way to get a challenge that survives the first hop and dies at the
# second.
row O4 "base64url uses the standard alphabet" src/lib.rs \
  base64url_uses_the_url_alphabet_and_no_padding \
  'which is the standard alphabet' \
  "s/0123456789-_\";/0123456789+\/\";/"

# ⚠ RFC 7636 requires 43–128 characters. A short verifier is refused by the
# provider at the token step, again at the end of the flow.
row O5 "the verifier is generated too short" src/lib.rs \
  a_verifier_is_43_unreserved_characters \
  'RFC 7636' \
  's/            verifier: random_urlsafe\(32\)\?,/            verifier: random_urlsafe(8)?,/'

# ⚠⚠ A CONSTANT verifier passes every other test in this file and destroys the
# entire mechanism: PKCE proves possession of a value only this process knows.
row O6 "every attempt gets the same verifier and state" src/lib.rs \
  each_attempt_gets_its_own_verifier_and_state \
  'assertion' \
  's/fn random_urlsafe\(n: usize\) -> Result<String, OauthError> \{/fn random_urlsafe(n: usize) -> Result<String, OauthError> {\n    return Ok(base64url(\&vec![7u8; n]));\n    #[allow(unreachable_code)]/'

# --- state, which is what makes the redirect unforgeable --------------------

# ⚠⚠ **THIS ROW ORIGINALLY MUTATED `constant_time_eq` TO `a == b` AND SCORED
# STILL GREEN — CORRECTLY.** An early-exit compare refuses exactly the same
# values, so no assertion over inputs and outputs can tell the two apart: the
# TIMING property is not observable by a functional test and no row here can
# prove it. Rather than leave a row that looks like it does, this guards what is
# observable and the strongest thing in the file — that `state` is checked AT
# ALL. An unchecked `state` is the CSRF the parameter exists to stop, and a
# sign-in works perfectly without it.
row O7 "the redirect state is not checked at all" src/lib.rs \
  a_mismatched_state_is_refused_and_the_right_one_is_not \
  'assertion' \
  's/        constant_time_eq\(self\.state\.as_bytes\(\), got\.as_bytes\(\)\)/        { let _ = got; true }/'

# --- the loopback listener --------------------------------------------------

# ⚠⚠ A listener on 0.0.0.0 publishes the one-time authorization code to the
# local network, and works EXACTLY as well as one on loopback.
row O8 "the redirect listener binds every interface" src/loopback.rs \
  the_listener_binds_loopback_only_and_an_ephemeral_port \
  'must not be 0.0.0.0' \
  's/SocketAddr::from\(\(Ipv4Addr::LOCALHOST, 0\)\)/SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0))/'

# ⚠⚠ GOES RED BY HANGING, and that is the only way it can. A blocking `accept`
# makes the deadline check run exactly once, so a user who closes the browser
# parks the thread for the life of the process. This is the defect the real code
# shipped with for ten minutes on 2026-08-20 — caught by the test timing out,
# never by an assertion.
row O9 "the accept loop blocks instead of polling the deadline" src/loopback.rs \
  waiting_gives_up_rather_than_parking_forever \
  HANG \
  's/        self\.listener\.set_nonblocking\(true\)\?;/        self.listener.set_nonblocking(false)?;/'

# ⚠ A redirect carrying `error` and no `code` is the user declining. A parser
# that requires `code` treats it as noise and the sign-in hangs to the timeout
# instead of saying what happened.
row O10 "a refusal with no code is discarded as noise" src/loopback.rs \
  a_refusal_is_parsed_rather_than_ignored \
  'parsed' \
  's/    if out\.code\.is_none\(\) && out\.error\.is_none\(\) \{/    if out.code.is_none() {/'

# --- the token response -----------------------------------------------------

# ⚠⚠ Some providers report failure in a 200 body. Checking the status alone
# lets an error through as a bundle with None everywhere.
row O11 "an error body with a 200 status is accepted as a token" src/lib.rs \
  an_error_body_with_a_success_status_is_still_an_error \
  'the provider code must survive' \
  's/        if let Some\(code\) = self\.error \{/        if let Some(code) = None::<String> {\n            let _ = \&self.error;/'

# ⚠⚠ A provider that returns no new refresh token keeps the old one. Dropping it
# gives a record that authenticates once and can never renew.
row O12 "a refresh response without a new token discards the old one" src/lib.rs \
  a_refresh_response_without_a_new_token_keeps_the_old_one \
  'record: Malformed' \
  's/            \.or\(keep\)/            .or(keep.filter(|_| false))/'

# ⚠ 10 §2.3: refresh 5 minutes BEFORE expiry. Without the margin a token is
# renewed only once it has already stopped working.
row O13 "refresh waits until the token has already expired" src/lib.rs \
  refresh_becomes_due_five_minutes_before_expiry \
  'assertion' \
  's/    now >= expires_at - REFRESH_MARGIN_SECS/    now >= expires_at/'

# ⚠ The verifier is a credential for the seconds it exists.
row O14 "Debug on an attempt prints its secrets" src/lib.rs \
  debug_on_an_attempt_prints_no_secret \
  'leaked' \
  's/        write!\(f, "Attempt\(\[redacted\], redirect=\{\}\)", self\.redirect_uri\)/        write!(f, "Attempt({}, {}, redirect={})", self.verifier, self.state, self.redirect_uri)/'

# --- identity.rs — 10 §2.3's "you signed in as" check -----------------------
#
# ⚠⚠ ADDED 2026-08-21 (session 16). `identity.rs` landed in session 14 with
# ELEVEN unit tests and NOT ONE perturbation row, in the crate whose own header
# argues that every failure mode in it is a security property a working sign-in
# does not exercise. Its tests had never been made to fire.
#
# ❗ Every row below produces a sign-in that WORKS. None of them is an error;
# each either accepts an account the user did not authorise, or refuses one they
# did — and the refusal path is the one a user meets while trying to recover an
# account, which is the worst moment to be wrong.
#
# ⚠ These mutators end in `or die`, unlike the fourteen above. `perl -i` renames
# on clean exit, so a die leaves the file untouched and `cmp` reports "mutation
# did not apply" instead of scoring a row against half-perturbed code. See
# HANDOFF on why `cmp` alone cannot see a partially applied multi-substitution.

# ⚠⚠ A CASE-SENSITIVE COMPARISON REFUSES A CORRECT SIGN-IN. Addresses are not
# case-sensitive in the local part in practice and never in the domain, and
# providers echo whatever case the user typed — so `Ada@Example.test` consenting
# against a row that says `ada@example.test` would be told they signed in as the
# wrong person, with both addresses printed and identical to the eye.
row I1 "the address comparison becomes case-sensitive" src/identity.rs \
  matching_is_case_insensitive_and_ignores_surrounding_space \
  'assertion' \
  "s/eq_ignore_ascii_case\(expected\.trim\(\)\)/eq(expected.trim())/ or die"

# ⚠⚠ PREFERENCE ORDER, AND IT IS A SECURITY ORDER RATHER THAN A TASTE. Entra ID
# sends `preferred_username` as a SIGN-IN NAME, which the user controls and
# which need not be a verified address; `email` is the verified one where it
# exists. Reading the sign-in name first would compare against a value the
# account holder chooses.
row I2 "preferred_username is preferred over the verified email" src/identity.rs \
  email_wins_over_preferred_username \
  'assertion' \
  "s/\.email\n            \.or\(claims\.preferred_username\)/.preferred_username\n            .or(claims.email)/ or die"

# ⚠⚠ THE STANDARD ALPHABET DECODES TO DIFFERENT BYTES. `+` and `/` are exactly
# the two characters base64url replaces, so accepting them means accepting a
# segment no compliant provider sends and quietly reading an address the sender
# never encoded.
row I3 "the decoder accepts the standard base64 alphabet" src/lib.rs \
  the_standard_alphabet_is_refused \
  'assertion' \
  "s{b'-' => 62,\n            b'_' => 63,}{b'+' => 62,\n            b'/' => 63,} or die"

# ⚠ A single leftover character encodes no whole byte. Decoding it anyway
# silently yields a SHORTER payload than the sender wrote — and a truncated JSON
# claim set that still parses is an address that is not the one signed for.
row I4 "a truncated segment is decoded instead of refused" src/lib.rs \
  a_truncated_segment_is_refused_rather_than_shortened \
  'assertion' \
  "s/if bytes\.len\(\) % 4 == 1 \{/if false \{/ or die"

# ⚠⚠ THE ONE THE MODULE ARGUES AGAINST IN PROSE, MADE FALSIFIABLE. Folding
# Gmail's dots makes `a.b\@` match `ab\@` — correct for Gmail, WRONG EVERYWHERE
# ELSE, where they are two different people. A comparison that is too clever
# refuses nothing and silently accepts the wrong account.
row I5 "the comparison folds Gmail's dots" src/identity.rs \
  gmail_dot_folding_is_not_applied \
  'folding Gmail' \
  "s/self\.email\.trim\(\)\.eq_ignore_ascii_case\(expected\.trim\(\)\)/self.email.trim().replace('.', \"\").eq_ignore_ascii_case(\&expected.trim().replace('.', \"\"))/ or die"

# ⚠ An EMPTY address is not an identity. Without the filter a provider sending
# `\"email\": \"\"` yields an `Identity` whose address is the empty string, which
# then gets compared against the account — and the failure would be reported as
# a mismatch naming nothing.
row I6 "an empty address counts as an identity" src/identity.rs \
  a_token_with_no_address_yields_none_rather_than_an_error \
  'assertion' \
  "s/\n            \.filter\(\|e\| \!e\.is_empty\(\)\)\?;/?;/ or die"

echo
echo "**$pass passed / $fail failed.**"
[ "$fail" -eq 0 ] || exit 1
