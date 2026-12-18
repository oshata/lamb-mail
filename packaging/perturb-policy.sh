#!/usr/bin/env bash
# covers: crates/lm-policy
# Perturbation harness for 10 §5 / FR-10.7's egress policy.
#
# ❗❗ WHY THIS EXISTS, AND WHY IT DID NOT UNTIL 2026-08-26.
# `lm-policy` answers one question — *may a request to this URL leave the
# machine?* — and owns the workspace's ONLY HTTP client, which `deny.toml`
# enforces structurally. It had 31 tests of its own and NO CONTROL THAT HAD BEEN
# MADE TO FIRE, and nothing reported that: `harness-staleness.sh` iterated
# harnesses, so a crate no harness covered never appeared in its table at all.
# It was found the hour the tool learned to ask "is anything UNCOVERED", and it
# was the first thing that question returned.
#
# ⚠⚠ EVERY ROW HERE IS AN ALLOWLIST BYPASS. When one of these controls stops
# working the failure is not a crash or a wrong number on a screen — it is mail,
# or a token, leaving the machine to a host the user did not configure. There is
# no louder symptom. That is the whole argument for perturbing this crate rather
# than trusting that 31 green tests mean 31 working checks.
#
# Run it INSIDE the build container, from the repo root:
#
#   docker run --rm --network host -v "$PWD:/work" -v lm-mail-cargo:/root/.cargo-reg \
#     -w /work -e CARGO_HOME=/root/.cargo-reg lm-mail/build-base:22.04 \
#     bash packaging/perturb-policy.sh
#
# Restores the source on exit, including on interrupt.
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
#     bash packaging/harness-run.sh perturb-policy
. "$(dirname "${BASH_SOURCE[0]}")/lib/in-container.sh"
lm_require_wrapper perturb-policy
export PATH=/root/.cargo/bin:$PATH

CRATE=crates/lm-policy
[ -d "$CRATE/src" ] || { echo "FAIL: $CRATE not found — run from the repo root"; exit 1; }

