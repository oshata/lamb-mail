#!/usr/bin/env bash
# Build the AppImage — the ONE host-side entry point, so the lock has something
# to hold.
#
# ⚠⚠ WHY A WRAPPER AND NOT JUST A LOCK IN THE HARNESSES. On 2026-08-28 two
# Claude sessions worked this tree at once. The clash was NOT between two
# harnesses: it was between one session's `perturb-sandbox` — which had
# crates/lm-app/src/main.rs backed up and PERTURBED — and the other session's
# raw `docker run … build-appimage.sh`, invoked straight from a chain script. A
# lock living only in packaging/perturb-*.sh would not have seen it.
# ❗ The consequences, both measured: a live perturbation
# (WebKitWebProcess -> WebKitWebProces) was committed to the branch by a
# `git add -A`, and a nine-image matrix run read a dist/ the other session had
# built minutes earlier — a verdict about an artefact it did not produce.
#
# ⚠ `build-appimage.sh` itself CANNOT hold this lock: it runs inside the
# container, where a host flock is invisible and TMPDIR is a different
# filesystem. A lock there would look like protection and provide none.
#
# Usage:  bash packaging/build.sh
set -uo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo="$(cd "$here/.." && pwd)"
# shellcheck source=packaging/harness-lock.sh
. "$here/harness-lock.sh"
lm_harness_lock "build-appimage"
cd "$repo"
# ⚠ `LM_BUILD_WRAPPED` is how `build-appimage.sh` knows the host lock is held.
# It cannot check the flock itself — it runs INSIDE the container, where a host
# flock is invisible — so the wrapper vouches for it. See that script's guard.
exec docker run --rm --network host -v "$repo:/work" -w /work \
  -e LM_BUILD_WRAPPED=1 \
  lm-mail/build-base:22.04 bash packaging/build-appimage.sh "$@"
