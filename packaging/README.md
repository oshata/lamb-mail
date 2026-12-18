# Packaging

Builds the AppImage and launch-tests it. See [docs/11](../docs/11-packaging-appimage.md)
for the design and [docs/spike/README.md](../docs/spike/README.md) for what the M0
spike established.

## Build

```sh
bash packaging/fetch-tools.sh                       # vendor appimagetool + rustup-init
docker build -f packaging/Dockerfile.build-base \
  -t lm-mail/build-base:22.04 packaging/
bash packaging/build.sh                             # takes the harness lock, then builds
```

⚠️ **`build-appimage.sh` refuses to run directly**, as of 2026-09-01. It writes
`target/` and `dist/`, which every harness on this machine shares, and it cannot
take the host lock itself — it runs inside the container, where a host flock is
invisible. So `build.sh` takes the lock and vouches for it. Running the raw
`docker run … build-appimage.sh` this README used to document is exactly what
collided with another session's live perturbation on 2026-08-28.

CI is exempt (`GITHUB_ACTIONS`): a runner is a fresh VM with nothing to collide
with. `LM_BUILD_UNGUARDED=1` overrides deliberately and says so in the log.

Output: `dist/Lm-mail-<version>-x86_64.AppImage`.

**Always build in the container.** Ubuntu 22.04 (glibc 2.35) is the compatibility
contract; a native build on a newer host silently produces a binary that fails on
Debian 12 and Ubuntu 22.04.

## Test

```sh
bash packaging/test-matrix.sh                       # local images
MATRIX="fedora:41|dnf" bash packaging/test-matrix.sh   # one image
```

The full nine-image matrix is defined in **two** places that must not drift: the default
`MATRIX` block in `test-matrix.sh` and the job matrix in
`.github/workflows/appimage.yml`.

⚠️ **CI is not currently the authority** — but ⚠️⚠️ **the reason this line gave
expired on 2026-09-01 and has been replaced rather than re-dated.** It read that
Actions minutes "were exhausted on 2026-08-11 and reset on 2026-09-01", which is a
sentence that stops being true on a date nobody was watching for.

What is true as of 2026-09-01:

- The minutes **are expected back**. That is a calendar fact. **No workflow has been
  run**, so nothing here has measured it, and this file must not imply otherwise.
- ❗ **The workflow cannot fire by itself on the working branch.**
  `.github/workflows/appimage.yml` triggers on `push` to **main** and on
  `pull_request`. Development happens on a feature branch whose PR was closed
  deliberately, so neither matches — `workflow_dispatch` is the only trigger left.
  **Restoring the minutes does not restore CI here.**

So the matrix still runs locally and the committed log in
[`docs/spike/matrix-2026-08-11.md`](../docs/spike/matrix-2026-08-11.md) is still the only
record of a result. The runbook is
[`docs/spike/local-verification.md`](../docs/spike/local-verification.md).

## Restricted-network environments

⚠️ **Everything in this section is for a build host that cannot reach Docker Hub. On a
normal machine it is not just unnecessary but actively harmful, and it has already cost
one session.**

`test-matrix.sh` used to *default* to the `lm-mail/ubuntu:*` images produced below, which
exist only where someone has run these commands. On any machine that can pull normally,
the matrix failed immediately on a missing image and could not be run at all. The
defaults are the real registry names now; these imports are an override, never a
starting point.

Likewise `CA_BUNDLE` and `LM_FORCE_HTTPS_MIRRORS`: both are no-ops when unset, and
setting them without a TLS-intercepting proxy in front of you only produces confusing
failures. Do not export them "just in case".

If the build host genuinely cannot reach Docker Hub's blob CDN, import the official
Ubuntu base rootfs directly instead of pulling an image:

```sh
curl -sSLO https://cdimage.ubuntu.com/ubuntu-base/releases/22.04/release/ubuntu-base-22.04.4-base-amd64.tar.gz
docker import ubuntu-base-22.04.4-base-amd64.tar.gz lm-mail/ubuntu:22.04
docker build --network host \
  --build-arg BASE_IMAGE=lm-mail/ubuntu:22.04 \
  --build-arg APT_OVER_HTTPS=1 \
  -f packaging/Dockerfile.build-base -t lm-mail/build-base:22.04 packaging/
```

If the proxy intercepts TLS, drop its CA at `packaging/ca-bundle.crt` (gitignored)
before building, and export `CA_BUNDLE=/path/to/ca-bundle.crt` plus
`LM_FORCE_HTTPS_MIRRORS=1` when running the test matrix.

## Files