BAK=$(mktemp -d)
cp -a "$CRATE" "$BAK/lm-policy"
restore() {
  rm -rf "$CRATE"
  cp -a "$BAK/lm-policy" "$CRATE"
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
  out=$(timeout $TIMEOUT cargo test -p lm-policy 2>&1); rc=$?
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

# row <id> <desc> <filter> <expected-substring> <perl-mutation>
row() {
  # ⚠ Every row, including ones that return early — this is what makes
  # "the last three rows" mean the last three rows. See lib/integrity.sh.
  integrity_row_start
  local id="$1" desc="$2" filter="$3" expect="$4" mut="$5"
  restore
  perl -0777 -i -pe "$mut" "$CRATE/src/lib.rs"
  if cmp -s "$CRATE/src/lib.rs" "$BAK/lm-policy/src/lib.rs"; then
    echo "| $id | $desc | \`$filter\` | **HARNESS BUG — mutation did not apply** |"
    fail=$((fail+1)); integrity_empty_row "$CRATE"; return
  fi

  local out rc
  out=$(timeout $TIMEOUT cargo test -p lm-policy "$filter" 2>&1); rc=$?

  if [ $rc -eq 124 ]; then
    echo "| $id | $desc | \`$filter\` | **HUNG — not the failure under test ✗** |"
    fail=$((fail+1)); return
  fi

  # ⚠⚠ "could not compile", NOT "^error:". Cargo prints `error: test failed` for
  # an ordinary red row, and matching that classified six of six rows as build
  # failures in `perturb-extract` the day this file was written.
  if echo "$out" | grep -q "could not compile"; then
    echo "| $id | $desc | \`$filter\` | **DID NOT COMPILE ✗** (not a control firing) |"
    echo "$out" | grep -E "^error" | head -3 | sed 's/^/      /'
    fail=$((fail+1)); integrity_empty_row "$CRATE"; return
  fi

  local totals totp totf
  totals=$(echo "$out" | grep -oE "[0-9]+ passed; [0-9]+ failed" \
            | awk -F"[ ;]+" "{p+=\$1; f+=\$3} END{print p+0, f+0}")
  totp=${totals%% *}; totf=${totals##* }

  # ⚠ A filter matching nothing exits 0 with "0 passed; 0 failed" — the most
  # common way a check in this tree has read green while never running.
  if [ "$totp" = 0 ] && [ "$totf" = 0 ]; then
    echo "| $id | $desc | \`$filter\` | **HARNESS BUG — the filter matched no test** |"
    fail=$((fail+1)); integrity_empty_row "$CRATE"; return
  fi

  local ran=0 said=0
  [ "$totf" -ge 1 ] && ran=1
  echo "$out" | grep -qF "$expect" && said=1

  if [ "$ran" = 1 ] && [ "$said" = 1 ]; then
    echo "| $id | $desc | \`$filter\` | RED ✓ |"
    pass=$((pass+1))
  elif [ "$ran" = 1 ]; then
    echo "| $id | $desc | \`$filter\` | **RED, WRONG REASON ✗** — no \"$expect\" |"
    echo "$out" | grep -A3 "panicked at" | head -6 | sed 's/^/      /'
    fail=$((fail+1))
  else
    echo "| $id | $desc | \`$filter\` | **STILL GREEN ✗** |"
    fail=$((fail+1))
  fi
}

echo "| # | Perturbation | Check that should catch it | Result |"
echo "| --- | --- | --- | --- |"
baseline

# --- the allowlist match itself --------------------------------------------

# ⚠⚠ THE CLASSIC ALLOWLIST BYPASS. `contains` on the exact name becomes a suffix
# test, and `evil-example.com` matches a policy configured for `example.com`.
# Every allowlist that has ever been bypassed was bypassed this way.
# ⚠ The test drives `Configured`, so the CONFIGURED arm is the one to break —
# the first draft mutated `LocalOnly` and the row read STILL GREEN while the
# bypass it describes was perfectly real in the other mode.
row P1 "the host match becomes a suffix test" \
  a_suffix_is_not_a_match \
  'should be denied' \
  's/                self\.mail_or_calendar\.contains\(name\) \|\| self\.service\.contains\(name\)/                self.mail_or_calendar.iter().chain(self.service.iter()).any(|h| name.ends_with(h.as_str()))/ or die'

# ⚠⚠ `local-only` STOPS MEANING ANYTHING. 10 §5 defines it as loopback plus the
# configured mail and calendar hosts; allowing everything makes the strictest
# mode the most permissive one, and nothing in the UI would look different.
row P2 "local-only allows every host" \
  local_only_keeps_mail_and_drops_services \
  'assertion' \
  's/            EgressMode::LocalOnly => self\.mail_or_calendar\.contains\(name\),/            EgressMode::LocalOnly => true,/ or die'

# ⚠⚠ AN UNCONFIGURED POLICY MUST DENY. The `None` mode is "nobody has decided
# yet", and defaulting it to permit means every code path that runs before
# configuration is loaded egresses freely.
row P3 "an unconfigured policy permits instead of denying" \
  the_default_policy_denies_everything_including_loopback \
  'assertion' \
  's/        let Some\(mode\) = self\.mode else \{\n            return Err\(EgressMode::LocalOnly\);\n        \};/        let Some(mode) = self.mode else {\n            return Ok(());\n        };/ or die'

# --- what the host actually is ---------------------------------------------

# ⚠⚠ RETARGETED. The first draft broke the punycode comparison and read STILL
# GREEN — because the punycode form comes from the `url` crate's IDNA parsing,
# not from any line in this crate. There was nothing here to break, so the row
# was testing a dependency's guarantee and calling it ours. Same mistake
# `perturb-extract` E4 made about ammonia's defaults, one day earlier.
#
# ⚠ What this crate DOES own is the trailing dot: `url` keeps it, and
# `example.com.` and `example.com` are the same host. Without the strip, a host
# configured with the dot matches nothing — a config error wearing the costume
# of a working allowlist.
row P4 "a trailing dot makes a host a different host" \
  host_comparison_ignores_case_and_a_trailing_dot \
  'assertion' \
  's/        Host::Domain\(d\) => d\.strip_suffix\(.\..\)\.unwrap_or\(d\)\.to_owned\(\),/        Host::Domain(d) => d.to_string(),/ or die'

# ⚠ A URL stored as if it were a host produces an allowlist entry that matches
# nothing — which looks exactly like a working policy and is one nobody is
# protected by.
row P5 "a URL can be smuggled in as a configured host" \
  a_url_cannot_be_smuggled_in_as_a_configured_host \
  'assertion' \
  's/    if url\.path\(\) != "\/" \|\| url\.query\(\)\.is_some\(\) \|\| !url\.username\(\)\.is_empty\(\) \{\n        return Err\(Denied::Unparseable \{\n            reason: format!\("`\{trimmed\}` is a URL, not a host"\),\n        \}\);\n    \}//  or die'

# --- the scheme ------------------------------------------------------------

# ⚠ `file:` and `data:` are not egress, and treating them as checkable URLs
# means the host lookup decides something about a request that has no host.
# ⚠ The expected string is `unwrap_err`'s, not an assertion's: with the scheme
# check gone, `ftp://imap.example.com/` is an ALLOWED host and `check` returns
# Ok, so the test dies where it unwraps an error that is not there. Determined
# by running it and reading the output.
row P6 "a non-http scheme is checked instead of refused" \
  non_http_schemes_are_refused_before_any_host_lookup \
  'unwrap_err' \
  's/        if scheme != "http" && scheme != "https" \{/        if false {/ or die'

# --- the two entry points --------------------------------------------------

# ⚠⚠ `check` TAKES A URL, `check_endpoint` TAKES (host, port) — and IMAP/SMTP go
# through the second. If they can disagree, `local-only` holds for HTTP and
# leaks for mail, which is the traffic the mode exists to protect.
row P7 "the endpoint path skips the bare-host refusal" \
  a_host_port_string_is_refused_rather_than_stored \
  'assertion' \
  's/        if url\.path\(\) != "\/" \|\| url\.query\(\)\.is_some\(\) \|\| !url\.username\(\)\.is_empty\(\) \{\n            return Err\(Denied::Unparseable \{\n                reason: format!\("`\{host\}` is not a bare host"\),\n            \}\);\n        \}// or die'

echo
echo "**$pass passed / $fail failed.**"
[ "$fail" -eq 0 ] || exit 1
