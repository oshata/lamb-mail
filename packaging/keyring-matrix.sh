#!/usr/bin/env bash
# Prove the Secret Service probe actually distinguishes states.
#
# WHY THIS EXISTS. The nine-image support matrix has no Secret Service on any
# image, so it can only ever observe `absent`. A probe hard-coded to return
# `absent` would pass all nine and pass its unit tests too. This script is what
# makes that negative result mean something: it puts a REAL Secret Service in
# front of the same binary and requires the answer to change.
#
# It also covers the trap that motivated the bus query in the first place —
# `libsecret-1.so.0` is present on archlinux:latest and absent on the other
# eight images, while a Secret Service is on the bus for NONE of them. Row 5
# asserts that having the library changes nothing.
#
# Build the example first, in the build container:
#   docker run --rm --network host -v "$PWD:/work" -v lm-mail-cargo:/root/.cargo-reg \
#     -w /work -e CARGO_HOME=/root/.cargo-reg lm-mail/build-base:22.04 \
#     bash -lc 'export PATH=/root/.cargo/bin:$PATH; cargo build -p lm-secrets --examples'
#
# then: bash packaging/keyring-matrix.sh
set -uo pipefail

# ⚠⚠ `perturb-secrets` DRIVES THIS HARNESS and reads its exit status as a
# verdict, so a refusal here must not read as a caught perturbation.
. "$(dirname "${BASH_SOURCE[0]}")/lib/refusal.sh"

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
PROBE=target/debug/examples/probe
ROUNDTRIP=target/debug/examples/roundtrip
[ -x "$ROOT/$PROBE" ] || lm_refuse "no probe binary at $PROBE" "Build it first — see this file's header."
# ⚠ Checked separately rather than assumed to be built alongside. A missing
# binary would make every storage row report `<none>`, which reads as "the
# store is broken" rather than "the store was never built".
[ -x "$ROOT/$ROUNDTRIP" ] || lm_refuse "no roundtrip binary at $ROUNDTRIP" "Build it first — see this file's header."

pass=0; fail=0

