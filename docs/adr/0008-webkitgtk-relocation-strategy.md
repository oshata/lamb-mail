# ADR-0008 — Relocate WebKitGTK by absolute path into a per-user cache

**Status:** **accepted** · **Date:** 2026-08-11 · **Held 2026-08-12** · **Accepted 2026-08-13**

> **Accepted, with the sandbox gated on a capability probe rather than assumed.** The
> owner accepted this on 2026-08-13, after the measurements below (M1–M7) and against the
> one remaining unknown, which is recorded as **M8** rather than waited on. What is
> accepted is the *mechanism*: relocate by absolute path, retire the no-`chdir`
> constraint, and enable the WebKit sandbox **where `sandbox_capability` reports it can
> come up** — `absent` and `denied` are first-class outcomes that degrade to an
> unsandboxed renderer and say so, not error paths.
>
> **What acceptance does not claim.** The sandbox is not implemented, [R11](../13-roadmap.md)
> is not closed, and no user has one yet. Acceptance settles the *direction* so that M1 is
> not designed around a proposal. **The decision point for the implementation is still
> M1** — it must land before the first message is rendered, because retrofitting a
> security boundary onto a shipped renderer is the pattern this project rejects elsewhere.
>
> **Why it was not held for the VM.** See M8. The remaining measurement can resize the
> benefit and add a work item; it cannot change the verb, because the degradation path it
> would exercise is already built and asserted on nine images. Holding a fourth time for a
> fact that cannot flip the answer is a cost with no matching purchase.

## Context

