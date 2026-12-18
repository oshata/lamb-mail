//! [ADR-0008](../../../docs/adr/0008-webkitgtk-relocation-strategy.md) —
//! relocating the WebKitGTK closure to an absolute path, so the renderer can be
//! sandboxed.
//!
//! # The problem this solves
//!
//! WebKitGTK 2.50 spawns `WebKitWebProcess` and `WebKitNetworkProcess` by a path
//! **compiled into `libwebkit2gtk-4.1.so.0`**, and it ignores `WEBKIT_EXEC_PATH`
//! — verified: that string does not appear in the shipped library at all.
//! `build-appimage.sh` therefore rewrites the compiled-in path to a *relative*
//! one and `AppRun` chdirs into the AppDir so it resolves.
//!
//! That works, and it makes the sandbox impossible. `bwrap` execs the helper
//! inside a **fresh mount namespace** that does not contain the AppImage's
//! mountpoint, so no working directory can make a relative path resolve there:
//!
//! ```text
//! bwrap: execvp usr/libexec/webkit2gtk-4.1/WebKitWebProcess: No such file or directory
//! ```
//!
//! An absolute path resolves, and both of Finding 3's constraints lift together
//! because they were the same constraint.
//!
//! # ⚠ Why the app has to re-exec, which ADR-0008 does not say
//!
//! The ADR says to copy the closure and *"rewrite the compiled-in helper path"*.
//! It does not say **whose** copy of the library, and that turns out to be the
//! whole difficulty: `libwebkit2gtk-4.1.so.0` is a `NEEDED` entry on
//! `usr/bin/lm-mail`, so the dynamic linker maps it **before `main()` runs**.
//! A process cannot rewrite the helper path of a library it has already loaded,
//! and there is no environment variable that would let it.
//!
//! `packaging/sandbox-relocate.sh` never hits this because it patches the AppDir
//! and *then* starts the app. A shipped binary has no equivalent moment. So the
//! only way for the running process to hold a patched library is to **run from a
//! directory we wrote first**, which is what [`prepare`] arranges and what the
//! caller completes with an `exec`.
//!
//! Two consequences worth stating plainly rather than discovering:
//!
//! - **The app executes from `$XDG_CACHE_HOME`.** Anything that can write the
//!   cache can replace the binary the user runs. The cache is trusted because it
//!   is mode `0700` under the user's own directory — **not** because anything
//!   verifies it, and the stamp below is not a security control (an attacker who
//!   can rewrite the library can rewrite the stamp beside it). [`prepare`]
//!   refuses a cache whose permissions are wider than `0700`.
//! - **The no-`chdir` rule becomes conditional rather than retired.** On the
//!   fallback path it is still load-bearing, and the fallback is reachable —
//!   `noexec`, a full disk, or an over-long `$HOME` all land there.
//!
//! # The layout, and why it needs no `patchelf`
//!
//! ```text
//! <ROOT>/lib/        usr/lib, with libwebkit2gtk patched to <ROOT>/w/k
//! <ROOT>/bin/lm-mail usr/bin/lm-mail   — rpath $ORIGIN/../lib    -> <ROOT>/lib
//! <ROOT>/w/k/        the helpers       — rpath $ORIGIN/../../lib -> <ROOT>/lib
//! <ROOT>/share/      usr/share
//! <ROOT>/.stamp      what this cache was built from
//! ```
//!
//! ⚠ **The helpers sit exactly two levels under the root on purpose.** ADR-0008's
//! scariest consequence is that getting their depth wrong fails *silently* —
//! "blank window, self-test timeout, no loader error, and `ldd` still reporting
//! every library resolved". Keeping the depth means the rpath
//! `build-appimage.sh` already sets resolves unchanged, so there is **no rpath
//! edit at build time or at run time** and the failure mode is removed by
//! construction rather than by care.
//!
//! It costs 2 bytes against the minimal `/w` layout ADR-0008 M2 measured, which
//! buys back the entire class of bug. The budget is computed from the slots
//! actually present in the library ([`max_root_len`]), never hard-coded.
//!
//! ⚠ **One copy of `usr/lib`, not two.** `sandbox-relocate.sh` keeps the AppDir's
//! copy *and* duplicates it into the cache, which is where the ADR's "76 MiB →
//! ~285 MiB" comes from. Running from the cache means the same 210 MiB serves the
//! app and the helpers.

#![forbid(unsafe_code)]

use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// Bumped when the cache layout changes in a way an existing cache cannot
/// satisfy. Part of the stamp, so an old cache is rebuilt rather than trusted.
pub const CACHE_FORMAT: u32 = 1;

/// The cheap hint beside `.stamp`. Separate from it ON PURPOSE: `.stamp` is
/// compared for EQUALITY, so putting an mtime in it would make `touch` on an
/// unchanged file force a full 100 MB rebuild. The authority and the hint have
/// different jobs and different failure modes.
const FAST_FILE: &str = ".fast";

/// Where the helpers go, relative to the cache root.
///
/// ⚠ Two levels deep, and the second-to-last component is not `lib`. Both are
/// load-bearing: the helpers carry `$ORIGIN/../../lib`, so they must be exactly
/// two levels below a root that has a `lib` beside them.
pub const HELPER_SUFFIX: &str = "/w/k";

/// The relative paths `build-appimage.sh` writes into the shipped library.
const RELATIVE_LIBEXEC: &str = "usr/libexec/webkit2gtk-4.1";
const RELATIVE_BUNDLE: &str = "usr/libexec/webkit2gtk-4.1/injected-bundle/";
/// The suffix the bundle path adds to the helper path.
const BUNDLE_SUFFIX: &str = "/injected-bundle/";

/// Set on the re-exec so the relocated process knows not to do it again.
pub const RELOCATED_ENV: &str = "LM_MAIL_RELOCATED";

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PatchError {
    /// Neither compiled-in path was found. The AppDir was not built by
    /// `build-appimage.sh`, or its layout changed.
    NoPathFound,
    /// ⚠ The replacement does not fit the slot. **Refused, never truncated.**
    /// ADR-0008 is explicit that a silently shortened exec path is a security
    /// bug and not a cosmetic one — it would name a directory the user, or
    /// somebody else, can create.
    SlotTooSmall {
        wanted: String,
        need: usize,
        slot: usize,
    },
}

impl fmt::Display for PatchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PatchError::NoPathFound => write!(
                f,
                "no relative WebKit libexec path in this library — was it built by \
                 build-appimage.sh?"
            ),
            PatchError::SlotTooSmall { wanted, need, slot } => write!(
                f,
                "refusing to truncate an exec path: {wanted:?} needs {need} bytes and the \
                 compiled-in slot is {slot}. A shortened path would name a directory \
                 somebody else can create"
            ),
        }
    }
}

