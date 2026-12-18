#!/usr/bin/env bash
# Run one CONTAINER harness, with the harness lock held on the host.
#
# ⚠⚠ THE HOST HALF OF THE LOCK FOR THE SEVENTEEN CONTAINER HARNESSES. See
# `lib/in-container.sh` for why it has to be split in two, and `build.sh` for
# the same shape applied to the AppImage build — that wrapper exists because a
# raw `docker run … build-appimage.sh` from a chain script is what collided with
# another session's `perturb-sandbox` on 2026-08-28.
#
# Usage, from the repo root, on the HOST:
#   bash packaging/harness-run.sh perturb-sync
#   ONLY=W3 bash packaging/harness-run.sh perturb-sync
#
# ⚠ Environment is passed through explicitly rather than with `--env-file` or a
# blanket `-e`: `ONLY` is the one every harness reads, and a wrapper that
# forwarded everything would carry the host's `LM_HARNESS_LOCK` into the
# container, where the PID it names means nothing.
set -uo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo="$(cd "$here/.." && pwd)"

name="${1:-}"
[ -n "$name" ] || { echo "usage: bash packaging/harness-run.sh <harness-name>" >&2; exit 64; }
name="${name%.sh}"
harness="$here/$name.sh"
[ -f "$harness" ] || { echo "no such harness: packaging/$name.sh" >&2; exit 64; }

# shellcheck source=packaging/harness-lock.sh
. "$here/harness-lock.sh"
lm_harness_lock "$name"
cd "$repo"

# ⚠ `chown` afterwards, always — the container writes `target/` as root and a
# host `rm -rf` on those files then fails with Permission denied. Found by
# hitting it.
docker run --rm --network host \
  -v "$repo:/work" -v lm-mail-cargo:/root/.cargo-reg \
  -w /work -e CARGO_HOME=/root/.cargo-reg \
  -e LM_HARNESS_WRAPPED=1 -e "ONLY=${ONLY:-}" \
  lm-mail/build-base:22.04 bash "packaging/$name.sh"
rc=$?
docker run --rm -v "$repo:/work" -w /work lm-mail/build-base:22.04 \
  chown -R "$(id -u):$(id -g)" /work >/dev/null 2>&1
exit "$rc"
