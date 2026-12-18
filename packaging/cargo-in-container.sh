#!/usr/bin/env bash
# Run `cargo <args>` inside the pinned build container, with the harness lock.
#
# ⚠ NOT A HARNESS. It declares no `# covers:` line, it produces no verdict, and
# nothing should ever file its output in docs/spike/ as evidence. It exists
# because there is no cargo on this host — the toolchain lives in
# `lm-mail/build-base:22.04`, and the debug binary links that container's ICU
# and cannot run here anyway (see HANDOFF). Every perturbation harness already
# runs `cargo test` in there; before this, the only way to compile between them
# was to write a throwaway harness.
#
# ⚠⚠ IT TAKES THE HOST LOCK, for the same reason `build.sh` does: it writes the
# shared `target/` and the shared cargo volume. A `cargo build` racing a
# perturbation harness is the 2026-08-28 collision with a different name.
#
# ⚠ And it chowns afterwards, always — the container writes `target/` as root
# and a host `rm -rf` on those files then fails with Permission denied.
#
#   bash packaging/cargo-in-container.sh test -p lm-ingest
#   bash packaging/cargo-in-container.sh clippy --workspace
set -uo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo="$(cd "$here/.." && pwd)"

[ "$#" -gt 0 ] || { echo "usage: bash packaging/cargo-in-container.sh <cargo args…>" >&2; exit 64; }

# shellcheck source=packaging/harness-lock.sh
. "$here/harness-lock.sh"
lm_harness_lock cargo-in-container
cd "$repo"

docker run --rm --network host \
  -v "$repo:/work" -v lm-mail-cargo:/root/.cargo-reg \
  -w /work -e CARGO_HOME=/root/.cargo-reg \
  lm-mail/build-base:22.04 \
  bash -c 'export PATH=/root/.cargo/bin:$PATH; exec cargo "$@"' cargo "$@"
rc=$?
docker run --rm -v "$repo:/work" -w /work lm-mail/build-base:22.04 \
  chown -R "$(id -u):$(id -g)" /work >/dev/null 2>&1
exit "$rc"