# run_case <description> <image> <expected-token> <setup-script>
run_case() {
  local desc="$1" image="$2" want="$3" setup="$4"
  local got
  got=$(docker run --rm -v "$ROOT:/work" -w /work "$image" bash -c "
    export DEBIAN_FRONTEND=noninteractive
    $setup
  " 2>/dev/null | tail -1 | tr -d '\r')

  if [ "$got" = "$want" ]; then
    echo "| $desc | \`$image\` | \`$want\` | \`$got\` | ✓ |"
    pass=$((pass+1))
  else
    echo "| $desc | \`$image\` | \`$want\` | \`${got:-<none>}\` | **✗** |"
    fail=$((fail+1))
  fi
}

# gnome-keyring's in-memory collection. See row 7's note for why it is named.
SESSION_COLLECTION=/org/freedesktop/secrets/collection/session

APT_KEYRING='apt-get update -qq >/dev/null 2>&1; apt-get install -y -qq --no-install-recommends dbus-x11 gnome-keyring >/dev/null 2>&1'
APT_BARE='apt-get update -qq >/dev/null 2>&1; apt-get install -y -qq --no-install-recommends dbus-x11 >/dev/null 2>&1'

echo "| Case | Image | Expected | Got | |"
echo "| --- | --- | --- | --- | --- |"

# 1. No bus at all. The headless case, and the one that must not be reported as
#    a protocol failure.
run_case "no session bus" ubuntu:24.04 no-session-bus \
  "unset DBUS_SESSION_BUS_ADDRESS XDG_RUNTIME_DIR; $PROBE"

# 2. A bus, no provider. This is what all nine matrix images look like.
run_case "bus, no provider" ubuntu:24.04 absent \
  "$APT_BARE; dbus-run-session -- $PROBE"

# 3. gnome-keyring INSTALLED but not running. Its D-Bus service file makes the
#    name activatable, which is the normal state of a fresh desktop session
#    before anything has asked for a secret. Reporting `absent` here would send
#    a GNOME user to the vault fallback.
run_case "provider installed, not running" ubuntu:24.04 activatable \
  "$APT_KEYRING; dbus-run-session -- $PROBE"

# 4. A provider actually running and owning the name.
run_case "provider running" ubuntu:24.04 available \
  "$APT_KEYRING; dbus-run-session -- bash -c '
     echo -n \"\" | gnome-keyring-daemon --unlock --components=secrets >/dev/null 2>&1 &
     for _ in \$(seq 1 50); do
       dbus-send --session --dest=org.freedesktop.DBus --print-reply \
         /org/freedesktop/DBus org.freedesktop.DBus.NameHasOwner \
         string:org.freedesktop.secrets 2>/dev/null | grep -q \"boolean true\" && break
       sleep 0.2
     done
     $PROBE'"

# 5. THE ARCH TRAP. libsecret-1.so.0 is in the archlinux base image and in no
#    other. If the probe were a dlopen of that library, this row would say
#    `available` while row 2 said `absent` — one image answering differently
#    from the other eight, running the identical binary. It must say `absent`.
run_case "library present, no daemon" archlinux:latest absent \
  "pacman -Sy --noconfirm --quiet dbus >/dev/null 2>&1
   ls /usr/lib/libsecret-1.so.0 >/dev/null || echo 'NOTE: libsecret absent, row is weaker than intended' >&2
   dbus-run-session -- $PROBE"

# 6. The same positive result on a different packaging of gnome-keyring, so the
#    bus name is not an apt-ism.
run_case "provider installed (dnf)" fedora:41 activatable \
  "dnf install -y -q dbus-daemon dbus-tools gnome-keyring >/dev/null 2>&1; dbus-run-session -- $PROBE"


# ---------------------------------------------------------------------------
# Storage — 10 §2.1's Secret Service backend.
# ---------------------------------------------------------------------------
#
# ⚠⚠ THESE ARE THE ONLY EVIDENCE THAT STORING A CREDENTIAL WORKS. `lm-secrets`
# has no unit test for the round trip and deliberately says so: this machine and
# all nine matrix images have no Secret Service, so a test there would exercise
# the NoBackend path and pass identically against `unimplemented!()`.
#
# ⚠ The verdict token is compared rather than just the exit code, because
# `roundtrip` names WHICH check failed (`roundtrip-fail:replace-refresh`) and an
# exit code cannot. Every check inside it can fail on its own terms — see the
# example's header for why a single "round trip ok" would have been worthless.

# 7. The real thing: a running, unlocked provider.
#
# ⚠⚠ WHAT THIS ROW PROVES, AND WHAT IT DOES NOT. It drives a REAL
# `gnome-keyring` over a REAL session bus, so `OpenSession`, `CreateItem`,
# `SearchItems`, `GetSecret` and `Delete` are genuinely exercised. It does NOT
# cover default-collection resolution, unlock prompting, or persistence across
# sessions.
#
# ⚠ The reason is the environment, not the code, and it was measured: a
# containerised `gnome-keyring` advertises two collections — `login`, which it
# lists but has never created, and `session`, which is in-memory — and creating
# a real one needs `gcr-prompter`, which needs a display and a human. **The
# reference client fails identically**: `secret-tool store` returns
# `Object does not exist at path ".../collection/login"` in this exact setup.
# So the collection is named explicitly here. `lm-secrets` refuses to pick one
# itself, because guessing `session` would silently store the user's password
# somewhere that evaporates at logout.
#
# ⚠ RUN TWICE, AND BOTH MUST PASS — run 2 meets the items run 1 left behind, so
# `replace` and `delete` are exercised against a populated collection rather
# than only an empty one. `&&` is what makes run 1 count: if it fails, run 2
# never happens and run 1's failure token is the last line.
run_case "store round trip, provider running" ubuntu:24.04 roundtrip-ok \
  "$APT_KEYRING; dbus-run-session -- bash -c '
     echo -n \"\" | gnome-keyring-daemon --unlock --components=secrets >/dev/null 2>&1 &
     for _ in \$(seq 1 50); do
       dbus-send --session --dest=org.freedesktop.DBus --print-reply \
         /org/freedesktop/DBus org.freedesktop.DBus.NameHasOwner \
         string:org.freedesktop.secrets 2>/dev/null | grep -q \"boolean true\" && break
       sleep 0.2
     done
     $ROUNDTRIP $SESSION_COLLECTION && $ROUNDTRIP $SESSION_COLLECTION'"

# 8. A bus with no provider. 10 §2.1 says an account cannot be configured when
#    neither backend is available and the app must SAY SO — this asserts it says
#    so rather than panicking, hanging, or silently doing nothing.
#    ⚠ This is the state of all nine matrix images, so it is also the row that
#    describes what a matrix run is actually covering.
run_case "store refuses honestly, no provider" ubuntu:24.04 roundtrip-nobackend:no-backend \
  "$APT_BARE; dbus-run-session -- $ROUNDTRIP"

# 9. No session bus at all — the headless case. Same requirement.
run_case "store refuses honestly, no bus" ubuntu:24.04 roundtrip-nobackend:no-backend \
  "unset DBUS_SESSION_BUS_ADDRESS XDG_RUNTIME_DIR; $ROUNDTRIP"

echo
echo "keyring probe cases passed: $pass; failed: $fail"
[ "$fail" -eq 0 ]