| File | Purpose |
| --- | --- |
| `Dockerfile.build-base` | Ubuntu 22.04 + Rust + WebKitGTK dev + appimagetool |
| `fetch-tools.sh` | Vendors build tools into `vendor/`, records checksums |
| `build-appimage.sh` | Closure resolution, WebKit relocation, packaging |
| `test-matrix.sh` | Headless launch test across distributions |
| `AppRun` | AppImage entry point — **must** chdir; see docs/spike Finding 3 |
| `make-icon.py` | Generates `icon.png` procedurally (original artwork) |
| `measure-relocation.sh` | ADR-0008's *costs*: path budget, closure size, helper presence |
| `sandbox-relocate.sh` | ADR-0008's *positive case* — the sandbox coming up from an absolute-path relocation. ⚠ Privileged container; read its header for what that does and does not prove |
| `repatch-webkit-path.py` | Re-points the shipped library's helper path to an absolute one, for the above |
| `probe-collate.c` | Derives the literal collation orders the self-test asserts, from the **bundled** ICU |
| `probe-sortkey.c` | Whether an ICU **sort key**'s byte order matches the UI's comparator — the premise of sorting by sender in SQL |
| `probe-offset.c` | What `LIMIT/OFFSET` costs at depth on the sender sort index. ⚠ Links the **bundled** SQLite out of `target/`, not the host's — a proxy is not a measurement. Carries three controls, one of them perturbation-tested |
| `probe-offset-mailbox.c` | The same, **filtered to one mailbox** — the query the user actually runs, and the one an index on `messages` alone cannot serve. Three shapes, required to agree before they are compared. Also covers the default `date_received` ordering |
| `probe-mm-churn.c` | The **write** cost of the answer those two imply: ingest, moves, deletes and the full locale recompute, across three index sets. ⚠ Requires the database to grow between sets, or an index under test was never created and its maintenance was never paid |
| `probe-recompute.c` | How to **schedule** the locale recompute. Reads from a second connection mid-flight; a chunked recompute is shown to expose an order that is neither the old nor the new one. ⚠ Refuses to report if the two locales order the fixture identically |
| `probe-recompute-full.c` | The same over **both** tables — 436k rows — because the messages-only figure had been scaled by reasoning and quoted three times. The estimate was low by a third |
| `perturb-probes.sh` | Breaks each of the five probes' controls deliberately and requires them to go red **with the right message**. 13/13. Never edits the repo — perturbations are applied to copies under `/tmp` |
| `perturb-ingest.sh` | Breaks message ingest, migration 0002 and the recompute in 18 deliberate ways and requires the named check to go red. ⚠ Requires **`0 passed; 1 failed`** *and* a specific message, so a crate that stopped compiling cannot be scored as a control firing. 19/19 with the baseline. Edits two files in place and restores on exit, including on Ctrl-C |
| `relocate-live.sh` | ADR-0008 on the **shipped** path: does the app relocate itself and come up sandboxed? Runs the real AppImage and reads its own verdict — unlike `sandbox-relocate.sh`, which builds the layout by hand. 4 rows, 15 checks. ⚠ Row 1 is a control in the same privileged container with relocation off; without it a container that isolates for its own reasons would make row 2 vacuous. ⚠ Row 4 caught a real defect the unit tests could not |
| `perturb-thread.sh` | 11 deliberate breakages of 04 §5's threading. ⚠ Three came back STILL GREEN on the first run and all three were one fixture flaw: every message shared a subject and a participant, so subject grouping re-merged whatever the perturbation broke and the tests could not tell "References worked" from "everything merged" |
| `perturb-mime.sh` | 17 deliberate breakages of the header parser. ⚠ **One row goes red by HANGING**, and the harness scores a timeout as RED rather than as something to investigate — a parser that never returns cannot fail an assertion. That row found a real infinite loop, and then found that the fixture guarding it had no input of the shape that reproduces |
| `perturb-relocate.sh` | 16 deliberate breakages of the relocation, each required to turn a named check red **with a specific message**. 17/17 with the baseline. ⚠ One row it replaced was STILL GREEN — an explicit `copy_mode` that looked like it kept the execute bit, while `fs::copy` was doing the work |
| `vm/run.sh` + `vm/m8.sh` | ADR-0008 **M8** — is an *unprivileged* user permitted to create the namespaces the sandbox needs? Boots a stock cloud image via a hand-rolled NoCloud seed (no libvirt, no SSH, no host port) and reads the result off the serial console. ⚠ The probe is a **ladder**: one invocation cannot tell a refused namespace from a created one that failed later |

### Fixtures the nine images cannot supply

Some properties are the same on all nine for structural reasons, and a matrix
that agrees nine times says nothing about them. Each gets a dedicated fixture
instead: `keyring-matrix.sh` (a real Secret Service),
`collate-locale-matrix.sh` (a really generated locale), `sandbox-relocate.sh`
(namespaces a container will not create). The perturbation harnesses —
`perturb-store.sh`, `perturb-secrets.sh`, `perturb-collate.sh`,
`perturb-selftest-gate.sh`, `perturb-sandbox.sh`, `perturb-sortkey.sh`,
`perturb-ingest.sh`, `perturb-relocate.sh`, `perturb-mime.sh`,
`perturb-thread.sh` — exist for the other half of
the same problem: a check nobody has watched fail.

`crates/lm-ingest/examples/measure-publish.rs` is the one measurement program
that is **not** a C probe, because the thing being measured is Rust: what the
recompute's publish transaction costs once it sweeps and guards, rather than the
bare one-row flip the C fixture timed. ⚠ Do not run it beside the matrix — nine
containers make it a measurement of the contention.