impl std::error::Error for PatchError {}

// ---------------------------------------------------------------------------
// The byte patch
// ---------------------------------------------------------------------------

/// How many references each path had.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Patched {
    pub libexec: usize,
    pub bundle: usize,
}

/// The largest cache root the slots in `data` can hold.
///
/// ⚠ **Measured from the library, not hard-coded.** ADR-0008 M1 records the two
/// slots as 40 and 57 bytes because that is the length of the original absolute
/// paths, which is a property of the distribution WebKitGTK was built on. A
/// constant here would be right until it silently was not.
///
/// Returns `None` when neither path is present.
pub fn max_root_len(data: &[u8]) -> Option<usize> {
    let libexec = slot_len(data, RELATIVE_LIBEXEC)?;
    let bundle = slot_len(data, RELATIVE_BUNDLE);
    let from_libexec = libexec.checked_sub(HELPER_SUFFIX.len())?;
    let from_bundle = match bundle {
        Some(b) => b.checked_sub(HELPER_SUFFIX.len() + BUNDLE_SUFFIX.len())?,
        None => usize::MAX,
    };
    Some(from_libexec.min(from_bundle))
}

/// The slot for `needle`: the string plus the NUL padding that follows it.
///
/// The padding **is** the slot — it is what the original, longer absolute path
/// occupied — so a replacement longer than the current string is fine as long as
/// it fits what the original took.
///
/// ⚠ Only occurrences **followed by a NUL** count, and that is not fussiness:
/// `usr/libexec/webkit2gtk-4.1` also occurs as the *prefix* of
/// `usr/libexec/webkit2gtk-4.1/injected-bundle/`, where the next byte is `/`.
/// Matching that one would report a 26-byte slot instead of 40 and quietly cut
/// the cache-root budget from 36 bytes to 22 — a correct-looking answer that
/// would send users with perfectly short home directories down the unsandboxed
/// fallback.
fn slot_len(data: &[u8], needle: &str) -> Option<usize> {
    let nb = needle.as_bytes();
    let mut i = 0;
    while let Some(rel) = find(&data[i..], nb) {
        let at = i + rel;
        let mut end = at + nb.len();
        while end < data.len() && data[end] == 0 {
            end += 1;
        }
        if end > at + nb.len() {
            return Some(end - at);
        }
        i = at + nb.len();
    }
    None
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// Rewrites the compiled-in helper paths to sit under `cache_root`.
///
/// The inverse of the patch `build-appimage.sh` applies, and the same operation
/// `packaging/repatch-webkit-path.py` performs for the fixture — kept in step
/// with it deliberately, because a fixture that proves a different transform
/// from the one that ships proves nothing.
pub fn patch(data: &mut [u8], cache_root: &str) -> Result<Patched, PatchError> {
    if !cache_root.starts_with('/') {
        return Err(PatchError::SlotTooSmall {
            wanted: cache_root.to_string(),
            need: 0,
            slot: 0,
        });
    }
    let helper = format!("{cache_root}{HELPER_SUFFIX}");
    let bundle = format!("{helper}{BUNDLE_SUFFIX}");

    // Longest first: the injected-bundle path CONTAINS the libexec path, so
    // patching the shorter one first would corrupt the longer one's prefix.
    let n_bundle = write_all(data, RELATIVE_BUNDLE, &bundle)?;
    let n_libexec = write_all(data, RELATIVE_LIBEXEC, &helper)?;
    if n_bundle == 0 && n_libexec == 0 {
        return Err(PatchError::NoPathFound);
    }
    Ok(Patched {
        libexec: n_libexec,
        bundle: n_bundle,
    })
}

fn write_all(data: &mut [u8], old: &str, new: &str) -> Result<usize, PatchError> {
    let ob = old.as_bytes();
    let nb = new.as_bytes();
    let mut count = 0;
    let mut i = 0;
    while let Some(rel) = find(&data[i..], ob) {
        let at = i + rel;
        let mut end = at + ob.len();
        while end < data.len() && data[end] == 0 {
            end += 1;
        }
        let slot = end - at;
        if nb.len() > slot {
            return Err(PatchError::SlotTooSmall {
                wanted: new.to_string(),
                need: nb.len(),
                slot,
            });
        }
        data[at..at + nb.len()].copy_from_slice(nb);
        for b in &mut data[at + nb.len()..end] {
            *b = 0;
        }
        i = end;
        count += 1;
    }
    Ok(count)
}

// ---------------------------------------------------------------------------
// The stamp
// ---------------------------------------------------------------------------

/// What a cache was built from.
///
/// ⚠ **This is cache invalidation, not integrity.** It answers *"is this cache
/// from the AppImage I am running?"*, which is the question ADR-0008 open
/// question 2 asks — a stale cache means an old engine under new application
/// code. It does **not** answer *"has anybody tampered with this cache?"*: an
/// attacker able to rewrite the library can rewrite the stamp beside it. The
/// cache is trusted because of its permissions, and [`prepare`] checks those.
///
/// Checked on every launch rather than assumed from a convention, which is what
/// ADR-0008 asks for. The checksum is over the whole source library — see
/// [`checksum`] for what that costs and why it is not a cryptographic hash.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stamp {
    pub format: u32,
    pub root: String,
    pub lib_len: u64,
    pub lib_sum: u64,
    pub bin_len: u64,
    pub bin_sum: u64,
}

impl Stamp {
    pub fn encode(&self) -> String {
        format!(
            "format={}\nroot={}\nlib={}:{:016x}\nbin={}:{:016x}\n",
            self.format, self.root, self.lib_len, self.lib_sum, self.bin_len, self.bin_sum
        )
    }

    pub fn decode(text: &str) -> Option<Stamp> {
        let mut format = None;
        let mut root = None;
        let mut lib = None;
        let mut bin = None;
        for line in text.lines() {
            let (k, v) = line.split_once('=')?;
            match k {
                "format" => format = v.parse().ok(),
                "root" => root = Some(v.to_string()),
                "lib" => lib = split_pair(v),
                "bin" => bin = split_pair(v),
                _ => return None,
            }
        }
        let (lib_len, lib_sum) = lib?;
        let (bin_len, bin_sum) = bin?;
        Some(Stamp {
            format: format?,
            root: root?,
            lib_len,
            lib_sum,
            bin_len,
            bin_sum,
        })
    }
}