[ADR-0001](0001-shell-tauri.md) bundles WebKitGTK to remove distribution version skew, and [ADR-0005](0005-appimage-reference-format.md) ships it as an AppImage. WebKitGTK spawns helper processes — `WebKitWebProcess`, `WebKitNetworkProcess`, `WebKitGPUProcess` — by a path **compiled into the library**. `WEBKIT_EXEC_PATH` does not override it on 2.50 ([spike Finding 3](../spike/README.md#finding-3--webkitgtk-250-ignores-webkit_exec_path-)).

The shipped workaround rewrites that compiled-in string to the **relative** `usr/libexec/webkit2gtk-4.1` and has `AppRun` chdir into the AppDir. It works, and it costs two things:

1. **The application may never `chdir()`.** A single `chdir` anywhere in app code breaks the webview at runtime, and nothing in the type system prevents one.
2. **The WebKit sandbox cannot be enabled.** [10 §4](../10-security-privacy.md#4-rendering-untrusted-content-fr-103-fr-104) describes a layered containment model whose layer 3 is process isolation for the renderer. It is currently **not in force** — measured on a real desktop, `WebKitWebProcess` shares all five namespaces with its parent ([real-desktop.md §4](../spike/real-desktop.md#4-the-webkit-sandbox-is-not-running-and-cannot-be-turned-on-)).

Those two costs have the same single root: **a relative path**. `bwrap` execs the web process inside a fresh mount namespace that does not contain the AppImage's mountpoint, so no working directory can make a relative path resolve there.

This is not theoretical. The alternative was built and run.

## Decision

**Proposed:** at first run, copy the bundled WebKitGTK closure into a short path under `$XDG_CACHE_HOME`, rewrite the compiled-in helper path to that **absolute** location, and enable the WebKit sandbox.

⚠️ **Implemented 2026-08-18, and this sentence is incomplete — see [M9](#m9-the-decision-could-not-be-implemented-as-written--2026-08-18).** It does not say *whose* copy of the library is rewritten, and the library is `NEEDED` by the application binary, so the process that needs the patched copy has already loaded an unpatched one. The app re-execs out of the cache.

Measured on Bazzite 44 / KDE Plasma 6.7.3 / Wayland / NVIDIA, launched from `/` with **no chdir at all** and `WEBKIT_FORCE_SANDBOX=1`:

```
exit 0, 32/32 checks
lm-mail
├─ WebKitNetworkProcess
├─ bwrap └─ bwrap └─ xdg-dbus-proxy
└─ bwrap └─ bwrap └─ WebKitWebProcess     ← user, mnt, pid, net namespaces all isolated
```

Both of Finding 3's constraints lift together, because they were the same constraint.

## Consequences

**Positive**
- **Layer 3 of the containment model becomes real** rather than described. This is the layer that matters most for FR-10.3/FR-10.4, because it is the one that contains a renderer compromise rather than trying to prevent it.
- **The no-`chdir` constraint disappears.** A rule enforced only by a comment and a test stops being load-bearing. ⚠ **Corrected 2026-08-18 (M9): it becomes *conditional*, not gone.** The fallback path still depends on it, and the fallback is reachable.
- The relocation stops depending on the process's working directory at all, which is a fragile thing for a security boundary to depend on.

**Negative**
- **A ~100 MB copy and a first-run delay**, neither measured yet.
- **A hard 40-byte limit on the cache path** — the compiled-in string slot is the length of `/usr/lib/x86_64-linux-gnu/webkit2gtk-4.1` and a replacement can only be shorter. `/home/alice/.cache/lmm/usr/libexec/wk` fits at 37; a longer home directory does not. **The implementation must fail loudly**: silently truncating an exec path is a security bug, not a cosmetic one.
- **The libexec directory must keep its depth relative to `usr/lib`**, because the helpers carry `$ORIGIN/../../lib` rpaths. Getting this wrong fails *silently* — blank window, self-test timeout, no loader error, and `ldd` still reporting every library resolved.
- **New failure modes to handle**: `~/.cache` full, read-only, or mounted `noexec`; cache invalidation on upgrade; two versions of the app racing on the same cache directory.
- **A new host dependency on `bwrap` and `xdg-dbus-proxy`.** WebKit execs both by compiled-in absolute path. Most desktops have them; a host that does not must degrade to an unsandboxed renderer rather than failing to start, and **that degradation path is untested**.
- Disk usage roughly doubles for the WebKit closure — once in the AppImage, once in the cache. ⚠ Measured at **209 MiB** (M3), and **~210 MiB rather than ~285 MiB** as shipped (M9): the app runs from the cache, so one copy serves it and the helpers.

**Neutral**
- The AppImage stays a single file; the cache is derived state and can be deleted at any time.
- **The matrix cannot verify any of this.** Containers restrict user namespaces, so a sandbox test there measures the container, not the app. Sandbox verification needs a real desktop, which means it needs a human or a VM with a session — this is exactly the class of check CI was never going to cover.

## Measurements, 2026-08-12

Four of the costs above were recorded as estimates or as unmeasured. They are
now measured, in the pinned build container against the shipped AppDir. **Two of
the four were wrong, in opposite directions.**

### M1. The string slots are exactly 40 and 57 bytes

```
 40  /usr/lib/x86_64-linux-gnu/webkit2gtk-4.1
 57  /usr/lib/x86_64-linux-gnu/webkit2gtk-4.1/injected-bundle/
```

Both are patched from the same prefix, so the binding constraint is a single
one: **the absolute libexec directory must be ≤ 40 bytes.**

### M2. The 40-byte limit is far less binding than this ADR assumed ✅

The *Negative* above takes `/home/alice/.cache/lmm/usr/libexec/wk` (37) as the
model and concludes "a longer home directory does not [fit]". That example
spends **15 of its 40 bytes on the `/usr/libexec/wk` suffix**, which exists only
to satisfy the helpers' `$ORIGIN/../../lib` rpath.

We set those rpaths ourselves with `patchelf`. Re-pointing them one level
shallower allows the helpers to sit at `<ROOT>/w` — a **2-byte** suffix.
Verified end to end: helpers copied to a 35-byte path, rpath set to
`$ORIGIN/../lib`, **0 unresolved libraries** for both `WebKitWebProcess` and
`WebKitNetworkProcess`, and the binary execs (a loader failure would be 127).

| Layout | Suffix | Budget left for the cache root |
| --- | --- | --- |
| This ADR's example, `/usr/libexec/wk` | 15 | 25 bytes |
| Minimal, `/w`, rpath `$ORIGIN/../lib` | 2 | **38 bytes** |

With `$XDG_CACHE_HOME` at its default and a 3-character app directory, the root
is `$HOME/.cache/lmm` — so the real constraint is **`$HOME` ≤ 27 bytes**, i.e.
usernames up to **21 characters** under `/home/`, rather than the ~8 the
worked example implies. It still has to fail loudly, and enterprise layouts
(`/home/ad.example.com/jsmith` is 27, exactly at the limit) still break it — but
this is a much smaller obstacle than the ADR currently presents.

### M3. The copy is 209 MiB, not "~100 MB" ❌

| Path | Size |
| --- | --- |
| `usr/libexec` (the helpers alone) | 260 KiB |
| `usr/lib` (what the helpers need) | 210 MiB |
| **Total that must exist inside the sandbox** | **209.4 MiB** |

The helpers are nothing; the closure they load is everything, and it must be
copied because `bwrap` execs them in a mount namespace that does not contain the
AppImage's mountpoint. So the "disk usage roughly doubles" consequence is
**76 MiB installed → ~285 MiB**, and the ADR's estimate is out by a factor of two.

`cp -a` of the closure took **0.15 s** warm on NVMe — the first-run delay is
disk-bandwidth-bound, so budget ~2 s on a 100 MB/s device rather than the
"poor first impression" the open question implies. Not measured cold or on
spinning rust.

### M4. The degradation path IS matrix-testable ✅

The ADR says the new dependency on `bwrap` and `xdg-dbus-proxy` must "degrade to
an unsandboxed renderer rather than failing to start, and **that degradation path
is untested**" — and, separately, that "the matrix cannot verify any of this".

The second is true of the *sandbox*, and remains true: containers restrict user
namespaces, so a sandbox test there measures the container. It is **not** true of
the degradation path. Measured presence of the two helpers across the support
matrix:

| Images | `bwrap` / `xdg-dbus-proxy` |
| --- | --- |
| ubuntu 22.04 & 24.04, debian 12 & 13, fedora 41 & 42, arch, tumbleweed | **absent** |
| linuxmintd/mint22-amd64 | present |

Eight of the nine already are the negative case, and one is the positive, from
the same binary. **The matrix can gate "no `bwrap` still starts, unsandboxed, and
says so"** without a desktop or a human. (These are base images rather than
desktop installs — a real desktop usually has `bwrap`, often via Flatpak — which
is precisely what makes them a convenient negative fixture.)

### M5. The fixture is built, and the "says so" half is now real — 2026-08-13

M4 said the matrix *can* gate this. It now does, and the part that was missing
was not the `bwrap` probe but the second half of the sentence: **the app said
nothing about its own containment**, so there was nothing to gate.

`sandbox_health()` reports, in every verdict: whether `/usr/bin/bwrap` and
`/usr/bin/xdg-dbus-proxy` exist at the paths WebKitGTK has *compiled in*; whether
a `WebKitWebProcess` descended from us was found at all; and which of the five
namespaces it shares with the main process. `test-matrix.sh` prints the pair on
every verdict line and **asserts** two things:

| Assertion | Why it is a gate rather than a note |
| --- | --- |
| `bwrap` present on Mint, absent on the other eight | M4's split is the fixture. A fixture nobody checks rots — if Mint dropped `bwrap`, or another image gained it, the "eight negative, one positive" property would be gone and nothing would say so |
| `renderer_isolated` false on all nine | Pre-ADR-0008 it *cannot* be true: the relative helper path makes the sandbox unenableable, and containers restrict user namespaces besides. A binary claiming containment here is overstating it, and a security report must never err generous |

⚠️ **`ok` deliberately does not mean "the renderer is contained."** It means the
measurement is valid. Requiring containment would fail all nine images for a
property the design does not yet claim. What is required is that we could *tell* —
because "not isolated" and "never looked" are the same string in a report, and
only one of them stops being true when the sandbox is turned on.

That distinction earned itself immediately. The first implementation identified
the renderer by `/proc/<pid>/comm`, which the kernel truncates to **15
characters**, and `WebKitWebProcess` is 16 — so it matched nothing, on all nine
images. Because `ok` meant "measured" rather than "unisolated", the run went red
with `no WebKitWebProcess descended from this process` instead of recording
`renderer_isolated: false` nine times, which is what it would have meant and
would have been indistinguishable from the truth. It is identified by
`cmdline[0]`'s basename now, with the truncated form asserted as a *negative* in
a unit test so nobody re-introduces it.

⚠️ **When this ADR is implemented, the matrix goes red on purpose.** The
`renderer_isolated` pin is the trigger: flipping it is how the transition gets
made deliberately, with the sandbox verified on a real session, rather than
discovered months later. Perturbation-tested in
[`packaging/perturb-sandbox.sh`](../../packaging/perturb-sandbox.sh).

**What this does not do.** It does not verify the sandbox. It cannot: containers
restrict user namespaces, so the positive case still needs a real session. What
it does is make the *negative* case continuously true rather than assumed, and
give the eventual positive case something to be measured against.

### M6. The sandbox comes up from an absolute-path relocation — reproducibly — 2026-08-13

*What would settle it* (below) asks for the one thing none of the above supplies:
the sandbox actually working, from an absolute-path relocation, more than once.
`bash packaging/sandbox-relocate.sh` now supplies it in ~12 minutes from the
shipped AppDir, **3 rows as required, 0 wrong**. Full write-up:
[sandbox-relocation-2026-08-13.md](../spike/sandbox-relocation-2026-08-13.md).

**The "cannot be measured in a container" premise is true in three configurations
and false in the fourth.** Default docker denies `bwrap` outright; docker with
seccomp and AppArmor unconfined, and rootless podman, both allow a single `bwrap`
and fail the **nested** one WebKit actually uses (`Can't mount proc on
/newroot/proc`); `docker --privileged` reaches it. So the fixture is privileged,
and that is the exact boundary of its authority.

| Row | Measured | Required | |
| --- | --- | --- | --- |
| control — shipped relative path | `bwrap` could not exec the relative path | not isolated, **and for the predicted reason** | ✓ |
| relocated to `/root/.cache/lmm` (16 bytes) | `renderer_isolated=true` | `renderer_isolated=true` | ✓ |
| relocated to `/usr/lmm` (8 bytes) | `renderer_isolated=true` | `renderer_isolated=true` | ✓ |

The control is what makes the other two mean anything, and it asserts the
*mechanism* of the failure rather than its absence — this ADR's *Context* section,
observed:

```
bwrap: execvp usr/libexec/webkit2gtk-4.1/WebKitWebProcess: No such file or directory
```

Relocated, the app reports `renderer_isolated: true` with `mnt, pid, net`
unshared, the process tree matches the one in *Decision*, and the full self-test
still passes — contained *and* working, on both a `$XDG_CACHE_HOME` root and a
`/usr` control.

⚠️ **The user namespace is shared in this fixture and was isolated on the
desktop.** With real `CAP_SYS_ADMIN`, `bwrap` does not need `CLONE_NEWUSER` to
create the others, so it does not create one. Three of the four separations
reproduce; the fourth — the one that makes the other three hold against a
compromised renderer — does not. **This is the sharpest argument for a VM**, and
a much narrower one than "a VM would be more realistic".

⚠️ **A third helper state exists that M4/M5 do not model: present, and denied.**
`bwrap` installed at the compiled-in path, namespace creation refused anyway.
Default docker is in that state and so is **Ubuntu 24.04**
(`kernel.apparmor_restrict_unprivileged_userns=1`). A path-existence check
reports `bwrap: true` there and implies a sandbox that will never come up, so
open question 3's degradation branch has to key on *can a namespace be created*,
not on *does a file exist*. That is one syscall, and default-seccomp containers
are a free negative fixture for it — no VM needed for this part.

M3 is corroborated in passing: the 210 MiB copy took **201 ms** and **255 ms**.

### M7. Presence is not capability, and there is a third state — 2026-08-13

M4 and M5 gate on whether `bwrap` **exists** at the path WebKitGTK execs. That is
two states where there are three, and the missing one is not exotic:

| State | Meaning | Where |
| --- | --- | --- |
| `absent` | no `bwrap` at the compiled-in path | eight support images |
| **`denied`** | **present, and creating the namespaces fails anyway** | **Mint here; Ubuntu 24.04 in the real world** |
| `usable` | present, and a minimal unshare succeeds | an ordinary desktop |

Ubuntu 24.04 ships `kernel.apparmor_restrict_unprivileged_userns=1`. A
file-existence check reports `bwrap: true` there and implies a sandbox that can
never come up — the same shape as the keyring reporting `absent` on nine images
structurally unable to host one. **Open question 3's degradation branch has to
key on whether a namespace can be CREATED**, and it now does:
`sandbox_capability` is reported per image and the matrix asserts `absent` on
eight and **`denied` on Mint**.

⚠️ **It is measured by attempting the unshare, never inferred from a sysctl.**
Measured in default Docker: `/proc/sys/user/max_user_namespaces` reads
**255889** — "plenty permitted" — while `bwrap` fails regardless, because
seccomp refuses the call and the sysctl knows nothing about that. Even `bwrap`'s
own diagnostic blames the kernel (*"likely because the kernel does not allow
non-privileged user namespaces"*) and the kernel is not what refused. Any probe
built on that sysctl would report a usable sandbox on precisely the machines
this state exists to identify.

⚠️ The probe invocation was **verified in both directions before being trusted**.
The first draft, `bwrap --unshare-user --unshare-net true`, fails on a perfectly
capable host with `execvp true: No such file or directory` — the new namespace
has no filesystem bound, so `true` is not there to exec. It returned 1 on a
permitted host, a denied container and a privileged container alike: a probe
that could not distinguish anything, reporting confidently. With `--dev-bind / /`
the exec is reliable and the remaining failure is about namespaces — host **0**,
default Docker **1**, privileged Docker **0**.

⚠️ Asserting `denied` on Mint pins **Docker's default seccomp profile**, which is
the harness's property rather than the app's. Deliberate, and the same trade
already accepted for `bwrap=present` (which pins Mint's package set): a fixture
nobody checks rots.

### M8. What acceptance did NOT wait for, and the condition that would reopen this — 2026-08-13

Accepting with a named unknown is only honest if the unknown is named precisely, so
here it is. **Nothing in this ADR has measured whether an *unprivileged* user is
permitted to create the namespaces.** Every positive row above was produced with
`CAP_SYS_ADMIN`:

| Evidence | Privilege | What it therefore cannot say |
| --- | --- | --- |
| M6's 3/3 relocation rows | `docker --privileged` | whether an ordinary user is permitted; the `user` namespace is *shared*, because privileged `bwrap` never needs `CLONE_NEWUSER` |
| The real-desktop observation | one user, one distro (Bazzite 44) | whether that generalises |
| M7's `sandbox_capability` probe | measures *this* host honestly | it is a probe, not a survey — nine container rows share one kernel |

**Why this does not block acceptance.** The unknown is "how many users get layer 3",
not "does the mechanism work". All three answers — `absent`, `denied`, `usable` — are
already modelled by M7, asserted on nine images, and degrade to an unsandboxed
renderer that reports itself. A distro that refuses is a *supported* outcome of the
accepted design, not a refutation of it.

**The condition that would reopen this ADR**, stated so a future session can test it
rather than re-argue it:

> If `denied` proves to be the **majority** case across stock distributions — rather
> than an Ubuntu-family quirk — then this ADR is paying 209 MiB, a 27-byte `$HOME`
> ceiling and cache-invalidation-on-upgrade for a boundary most users never get, and
> the trade no longer holds. **Reopen it.**

### ✅ M8 answered — 2026-08-13. The condition is NOT met.

Three VMs (`bash packaging/vm/run.sh`), write-up in
[m8-vm-2026-08-13.md](../spike/m8-vm-2026-08-13.md):

| | Ubuntu 24.04.4 | Debian 13 | Arch |
| --- | --- | --- | --- |
| `bwrap --unshare-all`, unprivileged | **1** | 0 | 0 |
| same binary from `$HOME` | **1** | 0 | 0 |
| verdict | **denied** | usable | usable |

**One of three. An Ubuntu-family policy, not the common case — the ADR stands.**

⚠️ **M7's stated mechanism above is wrong, and the correction matters.** Ubuntu does
ship `apparmor_restrict_unprivileged_userns=1`, but it does **not** refuse namespace
creation:

```
unshare --user (create only)                    -> 0
unshare --user --map-root-user (write uid_map)  -> 1  Operation not permitted
bwrap --unshare-user                            -> 1  setting up uid map: Permission denied
```

Creation succeeds; the **`uid_map` write** is refused. A probe that asks "can I
create a user namespace" — the obvious thing to write — returns **0 on Ubuntu 24.04**
and would report `usable` on exactly the machines where the sandbox can never come
up. ✅ The shipped probe is unaffected: `bwrap --dev-bind / / --unshare-user
--unshare-net true` is a full `bwrap` startup, fails at the `uid_map` step, and
reports `denied` correctly.

⚠️ **There is no route to yes for an AppImage without root.** The unprofiled copy
under `$HOME` behaves identically to the packaged binary, so the AppArmor restriction
is not profile-path-based in any way this project can exploit. On stock Ubuntu 24.04
an AppImage cannot obtain a sandbox at all; the only route is a root-installed
AppArmor profile, which collides with [ADR-0005](0005-appimage-reference-format.md)
making the single-file AppImage the *reference* format. Not fatal — those users get
an honest unsandboxed renderer, which is what the degradation path is for — but it is
a real constraint and it is new.

⚠️ Fedora and openSUSE remain unmeasured: Fedora's mirror is behind an anti-bot
challenge, so Arch was used as the third family. Neither is *expected* to differ, and
that expectation is the kind this ADR has twice been wrong to trust.

Measuring that needs **three** cloud images (Ubuntu 24.04, Fedora 42, Debian 13), not
one; containers share the host kernel, so it cannot be done here. The route on this
host is a hand-rolled NoCloud seed ISO with `genisoimage` and a direct
`qemu-system-x86_64` line — checked 2026-08-13: KVM present, qemu 10.2.2,
`genisoimage`/`mkisofs`/`xorriso` present, 745 GB free on `/var`; `virt-install` and
`cloud-localds` are **missing** and Bazzite is immutable, so libvirt's convenience
layer costs a reboot and is not worth one.

⚠️ **Two reasons the expected answer is less predictable than M7 implies**, and both
are why this is deferred rather than declared:

1. **Ubuntu's restriction is AppArmor-profile-based, not a flat denial.** Whether an
   AppImage — an arbitrary, unprofiled binary under `$HOME` — has *any* route to yes
   without a root-installed profile is unmeasured anywhere in this repo. If the only
   route is a root install, that collides with [ADR-0005](0005-appimage-reference-format.md)
   making the single-file AppImage the *reference* format, and it is a new constraint
   rather than a confirmation of a known one. **This is the row worth a VM session**;
   "does Ubuntu say no" is not.
2. **Some distributions ship `bubblewrap` setuid-root**, in which case it never needs
   `CLONE_NEWUSER` and the answer is a third thing this ADR does not model — a sandbox
   that comes up on a host whose unprivileged-userns policy says it should not.

## M9. The decision could not be implemented as written — 2026-08-18

**Implemented, and the ADR was wrong about one thing that only shows up in code.**

This ADR says: *"at first run, copy the bundled WebKitGTK closure into a short
path under `$XDG_CACHE_HOME`, rewrite the compiled-in helper path to that
**absolute** location, and enable the WebKit sandbox."*

It never says **whose copy of the library** gets rewritten, and that is the whole
difficulty:

```
$ readelf -d dist/Lm-mail.AppDir/usr/bin/lm-mail | grep -i webkit
 NEEDED    libwebkit2gtk-4.1.so.0
```

`libwebkit2gtk-4.1.so.0` is a **`NEEDED` entry on the application binary**, so
the dynamic linker maps it before `main` is entered. A process cannot rewrite the
compiled-in helper path of a library it has already loaded, and there is no
environment escape — `WEBKIT_EXEC_PATH` does not appear anywhere in the shipped
library, which is the measurement behind `AppRun`'s comment that WebKitGTK 2.50
ignores it. (`WEBKIT_INJECTED_BUNDLE_PATH` *does* exist, but it covers the
57-byte bundle slot, not the 40-byte helper-exec one.)

M6's fixture never meets this because it patches the AppDir and *then* starts the
app. **A shipped binary has no equivalent moment.**

### What was done instead

**The app re-execs itself out of the cache**, which is the only way for the
running process to hold a patched library. Two deviations from the text above,
both deliberate:

1. **The app executes from `$XDG_CACHE_HOME`.** Anything that can write the cache
   can replace the binary the user runs. The cache is trusted because it is mode
   `0700` under the user's own directory — not because anything verifies it — and
   `lm-relocate` refuses a root that is wider than `0700` or is a symlink. The
   marginal exposure on a single-user desktop is small (anything able to write
   `~/.cache` can already write `~/.config/autostart`), but it is a change in what
   *"single-file AppImage"* means at runtime and it is recorded rather than
   assumed away.
2. **The no-`chdir` rule becomes conditional rather than retired.** *Consequences*
   above says it "disappears". It does not: the fallback path still relies on it,
   and the fallback is reachable — `noexec`, a full disk, an over-long `$HOME`.
   Retiring it entirely would mean an app that refuses to start over a `noexec`
   cache, which is a worse outcome than one that renders mail unsandboxed and
   says so.

### The layout, and the footgun it removes

*Consequences* warns that the libexec directory "must keep its depth relative to
`usr/lib`" and that getting it wrong **fails silently** — blank window, self-test
timeout, no loader error, `ldd` still resolving everything. M2 then proposed a
2-byte `/w` suffix with the helpers' rpath re-pointed to `$ORIGIN/../lib`.

The implementation does **not** take M2's layout, and the reason is that footgun.
The cache preserves the AppDir's depth:

```
<ROOT>/lib/        usr/lib, with libwebkit2gtk patched to <ROOT>/w/k
<ROOT>/bin/lm-mail rpath $ORIGIN/../lib    -> <ROOT>/lib
<ROOT>/w/k/        rpath $ORIGIN/../../lib -> <ROOT>/lib
```

so the rpaths `build-appimage.sh` already sets resolve unchanged and **there is
no `patchelf` at build time or at run time**. The silent-failure mode is removed
by construction rather than by care. It costs 2 bytes of budget — 36 instead of
38, i.e. `$HOME` ≤ 25 — which is a fair price.

⚠ **M3's "76 MiB → ~285 MiB" is too pessimistic for what shipped.** M6's fixture
keeps `usr/lib` in the AppDir *and* duplicates it into the cache. Running from
the cache means one copy serves the app and the helpers: **~210 MiB**, not 285.

### Measured on the shipped path — `bash packaging/relocate-live.sh`

**15 rows, 0 wrong**, on `linuxmintd/mint22-amd64` (the one support image
carrying both `bwrap` and `xdg-dbus-proxy` at the compiled-in paths), privileged
— the same limit M6 carries, and for the same reason.

| Row | | Result |
| --- | --- | --- |
| 1 | **CONTROL** — `LM_MAIL_NO_RELOCATE=1`, same privileged container | `fallback`, `renderer_isolated=false` ✓ |
| 2 | the app relocating itself | `relocated`, `sandbox_capability=usable`, **`renderer_isolated=true`** ✓ |
| 3 | an over-long cache root | `fallback`, app still passes, reason names the fix ✓ |
| 4 | a world-writable cache | `fallback`, app still passes ✓ |

Isolated namespaces on row 2: `mnt`, `pid`, `net`. `user` is **shared**, exactly
as M6 recorded — a privileged `bwrap` holds `CAP_SYS_ADMIN` and never needs
`CLONE_NEWUSER`. So this fixture proves the *mechanism from the shipped code*,
and M8's VMs remain the evidence for the *policy* question.

⚠️ **Row 1 is not optional.** A privileged container could isolate a renderer for
reasons of its own, and row 2 would then be green while proving nothing.

⚠️ **Row 4 found a real defect, and the unit tests could not.** The permission
check ran only on the path that *reuses* a current cache; a world-writable
directory with no valid stamp went down the rebuild path, where it was
`remove_dir_all`ed and replaced — and the replacement was `0700`, so the check
passed. The unit test missed it because it built a good cache and then widened
it, which exercises the other path. Fixed, and `perturb-relocate.sh` **P9**
reproduces the original defect and requires the test to go red.

### The nine-image matrix is unchanged, and that is the correct outcome

Implementing this was expected to turn the matrix red via the
`renderer_isolated` pin. **It does not, and the reason is worth stating:** `bwrap`
is absent on eight images and `denied` on Mint (M7), so `sandbox_capability` is
never `usable` there and the app never asks for a sandbox. `iso=no` remains the
right assertion on all nine.

What the matrix *does* now cover is the relocation itself — `relocated` on all
nine, on nine distributions, including the 210 MiB copy and the re-exec.

## Alternatives considered

**Keep the relative path; leave the sandbox off.** The status quo, and defensible *today*: this is a shell spike with no mail, so no untrusted HTML reaches the reading pane and nothing is currently exposed. Rejected as a destination rather than a waypoint — the gap has to close before M1 renders its first message, and discovering the cost then is worse than paying it now.

**Patch the path to a fixed location under `/tmp`.** Resolves inside the sandbox and is the simplest change of all. **Rejected on security**, as [Finding 3](../spike/README.md#finding-3--webkitgtk-250-ignores-webkit_exec_path-) already rejected it: a predictable world-writable path lets a local attacker pre-create it and have WebKit exec their binary. Enabling a sandbox by way of a local exec primitive is a net loss.

**Build WebKitGTK ourselves with an `$ORIGIN`-relative libexec dir.** The durable fix. It removes the string patching, the cache copy, the 40-byte limit, and the depth constraint in one move, and it is the only option that stops this being a workaround at all. Rejected *for now* on cost: WebKit builds are long, the maintenance burden is continuous, and it is a multi-week commitment that should be scheduled deliberately. **This ADR should be revisited when that build is scheduled** — if it happens before 1.0, the cache copy is dead weight.

**Don't bundle WebKitGTK; use the host's.** Reintroduces risk R1 in full, which is the reason ADR-0001 bundles it. The nine-image matrix exists to prove the bundling works; unbundling discards that.

**Ship a Flatpak instead, where the sandbox is the platform's job.** Already on the roadmap for 1.1. Does not help the AppImage, which [ADR-0005](0005-appimage-reference-format.md) makes the *reference* format — the format most users will actually run.

## Open questions

**Accepted 2026-08-13, so these are now the implementation's agenda rather than
grounds for holding the decision.** Questions 1 and 2 have to be answered by code
before M1; question 3's detection half is done and its behaviour half cannot be
exercised until there is something to degrade *from*; question 4 is answered.

1. **When does the copy happen** — first run, install, or lazily on first webview creation? Now a smaller question than it looked: the copy is disk-bandwidth-bound at 209 MiB (~0.15 s warm on NVMe, ~2 s at 100 MB/s), not a multi-second stall. Lazily-on-first-webview is still probably right, because it is also the point at which failure has somewhere to be reported.
2. **What invalidates it** — version stamp, content hash, or mtime? Untouched by the measurements. A stale cache after an upgrade means running an old engine with new application code, and 209 MiB is too much to re-copy on every launch to dodge the question.
3. ~~**What happens when it cannot work**~~ **— the DETECTION is answered 2026-08-13; see also M7, which corrected what "cannot work" even means.** The answer is still "run unsandboxed and say so", and M5 makes *"and say so"* real: the app now reports its own containment and the matrix asserts it on all nine. The **missing-`bwrap`** branch is gated. ⚠️ What remains untested is the *behaviour* on that branch, because there is no code that tries to sandbox yet — the degradation path cannot be exercised until there is something to degrade from. `noexec`, a full disk and an over-long path still need their own fixtures, and none of them is the matrix's to supply.
4. ~~**Is the sandbox worth it before M1?**~~ **Answered 2026-08-13: yes, and the acceptance is what answers it.** Nothing renders untrusted HTML *yet*, which is precisely the window in which the boundary is cheap to build — retrofitting one onto a shipped renderer is exactly the pattern [ADR-0007](0007-approval-at-capability-layer.md) rejects for the LLM layer. ⚠ What "worth it" does **not** mean: that every user gets a contained renderer. On an `absent` or `denied` host the answer is an honest unsandboxed report, and M8 is the measurement of how common that is.

### What would settle it

~~The one thing none of this can supply is **the sandbox actually working from an
absolute-path relocation**.~~ **Supplied 2026-08-13 for the mechanism — M6.**
`packaging/sandbox-relocate.sh` reproduces it on demand from the shipped AppDir,
with a control row that asserts the predicted failure rather than merely its
absence. The central claim no longer rests on a single manual observation.

What is left is narrower and better defined than "a VM with a session":

1. **Policy** — is an *unprivileged* user on a stock distribution permitted?
   Containers share the host kernel, so this is a VM question. Ubuntu 24.04 is
   expected to say **no**.
2. **The user namespace** — reproduced everywhere except where it matters most.
   Same VM.
3. **Session integration** — portals, real bus, GPU process, Wayland. A VM with a
   desktop, or a human at one.

**Settled 2026-08-13.** The measurements removed the two objections that looked
strongest on paper (an impractical path budget, and the matrix being unable to
see any of it), enlarged one that was understated (209 MiB, not 100), and retired
the fixture blocker for the mechanism. The remaining objection was never "can
this work" but **"is a user allowed to"** — and M8 records why that question
resizes the benefit without changing the answer, along with the condition under
which it would.

**What the acceptance buys immediately**, before a line of relocation code exists:
M1 can be designed against a decided renderer boundary instead of a proposal, and
the no-`chdir` rule stops being a permanent constraint of unknown lifetime and
becomes one with a scheduled end.
