#!/usr/bin/env bash
# The half of the harness lock that lives INSIDE the container.
#
# ⚠⚠ SOURCED, NOT RUN. Sourced by every harness that runs in the pinned build
# container and mutates the mounted tree.
#
# # ❗❗ WHY THIS EXISTS — the hole session 21's lock left, measured 2026-08-29
#
# `harness-lock.sh` protects eight HOST-side harnesses. It cannot protect these
# seventeen, and `build.sh`'s header already says why: *"a lock there would look
# like protection and provide none"* — a host `flock` is invisible inside the
# container and TMPDIR is a different filesystem.
#
# ⚠ But these are the harnesses that BACK UP AND PERTURB `crates/` in the
# mounted tree. The collision that started all of this was one session's
# `perturb-sandbox` against another session's build; a `perturb-app` running
# unlocked while anything else builds is the same accident with a different
# name. The guard covered the paths that happened to be locked rather than the
# paths that were dangerous.
#
# ⚠⚠ SO THE LOCK IS TAKEN ON THE HOST, BY `packaging/harness-run.sh`, AND THIS
# FILE ONLY REFUSES TO PROCEED WITHOUT IT. Splitting it that way is what makes
# the protection real: the lock is held where flock works, and the container
# half cannot be run around by accident.
#
# ❗ AND THE REFUSAL IS THE POINT, NOT THE WRAPPER. Every one of these harnesses
# documents `docker run … bash packaging/<name>.sh` in its own header, and that
# line is now WRONG — but a stale hint that still works is exactly how session
# 21's `build-appimage.sh` hint put two sessions in one tree. A stale hint that
# REFUSES is harmless. The old command now stops instead of silently running
# unprotected.

# ⚠ Sourced for the marker and the exit status, so a refusal here reads the same
# to `lib/nested-matrix.sh` as any other.
. "$(dirname "${BASH_SOURCE[0]}")/refusal.sh"

lm_require_wrapper() {
  local me="${1:-this harness}"
  [ -n "${LM_HARNESS_WRAPPED:-}" ] && return 0
  lm_refuse "$me mutates crates/ in the mounted tree and was started without the harness lock." \
    "The lock cannot be taken from inside the container — a host flock is invisible here." \
    "Run it from the HOST instead:" \
    "    bash packaging/harness-run.sh ${me}" \
    "(That takes the lock, then runs exactly the docker command this file's header describes.)"
}