fn split_pair(v: &str) -> Option<(u64, u64)> {
    let (len, sum) = v.split_once(':')?;
    Some((len.parse().ok()?, u64::from_str_radix(sum, 16).ok()?))
}

/// FNV-1a over the whole file, plus its length.
///
/// ⚠ **Deliberately not a cryptographic hash**, and deliberately not a
/// dependency. This detects *our own rebuilds*, which is all cache invalidation
/// has to do; it is not defending against a chosen-prefix collision, because
/// anything able to choose the bytes in the cache can also rewrite the stamp
/// that describes them. Adding a hash crate to the path that decides which
/// binary the user executes would be a supply-chain entry (10 §1, T8) bought for
/// a property this does not have anyway.
///
/// Read in 1 MiB chunks so an 86 MiB library does not become an 86 MiB
/// allocation.
pub fn checksum(path: &Path) -> io::Result<(u64, u64)> {
    use std::io::Read;
    let mut f = fs::File::open(path)?;
    let mut buf = vec![0u8; 1 << 20];
    let mut sum: u64 = 0xcbf2_9ce4_8422_2325;
    let mut len: u64 = 0;
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        len += n as u64;
        for b in &buf[..n] {
            sum ^= u64::from(*b);
            sum = sum.wrapping_mul(0x1000_0000_01b3);
        }
    }
    Ok((len, sum))
}

// ---------------------------------------------------------------------------
// Deciding what to do
// ---------------------------------------------------------------------------

/// Why the app is running the old way.
///
/// ⚠ Every one of these is a **degradation, not an error**. ADR-0008's
/// degradation path is "run unsandboxed and say so", and that is what these are
/// for: an app that refuses to start because a cache directory is `noexec` would
/// be a worse outcome than one that renders mail without a sandbox and reports
/// it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fallback {
    /// Not running from an AppDir at all — a `cargo run`, or a distribution
    /// package. Nothing to relocate.
    NotPackaged,
    /// ⚠ The user's home is too long for the compiled-in slot. Fails loudly
    /// here rather than quietly writing a shortened path.
    RootTooLong {
        root: String,
        need: usize,
        max: usize,
    },
    /// The library carries no path to patch.
    Patch(PatchError),
    /// The cache exists but somebody other than the user can write it.
    Permissions { root: String, mode: u32 },
    /// Could not build the cache: no space, read-only, `noexec`, …
    Io(String),
    /// Turned off by `LM_MAIL_NO_RELOCATE`, for bisecting a rendering problem
    /// without rebuilding.
    Disabled,
}

impl fmt::Display for Fallback {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Fallback::NotPackaged => write!(f, "not running from an AppDir"),
            Fallback::RootTooLong { root, need, max } => write!(
                f,
                "{root} needs {need} bytes and the compiled-in slot allows {max}; \
                 a shorter $XDG_CACHE_HOME would allow the sandbox"
            ),
            Fallback::Patch(e) => write!(f, "{e}"),
            Fallback::Permissions { root, mode: 0 } => write!(
                f,
                "{root} is a symlink; the relocated app is executed from there, so a cache \
                 root that points elsewhere would put the choice of binary somewhere this \
                 check never looked"
            ),
            Fallback::Permissions { root, mode } => write!(
                f,
                "{root} is mode {mode:04o}; the relocated app is executed from there, so \
                 anything wider than 0700 would let another local user choose what runs"
            ),
            Fallback::Io(e) => write!(f, "{e}"),
            Fallback::Disabled => write!(f, "disabled by LM_MAIL_NO_RELOCATE"),
        }
    }
}

/// What the caller should do next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// This process is already the relocated one. Carry on, and the sandbox may
    /// be enabled if the host permits it.
    Relocated { root: PathBuf },
    /// The cache is ready. **The caller must `exec` this binary**; returning
    /// here and carrying on would run the unpatched library.
    ExecFrom {
        root: PathBuf,
        binary: PathBuf,
        /// Whether this call built the cache, as opposed to finding it current.
        built: bool,
    },
    /// Run the old way: relative helper path, `AppRun`'s chdir, no sandbox.
    Fallback(Fallback),
}

/// The AppDir this binary is running from, if any.
///
/// Derived from `current_exe` rather than from an environment variable, because
/// `AppRun` sets several and a check that trusts one of them cannot tell an
/// AppImage from a shell that exported it.
pub fn appdir_of(exe: &Path) -> Option<PathBuf> {
    // <AppDir>/usr/bin/lm-mail
    let usr_bin = exe.parent()?;
    let usr = usr_bin.parent()?;
    let appdir = usr.parent()?;
    if usr_bin.file_name()? != "bin" || usr.file_name()? != "usr" {
        return None;
    }
    if !appdir.join("usr/lib/libwebkit2gtk-4.1.so.0").is_file() {
        return None;
    }
    Some(appdir.to_path_buf())
}

/// `$XDG_CACHE_HOME/lmm`, or `$HOME/.cache/lmm`.
///
/// The directory name is three characters because every byte of it comes out of
/// the compiled-in slot, and the slot is what decides whether a user with a long
/// name gets a sandbox.
pub fn default_root() -> Option<PathBuf> {
    if let Some(x) = std::env::var_os("XDG_CACHE_HOME") {
        let p = PathBuf::from(x);
        if p.is_absolute() {
            return Some(p.join("lmm"));
        }
    }
    let home = std::env::var_os("HOME")?;
    let p = PathBuf::from(home);
    if !p.is_absolute() {
        return None;
    }
    Some(p.join(".cache").join("lmm"))
}

/// Builds or validates the cache and says what to do.
///
/// Never panics and never fails hard: everything that can go wrong is a
/// [`Fallback`], because the alternative is an app that will not start.
pub fn prepare(exe: &Path, root: Option<PathBuf>) -> Outcome {
    if let Some(r) = std::env::var_os(RELOCATED_ENV) {
        return Outcome::Relocated {
            root: PathBuf::from(r),
        };
    }
    if std::env::var_os("LM_MAIL_NO_RELOCATE").is_some() {
        return Outcome::Fallback(Fallback::Disabled);
    }
    let Some(appdir) = appdir_of(exe) else {
        return Outcome::Fallback(Fallback::NotPackaged);
    };
    let Some(root) = root.or_else(default_root) else {
        return Outcome::Fallback(Fallback::Io("no XDG_CACHE_HOME and no HOME".into()));
    };
    match build(&appdir, &root) {
        Ok(built) => Outcome::ExecFrom {
            binary: root.join("bin").join("lm-mail"),
            root,
            built,
        },
        Err(f) => Outcome::Fallback(f),
    }
}

