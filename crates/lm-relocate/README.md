# `lm-relocate`

[ADR-0008](../../docs/adr/0008-webkitgtk-relocation-strategy.md) — relocating the
WebKitGTK closure so the renderer can be sandboxed.

Evidence: [relocation-2026-08-18.md](../../docs/spike/relocation-2026-08-18.md),
and ADR-0008 M9.

## The one thing to know before reading the code

**This crate decides which binary the user executes.** The app re-execs out of
`$XDG_CACHE_HOME`, and that is not a design flourish — it is forced:

```
$ readelf -d dist/Lm-mail.AppDir/usr/bin/lm-mail | grep -i webkit
 NEEDED    libwebkit2gtk-4.1.so.0
```

`libwebkit2gtk-4.1.so.0` is a `NEEDED` entry on the application binary, so the
dynamic linker maps it before `main` is entered. WebKitGTK 2.50 spawns its
helpers by a path **compiled into that library**, and there is no environment
override — `WEBKIT_EXEC_PATH` does not appear in the shipped library at all. A
process cannot rewrite the helper path of a library it has already loaded, so the
only way to run with a patched one is to run from a directory we wrote first.

`packaging/sandbox-relocate.sh` never meets this problem because it patches the
AppDir and *then* launches. A shipped binary has no equivalent moment. ADR-0008
did not say this, and M9 records it.

## Two properties that are not obvious

**The cache is trusted because of its permissions, not because it is verified.**
The [`Stamp`] answers *"is this cache from the AppImage I am running?"* — ADR-0008
open question 2, a stale cache being an old engine under new application code. It
is **not** an integrity check: anything able to rewrite the library can rewrite
the stamp beside it. `build` refuses a root that is wider than `0700` or is a
symlink, and that is the actual control.

**The helpers sit exactly two levels under the cache root**, with `lib` beside
them, so the rpath `build-appimage.sh` already sets (`$ORIGIN/../../lib`)
resolves unchanged. That means **no `patchelf` at build time or at run time**.
ADR-0008 M2 measured a shallower layout that saves 2 bytes of path budget and
needs an rpath edit; this crate spends the 2 bytes instead, because ADR-0008's
scariest consequence is that getting the depth wrong fails *silently* — blank
window, self-test timeout, no loader error, and `ldd` still reporting every
library resolved. Preserving the depth removes that class of bug by construction
rather than by care.

## Everything that can go wrong is a degradation

`Fallback` is not an error type. An over-long `$HOME`, a `noexec` cache, a full
disk, a world-writable cache root — each of these produces an app that renders
mail the old way, unsandboxed, and **says so** in the verdict. An app that
refused to start over any of them would be the worse outcome, and ADR-0008's
degradation path is explicitly "run unsandboxed and say so".

The one thing that is never a degradation: **a truncated exec path.** A shortened
path names a shorter directory, which somebody else may be able to create.
`patch` refuses; it never writes a short one.

## Testing

```sh
docker run --rm --network host -v "$PWD:/work" -v lm-mail-cargo:/root/.cargo-reg \
  -w /work -e CARGO_HOME=/root/.cargo-reg lm-mail/build-base:22.04 \
  bash -lc 'export PATH=/root/.cargo/bin:$PATH; cargo test -p lm-relocate'
```

Then the two things that decide whether those tests are worth anything:

```sh
docker run --rm --network host -v "$PWD:/work" -v lm-mail-cargo:/root/.cargo-reg \
  -w /work -e CARGO_HOME=/root/.cargo-reg lm-mail/build-base:22.04 \
  bash packaging/perturb-relocate.sh
```

```sh
bash packaging/relocate-live.sh
```

⚠️ **`relocate-live.sh` found a defect the unit tests could not.** The permission
check ran only on the path that *reuses* a current cache; a world-writable
directory with no valid stamp went down the rebuild path and was deleted and
replaced. The unit test missed it because it built a good cache and then widened
it — which exercises the other path. `perturb-relocate.sh` **P9** now reproduces
the original defect.

⚠️ **`perturb-relocate.sh` also found a check that could not fail.** An explicit
`copy_mode` after `fs::copy` looked like the thing keeping the execute bit on the
helpers. It was not — `fs::copy` carries the mode — so the assertion passed with
the call neutered. The call is gone and P13 perturbs the copy itself.

## Deliberately not here

- **No integrity verification of the cache.** See above: it would not be a
  control, and it would cost a hash crate on the path that chooses the binary.
- **No `patchelf`, no ELF parsing.** The patch is a byte substitution into a
  NUL-padded slot whose size is *measured from the library*, never assumed.
- **No cleanup of old caches.** The cache is derived state and can be deleted at
  any time; a reaper is a thing to write when there is more than one version of
  it to reap.
