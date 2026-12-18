# `lm-secrets` — secrets

[10 §2](../../docs/10-security-privacy.md#2-secret-handling-fr-102-fr-106).

## What exists

| Piece | State |
| --- | --- |
| `Secret` — wiped on drop, unprintable, unserialisable (§2.2) | done |
| Secret Service capability probe (§2.1) | done |
| Self-test gate: the app can say where a credential would go | done, **required** |
| Secret Service **storage** (§2.1) | not started — M1 |
| Encrypted `age` vault (§2.1) | not started — M1 |
| OAuth with PKCE (§2.3) | not started — M1 |

**This crate cannot keep a secret yet.** It reports a capability. Both storage
backends arrive with M1, when there is a credential whose shape is known rather
than guessed — `accounts.secret_handle` is one `TEXT NOT NULL`, while §2.3's
OAuth needs an access token, a refresh token and an expiry, and which of those
the handle names is not something to invent ahead of the code that stores them.

## Why the probe is a bus query

Because `dlopen("libsecret")` gives a **different answer on one of the nine
support images**, and the wrong one. Measured 2026-08-12: `libsecret-1.so.0` is
present on `archlinux:latest` — it is in the base image — and absent on the other
eight, while a Secret Service is on the bus for *none* of them. A library-probe
would report Arch as having a keyring it does not have, from the same binary that
reports the other eight correctly.

That is [Finding 12](../../docs/spike/README.md)'s shape, where `localeCompare`
degraded on one image for want of ICU data. **A library being installed says
nothing about a daemon being there to answer.**

`packaging/keyring-matrix.sh` asserts exactly this: row 5 puts the probe on Arch,
with `libsecret` present, and requires `absent`.

## The four outcomes

`Available` (a provider owns the name) and `Activatable` (the bus can start one)
both mean the keyring is usable — the second matters because a freshly
logged-in GNOME session has nothing running until something asks for a secret,
and calling that "absent" would send an ordinary user to the vault fallback.

`Absent` (bus answered, nothing there) and `NoSessionBus` (headless) both fall
back to the encrypted vault. `Unknown(why)` means the probe could not tell, which
is deliberately **not** the same as `Absent`: conflating them makes a broken probe
look like an ordinary machine without a keyring.

Every outcome names a backend. 10 §2.1's *"never a fallback: plaintext on disk"*
holds because the only alternative offered is the vault.

## The gate is required, but not on having a keyring

11 §2.1: "Launching on a system with no Secret Service must work." None of the
nine images has one, so requiring a keyring would fail every run — and a gate
passing on any outcome would watch nothing. The line is **could we tell**:
`Absent` and `NoSessionBus` pass, `Unknown` fails.

The count stays 71/71: like the store gate, this is a verdict-level field rather
than one of the frontend `checks[]`.

## Dependencies

`zeroize` (no dependencies of its own; hand-rolling wipe-on-drop is a footgun —
a plain overwrite in `Drop` is dead-store-eliminated) and `zbus` with
`default-features = false, features = ["tokio"]`.

That feature line is load-bearing twice over. zbus's default `async-io` would put
a **second executor** beside tokio, which 02 §4 rules out. And zbus speaks the
D-Bus wire protocol directly rather than binding `libdbus-1`, so nothing is added
to the AppImage's system-library contract (11 §2.1).

## Testing

```sh
docker run --rm -v "$PWD:/work" -w /work lm-mail/build-base:22.04 cargo test -p lm-secrets
bash packaging/keyring-matrix.sh      # the part that matters
bash packaging/perturb-secrets.sh
```

⚠️ **The unit tests cannot prove the probe works**, and neither can the matrix.
Both run where there is no Secret Service, so `fn probe() -> Absent` would pass
all of them. `keyring-matrix.sh` is what makes the negative result mean
something: six cases across three distributions, four distinct outcomes,
including a real `gnome-keyring` running and owning the name.

Perturbations S4 and S5 exist to prove that: under either, every unit test still
passes and all nine images still say `absent`, and only `keyring-matrix.sh` goes
red. See
[keyring-probe-2026-08-12.md](../../docs/spike/keyring-probe-2026-08-12.md).