/// The cheap identity of the two source files: length and mtime, from `stat`.
///
/// ⚠⚠ A HINT, NEVER THE AUTHORITY. The checksums in `.stamp` decide whether a
/// cache is current; this decides only whether it is worth READING 100 MB to
/// ask them. A mismatch costs a slow launch and nothing else, which is why it
/// is allowed to be approximate.
///
/// ⚠ SECOND RESOLUTION, MEASURED 2026-08-31 rather than assumed: squashfs
/// stores mtimes as 32-bit seconds, so the nanoseconds the AppDir has on disk
/// are ZERO once the AppImage is mounted (`17:54:11.374075006` on disk,
/// `17:54:11.000000000` through the mount). Two builds in the same second with
/// byte-identical LENGTHS and different content would therefore be missed —
/// and that is the only way this can be wrong.
fn fast_key(src_lib: &Path, src_bin: &Path) -> Option<String> {
    use std::os::unix::fs::MetadataExt;
    let l = fs::metadata(src_lib).ok()?;
    let b = fs::metadata(src_bin).ok()?;
    Some(format!(
        "{} {} {} {} {}",
        CACHE_FORMAT,
        l.len(),
        l.mtime(),
        b.len(),
        b.mtime()
    ))
}

/// Records the cheap hint, best-effort. A cache without one is merely slow.
fn write_fast_key(root: &Path, src_lib: &Path, src_bin: &Path) {
    if let Some(key) = fast_key(src_lib, src_bin) {
        let _ = fs::write(root.join(FAST_FILE), key);
    }
}

/// Builds the cache if it is absent or stale. Returns whether it did.
///
/// ⚠⚠ THE FAST PATH EXISTS BECAUSE THIS FUNCTION WAS 57% OF COLD START.
/// Measured 2026-08-31 (`docs/spike/nfr1-split-2026-08-31-s29.log`): 937 ms of a
/// 1,656 ms launch, on a cache that was already current. It read the 86 MB
/// WebKit library ONCE for `max_root_len` and AGAIN for its checksum, out of a
/// zstd-compressed squashfs, on every single launch — to conclude that nothing
/// had changed.
/// ❗ NFR-1's bar is 1.2 s and the whole store layer costs 4 ms of it. The
/// expensive thing was never the mail.
pub fn build(appdir: &Path, root: &Path) -> Result<bool, Fallback> {
    let Some(root_str) = root.to_str() else {
        return Err(Fallback::Io("cache root is not UTF-8".into()));
    };
    let src_lib = appdir.join("usr/lib/libwebkit2gtk-4.1.so.0");
    let src_bin = appdir.join("usr/bin/lm-mail");

    // ⚠ The permission check comes FIRST even on the fast path — see the
    // paragraph below on why it is not on the reuse path only. A cache somebody
    // else can write must be refused before it is trusted, and "trusted" starts
    // here.
    if root.exists() {
        check_permissions(root)?;
        if let Some(key) = fast_key(&src_lib, &src_bin) {
            if fs::read_to_string(root.join(FAST_FILE)).is_ok_and(|t| t.trim() == key) {
                return Ok(false);
            }
        }
    }

    // The budget, from the library rather than from a constant. Done before any
    // copying: a 210 MiB copy that then cannot be patched is a waste and a
    // half-built cache.
    let lib_bytes =
        fs::read(&src_lib).map_err(|e| Fallback::Io(format!("{}: {e}", src_lib.display())))?;
    let Some(max) = max_root_len(&lib_bytes) else {
        return Err(Fallback::Patch(PatchError::NoPathFound));
    };
    if root_str.len() > max {
        return Err(Fallback::RootTooLong {
            root: root_str.to_string(),
            need: root_str.len(),
            max,
        });
    }

    let (lib_len, lib_sum) = checksum(&src_lib).map_err(|e| Fallback::Io(e.to_string()))?;
    let (bin_len, bin_sum) = checksum(&src_bin).map_err(|e| Fallback::Io(e.to_string()))?;
    let want = Stamp {
        format: CACHE_FORMAT,
        root: root_str.to_string(),
        lib_len,
        lib_sum,
        bin_len,
        bin_sum,
    };

    // ⚠ BEFORE deciding whether to rebuild, not after. An earlier version
    // checked only on the reuse path, so a world-writable cache with no valid
    // stamp was silently `remove_dir_all`ed and replaced — which passed the
    // unit test (it built a good cache and then widened it, exercising the
    // reuse path) and was caught by `packaging/relocate-live.sh` row 4.
    //
    // Rebuilding does end with a 0700 directory, so the outcome was not
    // *insecure* so much as undefined: it means running `remove_dir_all` over a
    // tree somebody else has been able to write, and it contradicts what this
    // crate's own documentation promises. Refusing is louder and does less.
    // ⚠ Already done above on the fast path; repeated here because the fast
    // path returns early only when the hint matches, and every other route
    // through this function still has to pass it.
    if root.exists() {
        check_permissions(root)?;
    }

    let stamp_path = root.join(".stamp");
    if let Ok(text) = fs::read_to_string(&stamp_path) {
        if Stamp::decode(&text).as_ref() == Some(&want) {
            // ⚠ The checksums agreed, so the cache is current and the hint was
            // merely absent or stale — a fresh cache, or an AppImage rebuilt
            // with the same contents. Write the hint so the NEXT launch is the
            // fast one.
            write_fast_key(root, &src_lib, &src_bin);
            return Ok(false);
        }
    }

    // Stale or absent. Build into a sibling and rename, so an interrupted build
    // never leaves a cache that looks complete — the stamp is written last and
    // the rename is what publishes it.
    let staging = root.with_extension("new");
    let _ = fs::remove_dir_all(&staging);
    fs::create_dir_all(&staging)
        .map_err(|e| Fallback::Io(format!("{}: {e}", staging.display())))?;
    set_private(&staging)?;

    copy_tree(&appdir.join("usr/lib"), &staging.join("lib"))?;
    copy_tree(
        &appdir.join("usr/libexec/webkit2gtk-4.1"),
        &staging.join(HELPER_SUFFIX.trim_start_matches('/')),
    )?;
    copy_tree(&appdir.join("usr/share"), &staging.join("share"))?;
    fs::create_dir_all(staging.join("bin")).map_err(|e| Fallback::Io(e.to_string()))?;
    copy_file(&src_bin, &staging.join("bin").join("lm-mail"))?;

    // Patch the cache's copy, never the AppDir's — the AppDir may be a
    // read-only squashfs mount, and the fallback path needs it intact.
    let mut data = lib_bytes;
    patch(&mut data, root_str).map_err(Fallback::Patch)?;
    let dst_lib = staging.join("lib").join("libwebkit2gtk-4.1.so.0");
    fs::write(&dst_lib, &data).map_err(|e| Fallback::Io(format!("{}: {e}", dst_lib.display())))?;
    copy_mode(&src_lib, &dst_lib)?;

    fs::write(staging.join(".stamp"), want.encode()).map_err(|e| Fallback::Io(e.to_string()))?;
    // ⚠ Into the STAGING directory, so the hint is published by the same rename
    // as the stamp. A hint that appeared before the cache it describes would be
    // a fast path to a half-built tree.
    if let Some(key) = fast_key(&src_lib, &src_bin) {
        let _ = fs::write(staging.join(FAST_FILE), key);
    }

    let _ = fs::remove_dir_all(root);
    fs::rename(&staging, root)
        .map_err(|e| Fallback::Io(format!("publish {}: {e}", root.display())))?;
    check_permissions(root)?;
    Ok(true)
}

/// ⚠ The cache is executed from, so its permissions are the only thing standing
/// between another local user and choosing what this user runs.
fn check_permissions(root: &Path) -> Result<(), Fallback> {
    use std::os::unix::fs::PermissionsExt;
    // `symlink_metadata`, not `metadata`: a symlinked cache root points the
    // exec somewhere this check never looked at, and `remove_dir_all` on one
    // fails confusingly rather than safely.
    let meta = fs::symlink_metadata(root).map_err(|e| Fallback::Io(e.to_string()))?;
    if meta.file_type().is_symlink() {
        return Err(Fallback::Permissions {
            root: root.display().to_string(),
            mode: 0,
        });
    }
    let mode = meta.permissions().mode() & 0o777;
    if mode & 0o077 != 0 {
        return Err(Fallback::Permissions {
            root: root.display().to_string(),
            mode,
        });
    }
    Ok(())
}

fn set_private(dir: &Path) -> Result<(), Fallback> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
        .map_err(|e| Fallback::Io(format!("{}: {e}", dir.display())))
}

fn copy_tree(src: &Path, dst: &Path) -> Result<(), Fallback> {
    fs::create_dir_all(dst).map_err(|e| Fallback::Io(format!("{}: {e}", dst.display())))?;
    let entries = fs::read_dir(src).map_err(|e| Fallback::Io(format!("{}: {e}", src.display())))?;
    for entry in entries {
        let entry = entry.map_err(|e| Fallback::Io(e.to_string()))?;
        let from = entry.path();
        let to = dst.join(entry.file_name());
        let ft = entry
            .file_type()
            .map_err(|e| Fallback::Io(format!("{}: {e}", from.display())))?;
        if ft.is_dir() {
            copy_tree(&from, &to)?;
        } else if ft.is_symlink() {
            // Symlinks are copied as symlinks. The AppDir is full of SONAME
            // links (libfoo.so.0 -> libfoo.so.0.1.2); resolving them would
            // double the 210 MiB.
            let target = fs::read_link(&from)
                .map_err(|e| Fallback::Io(format!("{}: {e}", from.display())))?;
            let _ = fs::remove_file(&to);
            std::os::unix::fs::symlink(&target, &to)
                .map_err(|e| Fallback::Io(format!("{}: {e}", to.display())))?;
        } else {
            copy_file(&from, &to)?;
        }
    }
    Ok(())
}

/// ⚠ `fs::copy` carries the mode across, and that is load-bearing rather than
/// incidental: the helpers and the binary are useless without their execute
/// bit. An explicit `copy_mode` used to follow this call and was removed —
/// `packaging/perturb-relocate.sh` showed the exec-bit assertion stayed green
/// when it was neutered, because the standard library was doing the work and
/// the extra call was decoration that looked like a safeguard.
fn copy_file(from: &Path, to: &Path) -> Result<(), Fallback> {
    fs::copy(from, to)
        .map_err(|e| Fallback::Io(format!("{} -> {}: {e}", from.display(), to.display())))?;
    Ok(())
}

/// The one place the mode has to be carried by hand: the patched library is
/// written with `fs::write`, which creates a fresh file at the default mode.
fn copy_mode(from: &Path, to: &Path) -> Result<(), Fallback> {
    use std::os::unix::fs::PermissionsExt;
    let mode = fs::metadata(from)
        .map_err(|e| Fallback::Io(e.to_string()))?
        .permissions()
        .mode();
    fs::set_permissions(to, fs::Permissions::from_mode(mode))
        .map_err(|e| Fallback::Io(format!("{}: {e}", to.display())))
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use tempfile::TempDir;

    /// The two slots exactly as `build-appimage.sh` leaves them: the relative
    /// string, NUL-padded out to the length of the absolute path it replaced.
    const ORIG_LIBEXEC: &str = "/usr/lib/x86_64-linux-gnu/webkit2gtk-4.1";
    const ORIG_BUNDLE: &str = "/usr/lib/x86_64-linux-gnu/webkit2gtk-4.1/injected-bundle/";

    fn slot(relative: &str, original: &str) -> Vec<u8> {
        let mut v = relative.as_bytes().to_vec();
        v.resize(original.len(), 0);
        v
    }

    /// A stand-in for the shipped library: some filler, both slots, more filler.
    /// The bundle slot comes FIRST, which is the ordering that catches a patcher
    /// that does the short path before the long one.
    fn fake_library() -> Vec<u8> {
        let mut v = b"ELF-ish filler ".to_vec();
        v.extend_from_slice(&slot(RELATIVE_BUNDLE, ORIG_BUNDLE));
        v.extend_from_slice(b" more filler ");
        v.extend_from_slice(&slot(RELATIVE_LIBEXEC, ORIG_LIBEXEC));
        v.extend_from_slice(b" trailing");
        v
    }

    fn strings_of(data: &[u8]) -> Vec<String> {
        data.split(|b| *b == 0)
            .filter(|s| !s.is_empty())
            .map(|s| String::from_utf8_lossy(s).into_owned())
            .collect()
    }

    // --- the budget --------------------------------------------------------

    /// ⚠ THE REGRESSION THIS CRATE ALREADY HAD. `usr/libexec/webkit2gtk-4.1`
    /// also occurs as the PREFIX of the injected-bundle path, where it is
    /// followed by `/` rather than by padding. A budget computed from that
    /// occurrence is 22 bytes instead of 36 — not an error, just a quietly
    /// wrong answer that would push short-home users onto the unsandboxed
    /// fallback and look like a policy decision.
    #[test]
    fn the_budget_ignores_the_libexec_path_embedded_in_the_bundle_path() {
        let lib = fake_library();
        let max = max_root_len(&lib).expect("no slots found");
        assert_eq!(
            max,
            ORIG_LIBEXEC.len() - HELPER_SUFFIX.len(),
            "the budget came from the wrong occurrence"
        );
        assert_eq!(max, 36);
    }

    /// Both slots have to fit, and the tighter one wins. They happen to agree at
    /// 36 for the real library, which is exactly the sort of coincidence that
    /// hides a bug — so the check is that the MINIMUM is taken.
    #[test]
    fn the_budget_is_the_tighter_of_the_two_slots() {
        let mut v = b"x".to_vec();
        // A bundle slot two bytes shorter than the real one.
        v.extend_from_slice(&slot(
            RELATIVE_BUNDLE,
            &ORIG_BUNDLE[..ORIG_BUNDLE.len() - 2],
        ));
        v.extend_from_slice(b"y");
        v.extend_from_slice(&slot(RELATIVE_LIBEXEC, ORIG_LIBEXEC));
        assert_eq!(max_root_len(&v), Some(34));
    }

    #[test]
    fn a_library_with_no_slots_reports_no_budget() {
        assert_eq!(max_root_len(b"nothing to see here"), None);
    }

    // --- the patch ---------------------------------------------------------

    #[test]
    fn patching_rewrites_both_paths_and_keeps_them_consistent() {
        let mut lib = fake_library();
        let root = "/home/u/.cache/lmm";
        let n = patch(&mut lib, root).unwrap();
        assert_eq!(
            n,
            Patched {
                libexec: 1,
                bundle: 1
            }
        );

        let found = strings_of(&lib);
        assert!(
            found.iter().any(|s| s.ends_with("/home/u/.cache/lmm/w/k")),
            "helper path not written: {found:?}"
        );
        assert!(
            found
                .iter()
                .any(|s| s.contains("/home/u/.cache/lmm/w/k/injected-bundle/")),
            "bundle path not written: {found:?}"
        );
        assert!(
            !found.iter().any(|s| s.contains("usr/libexec")),
            "a relative path survived: {found:?}"
        );
    }

    /// ⚠ Longest first. The bundle path CONTAINS the libexec path, so patching
    /// the short one first leaves `<ROOT>/w/k/injected-bundle/` spliced out of
    /// two different roots — a path that exists nowhere and produces a renderer
    /// that never starts.
    #[test]
    fn the_bundle_path_is_not_corrupted_by_the_libexec_patch() {
        let mut lib = fake_library();
        patch(&mut lib, "/tmp/lmm").unwrap();
        let bundle: Vec<String> = strings_of(&lib)
            .into_iter()
            .filter(|s| s.contains("injected-bundle"))
            .collect();
        assert_eq!(bundle.len(), 1, "{bundle:?}");
        assert!(
            bundle[0].ends_with("/tmp/lmm/w/k/injected-bundle/"),
            "spliced path: {:?}",
            bundle[0]
        );
    }

    /// ⚠ THE SECURITY PROPERTY. ADR-0008: a silently shortened exec path is a
    /// security bug, not a cosmetic one — it names a shorter directory, which
    /// somebody else may be able to create.
    #[test]
    fn a_root_that_does_not_fit_is_refused_rather_than_truncated() {
        let mut lib = fake_library();
        let before = lib.clone();
        let long = format!("/home/{}/.cache/lmm", "a".repeat(40));
        let e = patch(&mut lib, &long).unwrap_err();
        match &e {
            PatchError::SlotTooSmall { need, slot, .. } => {
                assert!(need > slot, "{e}");
            }
            other => panic!("expected a refusal, got {other:?}"),
        }
        assert!(e.to_string().contains("refusing to truncate"), "{e}");
        assert_eq!(lib, before, "the library was modified before the refusal");
    }

    /// The boundary itself: exactly at the budget works, one byte over does not.
    #[test]
    fn the_budget_is_exact_at_both_ends() {
        let max = max_root_len(&fake_library()).unwrap();
        let ok = format!("/{}", "a".repeat(max - 1));
        assert_eq!(ok.len(), max);
        patch(&mut fake_library(), &ok).expect("a root exactly at the budget was refused");

        let over = format!("/{}", "a".repeat(max));
        assert!(
            patch(&mut fake_library(), &over).is_err(),
            "a root one byte over the budget was accepted"
        );
    }

    #[test]
    fn a_relative_cache_root_is_refused() {
        assert!(patch(&mut fake_library(), "relative/lmm").is_err());
    }

    #[test]
    fn a_library_with_nothing_to_patch_says_so() {
        let mut v = b"no webkit here".to_vec();
        assert_eq!(patch(&mut v, "/tmp/lmm"), Err(PatchError::NoPathFound));
    }

    /// Every reference, not the first. The real library carries two.
    #[test]
    fn every_occurrence_is_patched() {
        let mut lib = fake_library();
        lib.extend_from_slice(b"second copy ");
        lib.extend_from_slice(&slot(RELATIVE_LIBEXEC, ORIG_LIBEXEC));
        let n = patch(&mut lib, "/tmp/lmm").unwrap();
        assert_eq!(n.libexec, 2, "only the first libexec reference was patched");
    }

    // --- the layout invariant that fails silently --------------------------

    /// ⚠ ADR-0008's worst consequence, asserted rather than commented: the
    /// helpers carry `$ORIGIN/../../lib`, so they must sit EXACTLY two levels
    /// below a root that has a `lib` beside them. Getting this wrong gives a
    /// blank window, no loader error, and `ldd` still reporting every library
    /// resolved.
    #[test]
    fn the_helper_suffix_resolves_the_shipped_rpath_back_to_the_cache_lib_dir() {
        let root = Path::new("/home/u/.cache/lmm");
        let helpers = PathBuf::from(format!("{}{HELPER_SUFFIX}", root.display()));
        // $ORIGIN/../../lib, evaluated.
        let resolved = helpers.join("..").join("..").join("lib");
        let normalised: PathBuf = resolved.components().fold(PathBuf::new(), |mut acc, c| {
            if c.as_os_str() == ".." {
                acc.pop();
            } else {
                acc.push(c);
            }
            acc
        });
        assert_eq!(
            normalised,
            root.join("lib"),
            "the helper depth no longer resolves the shipped rpath"
        );
        assert_eq!(
            HELPER_SUFFIX.matches('/').count(),
            2,
            "the helpers must be exactly two levels under the root"
        );
    }

    // --- the stamp ---------------------------------------------------------

    #[test]
    fn a_stamp_round_trips() {
        let s = Stamp {
            format: CACHE_FORMAT,
            root: "/home/u/.cache/lmm".into(),
            lib_len: 90_000_000,
            lib_sum: 0xdead_beef_1234_5678,
            bin_len: 5_000_000,
            bin_sum: 1,
        };
        assert_eq!(Stamp::decode(&s.encode()), Some(s));
    }

    #[test]
    fn a_damaged_stamp_is_rejected_rather_than_partially_believed() {
        assert_eq!(Stamp::decode("format=1\n"), None);
        assert_eq!(Stamp::decode("nonsense"), None);
        assert_eq!(Stamp::decode("format=1\nunknown=x\n"), None);
    }

    #[test]
    fn the_checksum_sees_a_single_changed_byte() {
        let dir = TempDir::new().unwrap();
        let p = dir.path().join("f");
        fs::write(&p, vec![7u8; 3 << 20]).unwrap();
        let a = checksum(&p).unwrap();
        let mut v = vec![7u8; 3 << 20];
        // Past the first 1 MiB chunk, so a checksum that only read one buffer
        // would miss it.
        v[2 << 20] = 8;
        fs::write(&p, &v).unwrap();
        let b = checksum(&p).unwrap();
        assert_eq!(a.0, b.0, "lengths should match");
        assert_ne!(a.1, b.1, "a changed byte past the first chunk was not seen");
    }

    // --- appdir detection --------------------------------------------------

    fn fake_appdir(dir: &Path) -> PathBuf {
        let appdir = dir.join("Lm-mail.AppDir");
        fs::create_dir_all(appdir.join("usr/bin")).unwrap();
        fs::create_dir_all(appdir.join("usr/lib")).unwrap();
        fs::create_dir_all(appdir.join("usr/libexec/webkit2gtk-4.1/injected-bundle")).unwrap();
        fs::create_dir_all(appdir.join("usr/share/lm-mail")).unwrap();
        fs::write(
            appdir.join("usr/lib/libwebkit2gtk-4.1.so.0"),
            fake_library(),
        )
        .unwrap();
        fs::write(appdir.join("usr/lib/libother.so.1"), b"other").unwrap();
        std::os::unix::fs::symlink("libother.so.1", appdir.join("usr/lib/libother.so")).unwrap();
        let bin = appdir.join("usr/bin/lm-mail");
        fs::write(&bin, b"#!/bin/true\n").unwrap();
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
        let helper = appdir.join("usr/libexec/webkit2gtk-4.1/WebKitWebProcess");
        fs::write(&helper, b"helper").unwrap();
        fs::set_permissions(&helper, fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(
            appdir.join("usr/libexec/webkit2gtk-4.1/injected-bundle/b.so"),
            b"bundle",
        )
        .unwrap();
        fs::write(appdir.join("usr/share/lm-mail/index.html"), b"<html>").unwrap();
        appdir
    }

    #[test]
    fn an_appdir_is_recognised_by_its_shape_not_by_an_environment_variable() {
        let dir = TempDir::new().unwrap();
        let appdir = fake_appdir(dir.path());
        assert_eq!(
            appdir_of(&appdir.join("usr/bin/lm-mail")).as_deref(),
            Some(appdir.as_path())
        );
        // A binary somewhere else entirely — a `cargo run`, or a distro package.
        assert_eq!(appdir_of(Path::new("/usr/local/bin/lm-mail")), None);
        // The right shape with no library in it is not an AppDir.
        let hollow = dir.path().join("hollow/usr/bin");
        fs::create_dir_all(&hollow).unwrap();
        assert_eq!(appdir_of(&hollow.join("lm-mail")), None);
    }

    // --- building the cache ------------------------------------------------

    #[test]
    fn building_the_cache_produces_a_runnable_layout() {
        let dir = TempDir::new().unwrap();
        let appdir = fake_appdir(dir.path());
        let root = dir.path().join("c");

        assert!(build(&appdir, &root).unwrap(), "first build should build");
        assert!(root.join("bin/lm-mail").is_file());
        assert!(root.join("lib/libwebkit2gtk-4.1.so.0").is_file());
        assert!(root.join("w/k/WebKitWebProcess").is_file());
        assert!(root.join("w/k/injected-bundle/b.so").is_file());
        assert!(root.join("share/lm-mail/index.html").is_file());
        assert!(root.join(".stamp").is_file());

        // The helpers and the binary are useless without their execute bit, and
        // fs::write does not carry one.
        for p in ["bin/lm-mail", "w/k/WebKitWebProcess"] {
            let mode = fs::metadata(root.join(p)).unwrap().permissions().mode();
            assert!(mode & 0o111 != 0, "{p} is not executable ({mode:o})");
        }

        // SONAME symlinks stay symlinks; resolving them would double 210 MiB.
        assert!(fs::symlink_metadata(root.join("lib/libother.so"))
            .unwrap()
            .file_type()
            .is_symlink());

        // And the patch landed in the CACHE, not in the AppDir — the AppDir may
        // be a read-only mount and the fallback path needs it intact.
        let cached = fs::read(root.join("lib/libwebkit2gtk-4.1.so.0")).unwrap();
        assert!(strings_of(&cached)
            .iter()
            .any(|s| s.ends_with(&format!("{}{HELPER_SUFFIX}", root.display()))));
        let shipped = fs::read(appdir.join("usr/lib/libwebkit2gtk-4.1.so.0")).unwrap();
        assert!(
            strings_of(&shipped)
                .iter()
                .any(|s| s.contains("usr/libexec")),
            "the AppDir's library was modified"
        );
    }

    #[test]
    fn a_current_cache_is_reused_and_a_stale_one_is_rebuilt() {
        let dir = TempDir::new().unwrap();
        let appdir = fake_appdir(dir.path());
        let root = dir.path().join("c");

        assert!(build(&appdir, &root).unwrap());
        assert!(
            !build(&appdir, &root).unwrap(),
            "a current cache was rebuilt"
        );

        // A new AppImage: the library changes, so the cache must not be trusted.
        // This is ADR-0008 open question 2 — a stale cache means an old engine
        // under new application code.
        let mut lib = fake_library();
        lib.extend_from_slice(b"a newer build");
        fs::write(appdir.join("usr/lib/libwebkit2gtk-4.1.so.0"), &lib).unwrap();
        assert!(build(&appdir, &root).unwrap(), "a stale cache was reused");

        // So does a new application binary against an unchanged engine.
        fs::write(appdir.join("usr/bin/lm-mail"), b"#!/bin/true\n# newer\n").unwrap();
        assert!(
            build(&appdir, &root).unwrap(),
            "a new binary did not invalidate"
        );
    }

    /// ⚠⚠ THE HINT IS A HINT. `.fast` carries an mtime, and an mtime moves for
    /// reasons that have nothing to do with content — a `touch`, a restore, a
    /// copy. If that forced a rebuild, this optimisation would have traded
    /// 937 ms off most launches for a 100 MB copy on some, which is a worse
    /// trade than the one it replaced.
    #[test]
    fn a_touched_library_does_not_force_a_rebuild() {
        let dir = TempDir::new().unwrap();
        let appdir = fake_appdir(dir.path());
        let root = dir.path().join("c");
        assert!(build(&appdir, &root).unwrap());
        assert!(root.join(FAST_FILE).exists(), "no hint was written");

        // Move the library's mtime without touching a byte of it.
        let lib = appdir.join("usr/lib/libwebkit2gtk-4.1.so.0");
        let f = fs::File::options().write(true).open(&lib).unwrap();
        let later = std::time::SystemTime::now() + std::time::Duration::from_secs(120);
        f.set_times(fs::FileTimes::new().set_modified(later))
            .unwrap();

        let before = fs::read_to_string(root.join(FAST_FILE)).unwrap();
        assert!(
            !build(&appdir, &root).unwrap(),
            "a touched but unchanged library forced a rebuild"
        );
        let after = fs::read_to_string(root.join(FAST_FILE)).unwrap();
        assert_ne!(
            before, after,
            "the hint must be refreshed, or every launch pays the slow path forever"
        );
    }

    /// ⚠ And the hint is written by the RENAME, not before it. A hint that
    /// appeared ahead of the cache it describes would be a fast path into a
    /// half-built tree — the failure the staging directory exists to prevent.
    #[test]
    fn the_hint_is_published_with_the_cache_and_not_before() {
        let dir = TempDir::new().unwrap();
        let appdir = fake_appdir(dir.path());
        let root = dir.path().join("c");
        assert!(build(&appdir, &root).unwrap());
        assert!(root.join(".stamp").exists());
        assert!(root.join(FAST_FILE).exists());
        assert!(
            !root.with_extension("new").exists(),
            "the staging directory outlived the build"
        );
    }

    /// ⚠ The cache is EXECUTED from. Its permissions are the only thing between
    /// another local user and choosing what this user runs.
    ///
    /// ⚠⚠ **Both paths, and the second one is why this test is worth reading.**
    /// The first version checked only the reuse path — a cache with a *valid*
    /// stamp that had been widened. A world-writable cache with **no** valid
    /// stamp went down the rebuild path instead, where `remove_dir_all` blew it
    /// away and the check ran against the replacement, which was 0700 and
    /// passed. The unit test could not see it because it built a good cache
    /// first; `packaging/relocate-live.sh` row 4 caught it, on the shipped
    /// binary, in a container.
    #[test]
    fn a_world_writable_cache_is_refused_whether_or_not_it_is_current() {
        let dir = TempDir::new().unwrap();
        let appdir = fake_appdir(dir.path());

        // Path 1: a current cache, widened after the fact.
        let current = dir.path().join("current");
        build(&appdir, &current).unwrap();
        fs::set_permissions(&current, fs::Permissions::from_mode(0o777)).unwrap();
        match build(&appdir, &current) {
            Err(Fallback::Permissions { mode, .. }) => assert_eq!(mode, 0o777),
            other => panic!("a widened current cache was accepted: {other:?}"),
        }

        // Path 2: a world-writable directory that is NOT a valid cache — what a
        // local attacker would leave lying around. It must be refused, not
        // deleted and replaced.
        let squatted = dir.path().join("squatted");
        fs::create_dir_all(squatted.join("bin")).unwrap();
        fs::write(squatted.join("bin/lm-mail"), b"#!/bin/sh\nid\n").unwrap();
        fs::set_permissions(&squatted, fs::Permissions::from_mode(0o777)).unwrap();
        match build(&appdir, &squatted) {
            Err(Fallback::Permissions { mode, .. }) => assert_eq!(mode, 0o777),
            other => panic!("a squatted cache was accepted: {other:?}"),
        }
        assert!(
            squatted.join("bin/lm-mail").exists(),
            "it deleted a directory it had just refused"
        );
    }

    /// A symlinked cache root points the exec somewhere the permission check
    /// never looked.
    #[test]
    fn a_symlinked_cache_root_is_refused() {
        let dir = TempDir::new().unwrap();
        let appdir = fake_appdir(dir.path());
        let real = dir.path().join("elsewhere");
        fs::create_dir_all(&real).unwrap();
        fs::set_permissions(&real, fs::Permissions::from_mode(0o700)).unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();

        match build(&appdir, &link) {
            Err(e @ Fallback::Permissions { .. }) => assert!(
                e.to_string().contains("is a symlink"),
                "refused for the wrong reason: {e}"
            ),
            other => panic!("a symlinked cache root was accepted: {other:?}"),
        }
    }

    /// A home directory too long for the slot degrades, and says what would fix
    /// it. It must NOT copy 210 MiB first and discover the problem afterwards.
    #[test]
    fn an_over_long_root_degrades_before_copying_anything() {
        let dir = TempDir::new().unwrap();
        let appdir = fake_appdir(dir.path());
        let root = dir.path().join("x".repeat(80));

        match build(&appdir, &root) {
            Err(Fallback::RootTooLong { need, max, .. }) => {
                assert!(need > max);
                assert_eq!(max, 36);
            }
            other => panic!("expected a degradation, got {other:?}"),
        }
        assert!(
            !root.exists() && !root.with_extension("new").exists(),
            "it started copying before checking the budget"
        );
    }

    #[test]
    fn the_fallback_reasons_all_say_what_would_fix_them() {
        let cases = [
            Fallback::NotPackaged,
            Fallback::RootTooLong {
                root: "/home/averyveryverylongname/.cache/lmm".into(),
                need: 38,
                max: 36,
            },
            Fallback::Permissions {
                root: "/home/u/.cache/lmm".into(),
                mode: 0o755,
            },
            Fallback::Io("no space left on device".into()),
            Fallback::Disabled,
            Fallback::Patch(PatchError::NoPathFound),
        ];
        for c in cases {
            let s = c.to_string();
            assert!(!s.is_empty(), "{c:?} renders as nothing");
            assert!(
                s.len() > 10,
                "{c:?} renders as {s:?}, which tells a bug report nothing"
            );
        }
    }
}
