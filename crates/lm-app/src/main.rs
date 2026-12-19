// Lamb Mail — Linux Apple Mail Box.
//
// Purpose: settle risk R1 (docs/13-roadmap.md) — does a Tauri + WebKitGTK
// application, bundled as an AppImage on a glibc 2.35 base, actually launch
// and render correctly across the support matrix in docs/11-packaging-appimage.md §9?
//
// This is not the application. It is the smallest artifact that answers that
// question, plus a self-test of the specific CSS capabilities the UI spec
// depends on (docs/03-ui-spec.md), so we also learn whether the Big Sur-era
// visual language is renderable on WebKitGTK before committing to it.
//
// Run with --selftest to print a JSON report to stdout and exit:
//   0 = all required checks passed
//   1 = a required check failed
//   2 = the webview never reported (failed to launch or render)

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;
use tauri::Manager;

static SELFTEST: OnceLock<bool> = OnceLock::new();
static REPORTED: AtomicBool = AtomicBool::new(false);
/// Set when LM_MAIL_OPEN_COMPOSE asked for a second window, so --selftest holds
/// its exit until that window has actually rendered. Without this the main
/// window reports and exits first, and a second webview that never loaded looks
/// exactly like one that did — which is how the first attempt at this check
/// produced a clean pass and no evidence.
static COMPOSE_EXPECTED: AtomicBool = AtomicBool::new(false);
static COMPOSE_READY: AtomicBool = AtomicBool::new(false);

/// How long the webview gets to load and report before we call it a failure.
/// Generous: cold WebKit start on a CPU-only container is slow.
const SELFTEST_TIMEOUT_SECS: u64 = 45;

/// How long the compose window gets to render before the run is called a
/// failure. Shorter than the main timeout: by the time it opens, WebKitGTK is
/// already warm.
const COMPOSE_TIMEOUT_SECS: u64 = 20;

mod account_status;
mod add_account;
mod ai;
mod attach_text;
mod automation;
mod body;
mod calendar;
mod compose;
mod contacts;
mod imap_ops;
mod importer;
mod junk;
mod list;
mod mcp_bridge;
mod notify;
mod oauth_ipc;
mod refreshing_creds;
mod reindex;
mod rules;
mod search;
mod seed;
mod setup_ipc;
mod shared_creds;
mod sleep;
mod smart;
mod submit;
mod suggest;
mod sync_engine;
mod sync_once;
mod updater;
mod watch_health;
mod watch_reserve;
mod watcher;

#[derive(serde::Serialize, serde::Deserialize, Debug, ts_rs::TS)]
#[ts(export, export_to = "../../../apps/ui-next/src/ipc/")]
struct Check {
    name: String,
    /// Required checks gate the exit code. Optional ones are recorded as
    /// findings — we want to know about them without failing the spike.
    required: bool,
    passed: bool,
    #[serde(default)]
    detail: String,
}

/// Which locale the webview resolved, and which one the UI actually sorts with.
///
/// Reported rather than merely asserted, because the check that guards this
/// cannot say on its own which case it exercised. `LANG=C.UTF-8` (and an unset
/// `LANG`) resolve to `en-US-u-va-posix`, whose collation is codepoint-ish and
/// is what put `Ł` after `Zoe` on `archlinux:latest`; `lib/collate.ts` refuses
/// it and falls back. A green run under either locale looks identical from
/// outside, so without these two fields "the fallback fired" and "the fallback
/// was never needed" are indistinguishable — and a check whose green cannot be
/// interrogated is the failure mode this project keeps rediscovering.
#[derive(serde::Serialize, serde::Deserialize, Debug, ts_rs::TS)]
#[ts(export, export_to = "../../../apps/ui-next/src/ipc/")]
struct Collation {
    /// What `Intl` resolved from the session, before any policy is applied.
    environment: String,
    /// What list columns are ordered by. Differs from `environment` exactly
    /// when the fallback or the 11 §8 override fired.
    effective: String,
}

#[derive(serde::Serialize, serde::Deserialize, Debug, ts_rs::TS)]
#[ts(export, export_to = "../../../apps/ui-next/src/ipc/")]
struct SelfTestReport {
    user_agent: String,
    webkit_version: String,
    device_pixel_ratio: f64,
    viewport: String,
    collation: Collation,
    checks: Vec<Check>,
}

/// Whether the store opened, migrated, and can actually search — 06.
///
/// Reported in the verdict and REQUIRED, for the same reason `cwd_unchanged`
/// is: bundled SQLite is a new portability surface, and the ways it fails are
/// quiet. WAL is refused on some filesystems and SQLite silently continues in
/// rollback-journal mode; FTS5 is a compile-time option that a build can simply
/// lack. Both leave an app that starts normally and misbehaves later, which is
/// exactly the class of fault the nine-image matrix exists to catch.
#[derive(serde::Serialize, ts_rs::TS)]
#[ts(export, export_to = "../../../apps/ui-next/src/ipc/")]
struct StoreHealth {
    ok: bool,
    /// Absolute path actually used, so a surprising XDG value is visible
    /// rather than inferred.
    path: String,
    schema_version: i32,
    /// The mode in force, not the mode requested.
    journal_mode: String,
    /// Proven by a round trip that is rolled back, not assumed from the build.
    fts5: bool,
    /// Why not, when `ok` is false. Empty otherwise.
    detail: String,
}

/// Whether the session offers an OS keyring — 10 §2.1, 11 §2.1.
///
/// REQUIRED, but note carefully what is required: **not** that a keyring
/// exists. 11 §2.1 says "launching on a system with no Secret Service must
/// work", and there is no Secret Service on any of the nine matrix images, so
/// requiring one would fail every run. What is required is that the app could
/// *determine* the capability and name a backend for it — a probe that times
/// out, or cannot reach a bus it should be able to reach, leaves the app unable
/// to say where a credential would go, and that is a real fault.
///
/// `capability` is recorded rather than merely `ok` because "absent" and
/// "no session bus" are different machines with the same consequence, and a bug
/// report that cannot tell them apart wastes a round trip.
#[derive(serde::Serialize, ts_rs::TS)]
#[ts(export, export_to = "../../../apps/ui-next/src/ipc/")]
struct KeyringHealth {
    ok: bool,
    /// `available` | `activatable` | `absent` | `no-session-bus` | `unknown`.
    capability: String,
    /// `secret-service` | `encrypted-vault`. Never empty: 10 §2.1's
    /// "never a fallback: plaintext on disk" means every state names one.
    backend: String,
    /// Why, when the capability could not be determined. Empty otherwise.
    detail: String,
}

/// Whether a message can actually be stored with an ordering the UI agrees
/// with — 06 §3, and the three invariants `lm-ingest` owns.
///
/// REQUIRED, and it is the first check in this binary that exercises **ICU**.
/// `lm-collate` had no consumer until ingest, so the shipped AppImage has never
/// linked it: whether `libicui18n.so.70` resolves through the AppDir's
/// `$ORIGIN/../lib` rpath on nine distributions is a new portability surface,
/// and it is precisely the class of thing that works on the build host and
/// fails on one image.
///
/// ⚠ It runs against a **scratch database in a temporary directory**, not the
/// user's store, and deletes it. That is a real difference from
/// [`StoreHealth`], which deliberately probes the real file on the real
/// filesystem: what this check is for is the schema, ICU, and the invariants —
/// none of which are properties of the user's disk — and the alternative is
/// writing fixture mail into somebody's mailbox.
#[derive(serde::Serialize, ts_rs::TS)]
#[ts(export, export_to = "../../../apps/ui-next/src/ipc/")]
struct IngestHealth {
    ok: bool,
    /// Rows written by the fixture ingest. Reported rather than only asserted:
    /// a check that ingested nothing would report no violations either.
    messages: i64,
    memberships: i64,
    /// The ICU **actually loaded**, which is what generated the keys. Half of
    /// the `(locale, ICU version)` invalidation key, and worth having per image
    /// — a distribution loading a different libicu than the bundled one would
    /// show up here and nowhere else.
    icu_version: String,
    /// What the build linked against. A difference means the loader found
    /// another library, which is a situation to be able to report rather than
    /// to assume away.
    icu_at_build: String,
    /// Every invariant that did not hold. Empty when clean.
    violations: String,
    /// What the LIST QUERY returned over the probe store, in order.
    ///
    /// ⚠ Reported, not merely asserted, for the reason `messages` is: a query
    /// that returned nothing would satisfy an "is it sorted?" check trivially.
    /// This is the row the packaged binary's `list::page` actually produced,
    /// on this image, after a recompute flipped the live sort-key slot.
    list_order: String,
    /// Which slot the list query ordered by. Must follow the recompute.
    list_slot: String,
    detail: String,
}

#[derive(serde::Serialize, ts_rs::TS)]
#[ts(export, export_to = "../../../apps/ui-next/src/ipc/")]
struct Verdict {
    ok: bool,
    required_failed: usize,
    optional_failed: usize,
    host: HostInfo,
    store: StoreHealth,
    relocation: RelocationHealth,
    ingest: IngestHealth,
    keyring: KeyringHealth,
    sandbox: SandboxHealth,
    report: SelfTestReport,
}

/// Whether the WebKitGTK closure was relocated, and what happened if not —
/// [ADR-0008](../../../docs/adr/0008-webkitgtk-relocation-strategy.md).
///
/// REQUIRED, but note what is required: **not** that relocation succeeded.
/// Every failure here is a documented degradation — an over-long `$HOME`, a
/// `noexec` cache, a full disk — and an app that refused to start over any of
/// them would be a worse outcome than one that renders mail unsandboxed and
/// says so. What is required is that the app could *decide*, and that it is
/// running in one of the two states it knows about rather than a third.
#[derive(serde::Serialize, ts_rs::TS)]
#[ts(export, export_to = "../../../apps/ui-next/src/ipc/")]
struct RelocationHealth {
    ok: bool,
    /// `relocated` | `fallback`.
    mode: String,
    /// The cache root in force, or empty on the fallback.
    root: String,
    /// Why the fallback, when there is one. Empty otherwise.
    reason: String,
    /// Whether the app asked WebKit for a sandbox. ⚠ Distinct from whether it
    /// got one: `sandbox` below reports that, and on eight of the nine matrix
    /// images `bwrap` is absent so the answer is deliberately no.
    sandbox_requested: bool,
}

/// Whether the renderer is actually contained, and whether this host has what
/// containing it would take — [10 §4](../../../docs/10-security-privacy.md)'s
/// layer 3, and the fixture [ADR-0008](../../../docs/adr/0008-webkitgtk-relocation-strategy.md)
/// will be verified against.
///
/// ⚠ `renderer_isolated` is expected **false** today and that is not a defect.
/// The shipped relocation rewrites WebKitGTK's compiled-in helper path to a
/// RELATIVE one, and `bwrap` execs the web process in a mount namespace that
/// does not contain the AppImage's mountpoint — so the sandbox cannot be turned
/// on at all while that workaround is in use. ADR-0008 — **accepted 2026-08-13,
/// not yet implemented** — adopts the absolute-path relocation that lifts both
/// constraints together, with the sandbox gated on `sandbox_capability` rather
/// than assumed. Until that code lands, `false` here stays the correct answer.
///
/// ⚠⚠ **`ok` deliberately does NOT mean "the renderer is isolated".** Requiring
/// that would fail all nine images for a condition the design does not yet claim,
/// and this project does not ship checks that assert things that are not true.
/// It means **the measurement is valid** — we found the web process and could
/// compare its namespaces. Reporting "not isolated" because we never managed to
/// look is exactly the vacuous green that keeps being rediscovered here: it is
/// indistinguishable from the real answer and it would survive ADR-0008 landing.
///
/// So this is a *fixture*, not a gate on the security property. What it buys is
/// that [real-desktop.md §4](../../../docs/spike/real-desktop.md)'s single manual
/// observation — "WebKitWebProcess shares all five namespaces with its parent" —
/// becomes a fact recorded on nine images on every run, and the day the sandbox
/// does come up, the record says so without anyone having to remember to look.
#[derive(serde::Serialize, serde::Deserialize, Debug, ts_rs::TS)]
#[ts(export, export_to = "../../../apps/ui-next/src/ipc/")]
struct SandboxHealth {
    /// The measurement is trustworthy — not that the renderer is contained.
    ok: bool,
    /// Present at the path WebKitGTK has COMPILED IN, not merely on `PATH`.
    /// ADR-0008 M4: absent on eight support images, present on Mint.
    bwrap: bool,
    xdg_dbus_proxy: bool,
    /// Whether a `WebKitWebProcess` descended from us was found at all. When
    /// this is false every other field below is an absence of evidence.
    web_process_found: bool,
    /// Namespaces the web process does not share with this process. Empty is
    /// the current expected state.
    isolated_namespaces: Vec<String>,
    /// Namespaces it does share. All five, today.
    shared_namespaces: Vec<String>,
    /// True only if at least one of `user` or `mnt` is unshared — the two that
    /// make the difference between a contained renderer and a rearranged one.
    renderer_isolated: bool,
    /// What `bwrap` can actually DO here — **not** whether its file exists.
    ///
    /// `bwrap` above answers "is the binary at the compiled-in path", and that
    /// turned out to be two states where there are three:
    ///
    /// - `absent` — no `bwrap` at the path WebKitGTK execs
    /// - `denied` — present, and creating the namespaces the sandbox needs
    ///   **fails anyway**
    /// - `usable` — present, and a minimal unshare succeeds
    /// - `unknown` — the probe could not be run to a conclusion
    ///
    /// ⚠ `denied` is not exotic. Default-configured Docker is in it, and so is
    /// **Ubuntu 24.04**, which ships
    /// `kernel.apparmor_restrict_unprivileged_userns=1`. A file-existence check
    /// reports `bwrap: true` on such a machine and implies a sandbox that can
    /// never come up, which is the same shape as the keyring reporting `absent`
    /// on nine images that could not host one.
    ///
    /// ⚠⚠ It is measured by **attempting** the unshare, never inferred from
    /// `/proc/sys/user/max_user_namespaces`. Measured 2026-08-13 in default
    /// Docker: that sysctl reads **255889** while `bwrap` fails — the proxy
    /// says permitted and the syscall says no. Even `bwrap`'s own message
    /// blames the kernel, and the kernel is not what refused.
    sandbox_capability: String,
    detail: String,
}

#[derive(serde::Serialize, ts_rs::TS)]
#[ts(export, export_to = "../../../apps/ui-next/src/ipc/")]
struct HostInfo {
    /// Set by AppRun; tells us whether we are running from the AppImage or a
    /// plain cargo build.
    appimage: bool,
    distro: String,
    display_server: String,
    webkit_exec_path: String,
    /// Working directory at process entry, and whether it still holds.
    ///
    /// This is not diagnostics — it is an assertion. `build-appimage.sh`
    /// rewrites WebKitGTK's compiled-in helper path to the RELATIVE
    /// `usr/libexec/webkit2gtk-4.1`, and `AppRun` chdirs into the AppDir so it
    /// resolves (spike Finding 3). A `chdir()` anywhere — ours, or a
    /// dependency's — silently breaks the webview the next time WebKit spawns a
    /// helper, which can be long after the call that caused it.
    ///
    /// Recorded here so the failure is attributed at the moment it happens
    /// rather than diagnosed later from a helper-spawn error.
    startup_cwd: String,
    cwd_unchanged: bool,
}

/// Captured before anything else runs, so "unchanged" means unchanged since
/// process entry rather than since some later point that already moved.
static STARTUP_CWD: OnceLock<std::path::PathBuf> = OnceLock::new();

/// Where `main` leaves the launch stamp so it survives `relocate_or_exec`.
const START_NS_ENV: &str = "LM_START_NS";

/// Set once the UI has reported being ready, so a re-render cannot report twice.
static READY_REPORTED: AtomicBool = AtomicBool::new(false);

fn cwd_still_startup() -> (String, bool) {
    let start = STARTUP_CWD.get();
    let now = std::env::current_dir().ok();
    match (start, now) {
        (Some(s), Some(n)) => (s.display().to_string(), *s == n),
        // Either we never recorded it or the cwd has been deleted out from
        // under us. Both are "cannot vouch for it", which is not the same as
        // "fine" — report false rather than assume.
        (Some(s), None) => (s.display().to_string(), false),
        (None, _) => (String::new(), false),
    }
}

fn host_info() -> HostInfo {
    let distro = std::fs::read_to_string("/etc/os-release")
        .ok()
        .and_then(|s| {
            s.lines().find(|l| l.starts_with("PRETTY_NAME=")).map(|l| {
                l.trim_start_matches("PRETTY_NAME=")
                    .trim_matches('"')
                    .to_string()
            })
        })
        .unwrap_or_else(|| "unknown".into());

    let display_server = if std::env::var_os("WAYLAND_DISPLAY").is_some() {
        "wayland"
    } else if std::env::var_os("DISPLAY").is_some() {
        "x11"
    } else {
        "none"
    };

    let (startup_cwd, cwd_unchanged) = cwd_still_startup();

    HostInfo {
        appimage: std::env::var_os("LM_MAIL_APPIMAGE").is_some(),
        distro,
        display_server: display_server.into(),
        webkit_exec_path: std::env::var("WEBKIT_EXEC_PATH").unwrap_or_default(),
        startup_cwd,
        cwd_unchanged,
    }
}

/// Where the window manager puts its close/minimise/maximise cluster, and in
/// what order (docs/03-ui-spec.md §3.1).
///
/// Tauri decorations are off so the sidebar material can run to the window
/// edge, which means the app draws these itself — and an app that draws them
/// on the left by fiat, because macOS does, is a familiarity trap. Where the
/// desktop states a preference, follow it.
///
/// Read from the desktop's own configuration rather than guessed from
/// XDG_CURRENT_DESKTOP: a KDE user who has moved their buttons to the left is
/// still a KDE user. Falls back to the near-universal Linux default of
/// `minimise, maximise, close` on the right.
#[derive(serde::Serialize, ts_rs::TS)]
#[ts(export, export_to = "../../../apps/ui-next/src/ipc/")]
struct ButtonLayout {
    /// "left" or "right"
    side: String,
    /// ordered subset of "minimise" | "maximise" | "close"
    order: Vec<String>,
    /// where the answer came from, so the UI can say "defaulted" honestly
    source: String,
}

/// Decode KWin's button letters into an ordered cluster.
///
/// `M`=menu `S`=on-all-desktops `H`=help `I`=minimise `A`=maximise `X`=close;
/// everything that is not one of our three is dropped rather than rejected,
/// because KWin gains decoration buttons from time to time and an unknown
/// letter is not an error.
///
/// Whichever side carries the window controls wins, and left is checked first:
/// a user who has moved them left has expressed a preference, and the default
/// `ButtonsOnLeft=MS` decodes to nothing, so the common case still lands right.
fn parse_kwin_buttons(left: &str, right: &str) -> Option<(String, Vec<String>)> {
    fn decode(s: &str) -> Vec<String> {
        s.chars()
            .filter_map(|c| match c {
                'I' => Some("minimise".to_string()),
                'A' => Some("maximise".to_string()),
                'X' => Some("close".to_string()),
                _ => None,
            })
            .collect()
    }
    let l = decode(left);
    let (side, order) = if l.is_empty() {
        ("right", decode(right))
    } else {
        ("left", l)
    };
    if order.is_empty() {
        return None;
    }
    Some((side.to_string(), order))
}

fn kde_button_layout() -> Option<ButtonLayout> {
    let path = dirs_config()?.join("kwinrc");
    let text = std::fs::read_to_string(path).ok()?;

    let mut left = None;
    let mut right = None;
    for line in text.lines() {
        let line = line.trim();
        if let Some(v) = line.strip_prefix("ButtonsOnLeft=") {
            left = Some(v.to_string());
        } else if let Some(v) = line.strip_prefix("ButtonsOnRight=") {
            right = Some(v.to_string());
        }
    }
    // KWin's own defaults when the keys are absent, which is the usual case —
    // Plasma only writes them once the user changes something.
    let left = left.unwrap_or_else(|| "MS".into());
    let right = right.unwrap_or_else(|| "HIAX".into());

    let (side, order) = parse_kwin_buttons(&left, &right)?;
    Some(ButtonLayout {
        side,
        order,
        source: "kwinrc".into(),
    })
}

/// Decode GNOME's `button-layout`, e.g. `appmenu:minimize,maximize,close`.
///
/// The colon is the title bar: names before it sit left, names after it right.
/// Unknown names (`appmenu`, `icon`, `spacer`) are dropped for the same reason
/// as KWin's unknown letters.
fn parse_gnome_layout(raw: &str) -> Option<(String, Vec<String>)> {
    fn decode(s: &str) -> Vec<String> {
        s.split(',')
            .filter_map(|t| match t.trim() {
                "minimize" => Some("minimise".to_string()),
                "maximize" => Some("maximise".to_string()),
                "close" => Some("close".to_string()),
                _ => None,
            })
            .collect()
    }
    let raw = raw.trim().trim_matches('\'').trim_matches('"');
    let (before, after) = raw.split_once(':')?;
    let l = decode(before);
    let (side, order) = if l.is_empty() {
        ("right", decode(after))
    } else {
        ("left", l)
    };
    if order.is_empty() {
        return None;
    }
    Some((side.to_string(), order))
}

fn gnome_button_layout() -> Option<ButtonLayout> {
    let out = std::process::Command::new("gsettings")
        .args(["get", "org.gnome.desktop.wm.preferences", "button-layout"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let (side, order) = parse_gnome_layout(&String::from_utf8_lossy(&out.stdout))?;
    Some(ButtonLayout {
        side,
        order,
        source: "gsettings".into(),
    })
}

fn dirs_config() -> Option<std::path::PathBuf> {
    if let Some(x) = std::env::var_os("XDG_CONFIG_HOME") {
        return Some(std::path::PathBuf::from(x));
    }
    std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".config"))
}

/// Which physical key `⌘` maps to, per [03 §12] and the decision recorded in
/// docs/spike/real-desktop.md §8.
///
/// **Ctrl on KDE, Super elsewhere.** Measured on a live Plasma session: 71
/// `Meta+…` combinations are already bound and 11 of §12's 30 collide, including
/// ⌘1/⌘2 (the Mail/Calendar switch), ⌘W and ⌘Q. Those are compositor grabs — on
/// Wayland the app cannot receive them at all, so defaulting to Super on KDE
/// ships bindings that are dead rather than merely contested.
///
/// Detected from the desktop rather than assumed, and it stays a preference:
/// the default is about which is *reachable*, not which is *better*.
#[tauri::command]
fn modifier_default() -> String {
    let desktop = std::env::var("XDG_CURRENT_DESKTOP")
        .unwrap_or_default()
        .to_uppercase();
    if desktop.split(':').any(|d| d == "KDE") {
        "ctrl".into()
    } else {
        "super".into()
    }
}

/// Whether this launch asked to be verified — i.e. `--selftest` was passed.
///
/// ⚠ The self-test **drives the real UI**, and that is what makes it evidence:
/// it switches theme, layout, sidebar and menu bar, doubles the root font size,
/// and mirrors the document to RTL, all on the live window. Findings 12, 13 and
/// 14 were all caught that way and none of them could have been caught by
/// checks that only inspected. It is not being made gentler.
///
/// What it must not do is run when nobody asked. MEASURED 2026-08-13 on a plain
/// launch: 73 checks, **13 whole-window palette repaints in 1.58 s**, including
/// single-frame flashes of the light palette (`#ECECEC`) between dark frames —
/// a full-field luminance flash, repeated. The app ran its acceptance suite in
/// front of the user on every start, in the AppImage and in the browser alike.
///
/// ⚠ This is a COMMAND rather than a query parameter on the main window's URL
/// because that window is declared in `tauri.conf.json`, not built here. Giving
/// it a URL would mean constructing it in code and restating `decorations`,
/// `center` and the minimum sizes — and `decorations: false` is load-bearing
/// for Finding 13's window controls. Rewriting that to pass a flag would risk
/// the window chrome to save a round trip the frontend already makes twice.
///
/// ⚠ It also cannot be done with `on_page_load` + `eval`, the way `__setTheme`
/// and `__openSettings` are: that event fires *after* the load event, by which
/// point React has mounted and the effect has already decided.
#[tauri::command]
fn selftest_requested() -> bool {
    *SELFTEST.get().unwrap_or(&false)
}

#[tauri::command]
fn wm_button_layout() -> ButtonLayout {
    kde_button_layout()
        .or_else(gnome_button_layout)
        .unwrap_or_else(|| ButtonLayout {
            side: "right".into(),
            order: vec!["minimise".into(), "maximise".into(), "close".into()],
            source: "default".into(),
        })
}

/// §7: compose is a separate WINDOW, not a sheet, "because the reference
/// behaviour is that composing does not block reading". Building it as an
/// overlay would be the easy deviation and would quietly lose the property the
/// spec is actually asking for.
///
/// It also exercises something the packaging has never been asked to do: a
/// second WebKitGTK webview, which spawns its own helper processes through the
/// relocated (relative) libexec path from spike Finding 3. If that relocation
/// were fragile, a second window is where it would show.
/// ⚠⚠ `theme` IS CARRIED ON THE URL, AND IT IS A PRODUCT FIX, NOT A HARNESS ONE.
///
/// The theme lives in `App`'s React state, and this window mounts `<Compose/>`
/// — so it never set `data-theme` at all, and `tokens.css` gives
/// `:root:not([data-theme])` the DARK token set unconditionally. **A user who
/// chose Light and pressed New Message got a dark window**, every time, since
/// the window was drawn.
/// ❗ Same root cause this file's `<Compose/>` header already records for §12's
/// `⌘W` handler: anything that lives in `App` does not exist here. The theme is
/// the next instance of it, and `LM_MAIL_THEME` being ignored was the symptom
/// that got noticed because a harness watched it.
///
/// ⚠ On the URL rather than through a second IPC round trip, because the window
/// must be right at FIRST PAINT — `tokens.css` carries a pre-JS default
/// precisely so there is no flash of the wrong theme, and a value fetched after
/// mount would reintroduce exactly that flash.
/// ⚠⚠ VALIDATED AGAINST THE THREE KNOWN MODES BEFORE INTERPOLATION, the same
/// rule `on_page_load` applies to `LM_MAIL_THEME`: this is going into a URL.
#[tauri::command]
fn open_compose(
    app: tauri::AppHandle,
    theme: Option<String>,
    mode: Option<String>,
    message_id: Option<i64>,
) -> Result<(), String> {
    use tauri::WebviewUrl;

    let valid_mode = match mode.as_deref() {
        Some(m @ ("reply" | "reply_all" | "forward")) => Some(m),
        _ => None,
    };
    let valid_id = message_id.filter(|id| *id > 0);

    // Focus the existing one rather than stacking duplicates.
    if let Some(w) = app.get_webview_window("compose") {
        let _ = w.set_focus();
        if let (Some(m), Some(id)) = (valid_mode, valid_id) {
            let script = format!("window.__loadComposeSeed?.('{m}', {id})");
            if let Err(e) = w.eval(&script) {
                eprintln!("lm-mail: could not deliver `{script}` to compose: {e}");
            }
        }
        return Ok(());
    }

    let mut url = match theme.as_deref() {
        Some(t @ ("light" | "dark" | "oled")) => format!("index.html?compose=1&theme={t}"),
        // ⚠ Anything else — absent, or a value this build does not know — falls
        // back to the plain URL rather than being passed through. The webview
        // then keeps the CSS default, which is the same thing that happened
        // before this parameter existed.
        _ => "index.html?compose=1".to_string(),
    };
    if let (Some(m), Some(id)) = (valid_mode, valid_id) {
        url.push_str(&format!("&mode={m}&replyTo={id}"));
    }

    let title = match valid_mode {
        Some("reply") => "Reply",
        Some("reply_all") => "Reply All",
        Some("forward") => "Forward",
        _ => "New Message",
    };

    tauri::WebviewWindowBuilder::new(&app, "compose", WebviewUrl::App(url.into()))
        .title(title)
        .inner_size(720.0, 560.0)
        .min_inner_size(480.0, 360.0)
        .decorations(false)
        .build()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// The compose window's own liveness signal.
///
/// The self-test deliberately does not run in that window (two windows would
/// emit two verdicts for one launch), so without this the second webview could
/// fail to load and nothing would say so — the main window would still report a
/// clean 63/63. This prints a marker the harness can grep for, which is what
/// makes "a second WebKitGTK webview works in the AppImage" checkable headlessly
/// instead of needing a desktop.
/// Evaluate a driving hook in the webview and SAY SO IF IT FAILS.
///
/// ⚠⚠ EVERY CALLER USED TO BE `let _ = window.eval(...)`, AND TWO OF THE THREE
/// HOOKS DID NOT EXIST. `window.__setAddresses` and `window.__openSettings`
/// have been evaluated since the screenshot harness was written and were never
/// defined in the frontend, so `LM_MAIL_SHOW_ADDRESSES=1` and
/// `LM_MAIL_OPEN_SETTINGS=1` photographed the default state in silence —
/// `packaging/screenshot.sh` passes the second one specifically to capture the
/// Settings sheet. Found 2026-08-31.
///
/// ❗ `eval` returning `Ok` does NOT mean the script ran: it means the script
/// was DELIVERED. A ReferenceError inside the webview is not reported back
/// through this API at all, which is why the fix is a hook that exists rather
/// than a check here — this function only removes the other half of the
/// silence, a delivery that failed.
fn drive<R: tauri::Runtime>(window: &tauri::Webview<R>, script: &str) {
    if let Err(e) = window.eval(script) {
        eprintln!("lm-mail: could not deliver `{script}` to the webview: {e}");
    }
}

/// One point on NFR-1's timeline, printed as milliseconds since the launch
/// stamp.
///
/// ⚠⚠ WHY BOUNDARIES AND NOT A PROFILE. Session 28 measured cold start at
/// 1.69 s against a 1.2 s bar and could not say where the time went, and
/// picking a suspect from reading is the mistake this estate keeps catching.
/// These are the four boundaries a launch actually crosses before the frontend
/// can start: the relocation exec, the store opening, the sync engine
/// starting, and Tauri handing over. What remains after the last one is the
/// webview, and the frontend reports its own share through `ui_ready`.
///
/// ⚠ Println, not a log crate: this has to be greppable out of an app log by a
/// rig, which is the only place the number is ever read.
fn stamp(label: &str) {
    let Some(started) = std::env::var(START_NS_ENV)
        .ok()
        .and_then(|v| v.parse::<u128>().ok())
    else {
        return;
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(started);
    // ⚠ The pid is not decoration: `relocate_or_exec` may exec a second process
    // that inherits the same launch stamp, so without it two processes' stamps
    // read as one timeline with an unexplained jump in the middle.
    println!(
        "lm-mail: t+{} ms [pid {}] {label}",
        (now.saturating_sub(started)) / 1_000_000,
        std::process::id()
    );
}

/// NFR-1's stopwatch, stopped by the UI rather than by a guess.
///
/// ⚠⚠ WHY THE FRONTEND STOPS IT. NFR-1 is "cold start **to interactive** \u{2264} 1.2 s
/// with a 200k-message store". Nothing in the core can observe "interactive":
/// the process is up long before a window exists, and the window exists long
/// before the first page of the list is on it. The one place that knows is the
/// component that just rendered those rows.
///
/// ⚠ It prints a marker rather than returning a number, because the thing that
/// needs it is a harness reading a log, not a caller. `packaging/tripwires.sh`
/// greps for it in the shipped binary too — this feature is a measurement
/// surface, and a measurement surface that gets stripped is worse than none.
///
/// ⚠ ONCE. React re-renders; a second report would be a second, wrong answer to
/// "how long did the cold start take".
#[tauri::command]
fn ui_ready(rows: usize, page_ms: f64, query_ms: f64) {
    if READY_REPORTED.swap(true, Ordering::SeqCst) {
        return;
    }
    // ⚠ The webview's own share, measured on its own clock and reported here
    // rather than inferred. `page_ms` is `performance.now()` at the moment the
    // rows were set — i.e. everything the document did — and `query_ms` is the
    // `list_messages` round trip inside it. The difference between them is JS
    // load, parse, mount and render, which nothing on the Rust side can see.
    println!("lm-mail: webview {page_ms:.0} ms, of which list_messages {query_ms:.0} ms");
    let Some(started) = std::env::var(START_NS_ENV)
        .ok()
        .and_then(|v| v.parse::<u128>().ok())
    else {
        // ⚠ Says so rather than printing a made-up number. A missing stamp
        // means the process did not come through `main`'s first lines, which is
        // a fact worth seeing in the log.
        println!("lm-mail: ready with rows={rows} (no launch stamp — cannot time it)");
        return;
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(started);
    let ms = (now.saturating_sub(started)) / 1_000_000;
    println!("lm-mail: ready in {ms} ms with rows={rows}");
}

#[tauri::command]
fn compose_ready(app: tauri::AppHandle, webkit: String, controls: usize, theme: String) {
    // ⚠ `controls` is not decoration. §3.1: with `decorations: false` there is
    // no titlebar, so a control the app does not draw does not exist — and this
    // window shipped drawing none, closable only by a window manager that
    // happened to bind Alt+F4. The matrix asserts this is non-zero.
    // ⚠⚠ `theme` IS APPENDED, NEVER INSERTED. `test-matrix.sh` greps
    // `COMPOSE_WINDOW_READY .*controls=[0-9]*`; a field placed before
    // `controls` would still match but a field placed between them would
    // change what that pattern captures.
    // ❗ It is the attribute the DOCUMENT carries, read by the webview from
    // `document.documentElement`, not the value the code meant to apply. Until
    // 2026-09-09 this window applied none at all and `tokens.css` gave
    // `:root:not([data-theme])` the dark set, so a user on Light got a dark
    // compose window — reporting the INTENT would have printed "light" for
    // exactly that broken build.
    println!("COMPOSE_WINDOW_READY webkit={webkit} controls={controls} theme={theme}");
    COMPOSE_READY.store(true, Ordering::SeqCst);
    // The main window may already have reported and be waiting on this.
    if *SELFTEST.get().unwrap_or(&false) && REPORTED.load(Ordering::SeqCst) {
        app.exit(0);
    }
}

/// `$XDG_DATA_HOME/lm-mail/store.db`, per 06 §1.
///
/// Falls back to `$HOME/.local/share` — the XDG default — rather than to the
/// current directory. Finding 3 relocates WebKitGTK's helper path relative to
/// the working directory, so anything that writes relative to CWD is one
/// `chdir` away from writing somewhere surprising.
fn store_path() -> std::path::PathBuf {
    let base = std::env::var_os("XDG_DATA_HOME")
        .map(std::path::PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| {
            std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".local/share"))
        })
        .unwrap_or_else(std::env::temp_dir);
    base.join("lm-mail").join("store.db")
}

fn store_health() -> StoreHealth {
    store_health_at(store_path())
}

/// Split from [`store_health`] so the FAILURE path is reachable from a test.
///
/// It matters: this gates the matrix verdict on nine images, and a gate that
/// has only ever been observed passing is not evidence that it can fail. The
/// green result means something only because `a_store_that_cannot_open_fails_
/// the_gate` shows the red one is reachable.
fn store_health_at(path: std::path::PathBuf) -> StoreHealth {
    let shown = path.display().to_string();

    let store = match lm_store::Store::open(&path) {
        Ok(s) => s,
        Err(e) => {
            return StoreHealth {
                ok: false,
                path: shown,
                schema_version: -1,
                journal_mode: String::new(),
                fts5: false,
                detail: e.to_string(),
            }
        }
    };

    let journal = store.journal_mode().unwrap_or_default();
    let version = store.schema_version().unwrap_or(-1);
    let (fts5, probe_err) = match store.fts5_probe() {
        Ok(v) => (v, String::new()),
        Err(e) => (false, e.to_string()),
    };

    // WAL is required rather than preferred: 02 §5's reader/writer model is
    // built on it, and a store quietly running in `delete` mode would serialise
    // every reader behind the writer under load — a performance cliff that
    // appears in production and never in a test that opens one connection.
    let wal = journal.eq_ignore_ascii_case("wal");
    let mut detail = String::new();
    if !wal {
        detail.push_str(&format!("journal_mode is `{journal}`, expected `wal`; "));
    }
    if !fts5 {
        detail.push_str(&format!("FTS5 probe failed ({probe_err}); "));
    }
    if version != lm_store::expected_version() {
        detail.push_str(&format!(
            "schema is v{version}, expected v{}; ",
            lm_store::expected_version()
        ));
    }

    StoreHealth {
        ok: wal && fts5 && version == lm_store::expected_version(),
        path: shown,
        schema_version: version,
        journal_mode: journal,
        fts5,
        detail: detail.trim_end_matches("; ").to_string(),
    }
}

/// Records what [`relocate_or_exec`] decided, for the verdict.
///
/// A `OnceLock` rather than a re-derivation: by the time the verdict is
/// assembled the decision has already been acted on (possibly by replacing the
/// process), and asking again would answer a different question.
static RELOCATION: std::sync::OnceLock<(String, String, String, bool)> = std::sync::OnceLock::new();

/// ADR-0008. Builds the relocated WebKit cache and **replaces this process**
/// with one running out of it, or records why it could not and carries on.
///
/// ⚠ **This has to `exec`, and that is not a style choice.**
/// `libwebkit2gtk-4.1.so.0` is a `NEEDED` entry on this binary, so the dynamic
/// linker maps it before `main` is entered. The compiled-in helper path in the
/// copy this process already holds cannot be changed, and WebKitGTK 2.50 has no
/// environment override — `WEBKIT_EXEC_PATH` does not appear in the shipped
/// library at all. The only way to run with a patched library is to run a
/// binary that loads one, which means running from the cache.
///
/// `packaging/sandbox-relocate.sh` never meets this problem because it patches
/// the AppDir and *then* launches. A shipped binary has no equivalent moment.
///
/// ⚠ The sandbox is requested **only** where the capability probe says it could
/// come up. `absent` and `denied` get an honest unsandboxed renderer that
/// reports itself, by design rather than as an error path — M8 measured
/// `denied` as an Ubuntu-family policy, and on the nine matrix images the
/// answer is `absent` on eight and `denied` on Mint, so none of them will ask.
fn relocate_or_exec() {
    use std::os::unix::process::CommandExt;

    let exe = match std::env::current_exe() {
        Ok(e) => e,
        Err(e) => {
            RELOCATION.get_or_init(|| {
                (
                    "fallback".into(),
                    String::new(),
                    format!("current_exe: {e}"),
                    false,
                )
            });
            return;
        }
    };

    stamp("relocate: asking lm_relocate::prepare");
    let outcome = lm_relocate::prepare(&exe, None);
    stamp("relocate: prepare answered");
    match outcome {
        lm_relocate::Outcome::Relocated { root } => {
            RELOCATION.get_or_init(|| {
                (
                    "relocated".into(),
                    root.display().to_string(),
                    String::new(),
                    std::env::var_os("WEBKIT_FORCE_SANDBOX").is_some(),
                )
            });
        }
        lm_relocate::Outcome::Fallback(why) => {
            RELOCATION.get_or_init(|| ("fallback".into(), String::new(), why.to_string(), false));
        }
        lm_relocate::Outcome::ExecFrom { root, binary, .. } => {
            let (cap, _) = bwrap_capability();
            stamp("relocate: bwrap probe answered, about to exec");
            let mut cmd = std::process::Command::new(&binary);
            cmd.args(std::env::args_os().skip(1))
                .env(lm_relocate::RELOCATED_ENV, &root);
            // Set in the CHILD's environment rather than this one. WebKit reads
            // it during library initialisation, and this process initialised
            // its copy before `main` ran — so setting it here would be too late
            // in exactly the way that is hard to notice.
            if cap == "usable" {
                cmd.env("WEBKIT_FORCE_SANDBOX", "1");
            }
            // `exec` only returns on failure. Falling through is correct: the
            // unpatched library still works the old way.
            let e = cmd.exec();
            RELOCATION.get_or_init(|| {
                (
                    "fallback".into(),
                    String::new(),
                    format!("exec {}: {e}", binary.display()),
                    false,
                )
            });
        }
    }
}

fn relocation_health() -> RelocationHealth {
    let (mode, root, reason, sandbox_requested) = RELOCATION.get().cloned().unwrap_or_else(|| {
        (
            "fallback".into(),
            String::new(),
            "not evaluated".into(),
            false,
        )
    });
    RelocationHealth {
        // Both states are acceptable; not having decided is not.
        ok: mode == "relocated" || (mode == "fallback" && !reason.is_empty()),
        mode,
        root,
        reason,
        sandbox_requested,
    }
}

/// Probes the session for a Secret Service and reports it as a capability.
///
/// Split out so the FAILURE path is reachable from a test — the same reason
/// `store_health_at` is split. See `an_undeterminable_keyring_fails_the_gate`.
fn keyring_health_from(k: lm_secrets::Keyring) -> KeyringHealth {
    let detail = match &k {
        lm_secrets::Keyring::Unknown(why) => why.clone(),
        _ => String::new(),
    };
    KeyringHealth {
        // Absence is a pass. Not knowing is not.
        ok: !matches!(k, lm_secrets::Keyring::Unknown(_)),
        capability: k.as_str().to_string(),
        backend: k.backend().as_str().to_string(),
        detail,
    }
}

/// Ingests a fixture batch into a scratch store and checks 06 §3's invariants.
///
/// The fixture is small on purpose. This is a **portability** check, not a
/// performance one — the numbers behind the schema were measured by the probes
/// in `packaging/`, against 200k-row fixtures, and repeating that here would
/// add half a minute to every image for a number nobody would read.
///
/// What it does prove, per distribution: migration 0002 applies to a fresh
/// store; ICU links and produces sort keys in the packaged binary; the keys
/// order the way the collator says; and all three invariants hold across a
/// batch, a mailbox move, and a locale recompute that flips the live slot.
fn ingest_health_at(dir: std::path::PathBuf, locale: &str) -> IngestHealth {
    let icu_version = lm_collate::icu_version();
    let icu_at_build = lm_collate::icu_version_at_build().to_string();
    let bad = |detail: String| IngestHealth {
        ok: false,
        messages: 0,
        memberships: 0,
        icu_version: icu_version.clone(),
        icu_at_build: icu_at_build.clone(),
        violations: String::new(),
        list_order: String::new(),
        list_slot: String::new(),
        detail,
    };

    let store = match lm_store::Store::open(dir.join("probe.db")) {
        Ok(s) => s,
        Err(e) => return bad(format!("scratch store would not open: {e}")),
    };
    let conn = store.conn();

    if let Err(e) = conn.execute_batch(
        "INSERT INTO accounts
           (id, uuid, display_name, email, kind, protocol_config, secret_handle,
            sync_policy, state, created_at, updated_at)
         VALUES (1, 'probe', 'Probe', 'probe@example.invalid', 'local', '{}', 'none',
                 '{}', '{}', 0, 0);
         INSERT INTO mailboxes (id, account_id, name, path) VALUES (1, 1, 'INBOX', 'INBOX');
         INSERT INTO mailboxes (id, account_id, name, path) VALUES (2, 1, 'Archive', 'Archive');",
    ) {
        return bad(format!("fixture account/mailboxes: {e}"));
    }

    // Names chosen so the ordering is locale-SENSITIVE: `Ärger` sorts with `A`
    // under German and after `Z` under Swedish, so a recompute that publishes
    // nothing shows up as an unchanged order rather than as a pass.
    let fixture = ["Zeta", "Ärger", "Anna", "Émile", "bo"];
    let batch: Vec<lm_ingest::IngestMessage> = fixture
        .iter()
        .enumerate()
        .map(|(i, name)| lm_ingest::IngestMessage {
            account_id: 1,
            sender_name: Some((*name).to_string()),
            sender_addr: Some(format!("s{i}@example.invalid")),
            subject: Some(format!("probe {i}")),
            date_received: 1_700_000_000 + i as i64,
            body_state: "none".into(),
            mailbox_ids: vec![1],
            fts_body: Some("probe body".into()),
            // ⚠ ONE message carries recipients, and they are DIFFERENT people
            // in To and in Cc. Migration 0006 split the indexed column so that
            // `to:` and `cc:` stop meaning the same thing; a fixture where the
            // same address appears in both would pass either way.
            to_addrs: (i == 0)
                .then(|| r#"[{"name":"Ada","addr":"ada@example.invalid"}]"#.to_string()),
            cc_addrs: (i == 0)
                .then(|| r#"[{"name":"Bob","addr":"bob@example.invalid"}]"#.to_string()),
            ..Default::default()
        })
        .collect();

    // Before any stamp: keys are NULL by design, and that must not be a
    // violation. This is the residual 06 §3 named, exercised on every image.
    let ingestor = match lm_ingest::Ingestor::from_store(conn) {
        Ok(i) => i,
        Err(e) => return bad(format!("ingestor: {e}")),
    };
    if ingestor.has_collation() {
        return bad("an ingestor invented a collation with no stamp present".into());
    }
    let ids = match ingestor.ingest(conn, &batch, 0) {
        Ok(v) => v,
        Err(e) => return bad(format!("ingest: {e}")),
    };

    // The UI's locale, published as the first stamp, then a second mailbox and
    // a recompute — the three operations that maintain the denormalisation.
    if let Err(e) = lm_ingest::Ingestor::publish_first_stamp(conn, locale, &icu_version, 2, 0) {
        return bad(format!("first stamp: {e}"));
    }
    let live = match lm_ingest::Ingestor::from_store(conn) {
        Ok(i) => i,
        Err(e) => return bad(format!("ingestor after stamp: {e}")),
    };
    if let Err(e) = live.add_to_mailbox(conn, ids[0], 2) {
        return bad(format!("add_to_mailbox: {e}"));
    }
    if let Err(e) = lm_ingest::Ingestor::recompute(conn, locale, &icu_version, 2, 1) {
        return bad(format!("recompute: {e}"));
    }
    // The recompute must have moved the live slot, or it published nothing.
    match lm_ingest::read_stamp(conn) {
        Ok(Some(st)) if st.active_key == lm_ingest::Slot::B => {}
        Ok(other) => return bad(format!("the recompute did not publish: {other:?}")),
        Err(e) => return bad(format!("stamp: {e}")),
    }

    let violations = match lm_ingest::verify(conn) {
        Ok(v) => v,
        Err(e) => return bad(format!("verify: {e}")),
    };
    let messages: i64 = conn
        .query_row("SELECT count(*) FROM messages", [], |r| r.get(0))
        .unwrap_or(-1);
    let memberships: i64 = conn
        .query_row("SELECT count(*) FROM message_mailboxes", [], |r| r.get(0))
        .unwrap_or(-1);

    let expected = fixture.len() as i64;
    let mut detail = String::new();
    if messages != expected {
        detail.push_str(&format!(
            "ingested {messages} messages, expected {expected}; "
        ));
    }
    if memberships != expected + 1 {
        detail.push_str(&format!(
            "{memberships} membership rows, expected {}; ",
            expected + 1
        ));
    }

    // ⚠⚠ THE LIST QUERY, in the packaged binary, on this image, AFTER the
    // recompute above flipped the live sort-key slot.
    //
    // Everything before this line proves the DATA is right. This proves the
    // QUERY that reads it is right, and the two fail differently: 06 §3 makes
    // the ORDER BY column a runtime choice, so a query that cached the slot
    // name keeps ordering by the column the recompute just abandoned — no
    // error, no violation, just a mailbox sorted under a collation the user no
    // longer has. `lm_ingest::verify` cannot see that; only reading through the
    // query can.
    //
    // ⚠ Ordered by SENDER deliberately, not by date. The date ordering uses no
    // slot at all, so it would pass against a query that had lost track of the
    // slot entirely.
    let (list_order, list_slot) = match list::page(conn, 1, list::Sort::Sender, 0, 50) {
        Ok(p) => {
            if p.rows.len() as i64 != expected {
                detail.push_str(&format!(
                    "the list query returned {} of {expected} rows; ",
                    p.rows.len()
                ));
            }
            // The recompute published the second slot; the query must follow.
            match p.sort_key_slot.as_deref() {
                Some("b") => {}
                other => detail.push_str(&format!(
                    "the list query ordered by slot {other:?} after a recompute                      published `b`; "
                )),
            }
            (
                p.rows
                    .iter()
                    .map(|r| r.sender_display.clone())
                    .collect::<Vec<_>>()
                    .join(","),
                p.sort_key_slot.unwrap_or_default(),
            )
        }
        Err(e) => {
            detail.push_str(&format!("the list query failed: {e}; "));
            (String::new(), String::new())
        }
    };

    // ⚠⚠ 04 §6's SEARCH, through the REAL index, in the packaged binary, on
    // this image. Everything above proves the rows are right; this proves the
    // FTS5 the AppImage actually links behaves as `lm-search` assumes.
    //
    // ⚠ It is here rather than as a field of its own because it is not a new
    // health signal — it is the same "does this build work" question, and
    // folding it into `detail` means a failure names itself in the matrix
    // without every image's report growing a column.
    //
    // ❗ The two negative cases are the point. Before 0006 the first two passed
    // and the next two did NOT, because `to:` and `cc:` were one column — and
    // a search that returns too much reads as generous rather than as wrong.
    // The last is the JSON defect: `to_addrs` is stored as JSON and the index
    // was given it literally, so `name` and `addr` were tokens on every message
    // with any recipient.
    for (query, want) in [
        ("to:ada", 1usize),
        ("cc:bob", 1),
        ("to:bob", 0),
        ("cc:ada", 0),
        ("to:name", 0),
        ("to:addr", 0),
    ] {
        match search::page(conn, query, 50, 0) {
            Ok(p) if p.page.rows.len() == want => {}
            Ok(p) => detail.push_str(&format!(
                "`{query}` found {} messages, expected {want}; ",
                p.page.rows.len()
            )),
            Err(e) => detail.push_str(&format!("`{query}` failed: {e}; ")),
        }
    }

    IngestHealth {
        ok: violations.is_empty() && detail.is_empty(),
        messages,
        memberships,
        icu_version,
        icu_at_build,
        list_order,
        list_slot,
        violations: violations
            .iter()
            .map(|v| v.to_string())
            .collect::<Vec<_>>()
            .join("; "),
        detail: detail.trim_end_matches("; ").to_string(),
    }
}

/// Runs the probe in a temporary directory and removes it afterwards.
fn ingest_health(locale: &str) -> IngestHealth {
    let dir = std::env::temp_dir().join(format!("lm-mail-ingest-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let out = ingest_health_at(dir.clone(), locale);
    let _ = std::fs::remove_dir_all(&dir);
    out
}

/// Sorts `names` the way the STORE will — ICU sort key bytes, with codepoint
/// order as the tiebreak — so the webview can compare it against its own
/// `Intl.Collator`.
///
/// ⚠ This is the check the whole sender-ordering design rests on, and until now
/// it existed only as a one-off spike measurement on one machine
/// (`docs/spike/sender-sort-key-2026-08-13.md`). The claim is that
/// `Intl.Collator` in the webview and `ucol_getSortKey` in the binary produce
/// the same order because they are the same library and the same CLDR data. On
/// nine distributions that is a claim, not a fact, and this is what lets the
/// matrix turn it into one.
///
/// ⚠ Gated on `--selftest`. It is a test affordance, not product surface, and a
/// command the renderer can call is a command hostile HTML can eventually
/// reach.
#[tauri::command]
fn sort_by_ingest_key(locale: String, names: Vec<String>) -> Result<Vec<String>, String> {
    if !selftest_requested() {
        return Err("sort_by_ingest_key is a self-test affordance".into());
    }
    let collator = lm_collate::Collator::open(&locale).map_err(|e| e.to_string())?;
    let mut v = names;
    // `ORDER BY sender_sort_key, sender_display, id`, expressed in Rust. The
    // tiebreak is not decoration: collation treats canonically equivalent
    // strings as equal, so without it two rows order by whatever the sort does
    // with ties.
    v.sort_by(|a, b| {
        collator
            .sort_key(a)
            .cmp(&collator.sort_key(b))
            .then_with(|| a.cmp(b))
    });
    Ok(v)
}

fn keyring_health() -> KeyringHealth {
    keyring_health_from(lm_secrets::probe_keyring())
}

/// The five namespaces `real-desktop.md` §4 compared by hand. Ordered so the
/// two that decide `renderer_isolated` come first.
const NAMESPACES: [&str; 5] = ["user", "mnt", "pid", "net", "ipc"];

/// Parent pid, from field 4 of `/proc/<pid>/stat`.
///
/// ⚠ Parsed from the LAST `)` rather than by splitting on whitespace: field 2 is
/// the executable name in parentheses and may itself contain spaces or
/// parentheses, which is the classic way this parse goes wrong on exactly the
/// processes it matters for.
fn parse_ppid(stat: &str) -> Option<u32> {
    let after = &stat[stat.rfind(')')? + 1..];
    after.split_whitespace().nth(1)?.parse().ok()
}

fn parent_pid(pid: u32) -> Option<u32> {
    parse_ppid(&std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?)
}

/// A `WebKitWebProcess` descended from us.
///
/// ⚠ Descent is checked rather than assumed. Another application's web process
/// would answer the same `comm`, and measuring a stranger's namespaces would
/// produce a confident, wrong answer. The walk allows several hops because the
/// sandbox — when it is on — inserts two `bwrap` processes between us and the
/// renderer ([ADR-0008](../../../docs/adr/0008-webkitgtk-relocation-strategy.md)
/// shows the tree), so a direct-child test would find nothing precisely when
/// the thing under measurement started working.
/// Identifies the renderer from `/proc/<pid>/cmdline`'s first field.
///
/// ⚠ NOT from `/proc/<pid>/comm`, and this is the whole reason this is a named
/// function with a test. `comm` is capped at **15 characters** by the kernel
/// (`TASK_COMM_LEN` is 16 including the NUL), and `WebKitWebProcess` is 16 — so
/// it reads back as `WebKitWebProces` and an equality test against the real name
/// can never match. Measured: every `WebKitWebProcess` on this machine reports
/// `comm=WebKitWebProces`, length 15.
///
/// The first draft did exactly that and found nothing on all nine images. The
/// report refused to call that "not isolated" and failed the run instead, which
/// is the only reason it was a five-minute diagnosis rather than a wrong fact
/// recorded nine times.
fn is_web_process(cmdline0: &str) -> bool {
    cmdline0
        .rsplit('/')
        .next()
        .is_some_and(|base| base == "WebKitWebProcess")
}

fn find_web_process(me: u32) -> Option<u32> {
    let entries = std::fs::read_dir("/proc").ok()?;
    for e in entries.flatten() {
        let Ok(pid) = e.file_name().to_string_lossy().parse::<u32>() else {
            continue;
        };
        let cmdline = std::fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
        let first = cmdline.split(|b| *b == 0).next().unwrap_or_default();
        if !is_web_process(&String::from_utf8_lossy(first)) {
            continue;
        }
        let mut cur = pid;
        for _ in 0..8 {
            match parent_pid(cur) {
                Some(p) if p == me => return Some(pid),
                Some(p) if p > 1 => cur = p,
                _ => break,
            }
        }
    }
    None
}

/// The paths WebKitGTK has COMPILED IN. `PATH` is irrelevant to how it execs.
const BWRAP_PATH: &str = "/usr/bin/bwrap";
const XDG_DBUS_PROXY_PATH: &str = "/usr/bin/xdg-dbus-proxy";

/// How long the capability probe may take before it is abandoned.
///
/// `bwrap ... /bin/true` returns in milliseconds; this only exists so a wedged
/// probe reports `unknown` instead of eating the self-test's 45 s watchdog and
/// presenting as "the app never started", which is a diagnosis this harness has
/// already been sent down once.
const BWRAP_PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// Whether `bwrap` can actually create the namespaces WebKit's sandbox needs.
///
/// Returns `(capability, detail)`.
///
/// The invocation is deliberately the smallest one that can still tell the two
/// answers apart, and it was **verified in both directions before being trusted**
/// — the first draft was `--unshare-user --unshare-net true`, which fails on a
/// perfectly capable host with `execvp true: No such file or directory`, because
/// the new namespace has no filesystem bound and `true` is not there to exec. It
/// returned 1 on a permitted host, a denied container and a privileged container
/// alike: a probe that cannot distinguish anything, reporting confidently.
///
/// With `--dev-bind / /` the exec is reliable, so a remaining failure is about
/// namespaces. Measured: host **0**, default Docker **1**, privileged Docker **0**.
fn bwrap_capability() -> (String, String) {
    bwrap_capability_at(std::path::Path::new(BWRAP_PATH))
}

/// Split from [`bwrap_capability`] so all four outcomes are reachable from a
/// test, for the same reason `store_health_at` and `keyring_health_from` are
/// split: this gates a matrix assertion on nine images, and a state that has
/// only ever been observed one way is not evidence that the others can occur.
/// `/bin/false` reaches `denied` and `/bin/true` reaches `usable` without
/// needing a kernel that will or will not permit anything.
fn bwrap_capability_at(bwrap: &std::path::Path) -> (String, String) {
    if !bwrap.exists() {
        return ("absent".into(), String::new());
    }

    let child = std::process::Command::new(bwrap)
        .args([
            "--unshare-user",
            "--unshare-net",
            "--dev-bind",
            "/",
            "/",
            "/bin/true",
        ])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn();

    let mut child = match child {
        Ok(c) => c,
        Err(e) => {
            return (
                "unknown".into(),
                format!("could not run {}: {e}", bwrap.display()),
            )
        }
    };

    let deadline = std::time::Instant::now() + BWRAP_PROBE_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if status.success() {
                    return ("usable".into(), String::new());
                }
                // The stderr is carried into the report rather than matched on.
                // "denied" is the conclusion; WHY it was denied is bwrap's
                // wording, it differs between versions, and a check that keyed
                // on the string would be pinning a message rather than a
                // behaviour.
                let mut why = String::new();
                if let Some(mut e) = child.stderr.take() {
                    use std::io::Read;
                    let _ = e.read_to_string(&mut why);
                }
                return ("denied".into(), why.trim().to_string());
            }
            Ok(None) if std::time::Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return (
                    "unknown".into(),
                    format!("bwrap probe did not finish within {BWRAP_PROBE_TIMEOUT:?}"),
                );
            }
            Ok(None) => std::thread::sleep(std::time::Duration::from_millis(20)),
            Err(e) => return ("unknown".into(), format!("waiting on bwrap failed: {e}")),
        }
    }
}

fn sandbox_health() -> SandboxHealth {
    // The paths WebKitGTK has compiled in, not whatever `PATH` resolves to —
    // `PATH` is irrelevant to how the helpers are actually exec'd.
    let bwrap = std::path::Path::new(BWRAP_PATH).exists();
    let xdg_dbus_proxy = std::path::Path::new(XDG_DBUS_PROXY_PATH).exists();
    let (sandbox_capability, cap_detail) = bwrap_capability();

    let me = std::process::id();
    let Some(web) = find_web_process(me) else {
        return SandboxHealth {
            ok: false,
            bwrap,
            xdg_dbus_proxy,
            web_process_found: false,
            isolated_namespaces: vec![],
            shared_namespaces: vec![],
            renderer_isolated: false,
            sandbox_capability,
            detail: "no WebKitWebProcess descended from this process — the renderer's \
                     containment could not be measured, which is NOT the same as it being \
                     absent"
                .into(),
        };
    };

    let (mut isolated, mut shared) = (vec![], vec![]);
    let mut unreadable = vec![];
    for ns in NAMESPACES {
        let ours = std::fs::read_link(format!("/proc/self/ns/{ns}")).ok();
        let theirs = std::fs::read_link(format!("/proc/{web}/ns/{ns}")).ok();
        match (ours, theirs) {
            (Some(a), Some(b)) if a == b => shared.push(ns.to_string()),
            (Some(_), Some(_)) => isolated.push(ns.to_string()),
            // Unreadable is neither shared nor isolated, and must not be counted
            // as either — silently treating it as "isolated" would manufacture
            // the exact good news this report exists to avoid inventing.
            _ => unreadable.push(ns.to_string()),
        }
    }

    // `pid` and `net` alone are a rearrangement, not containment: a renderer
    // that still shares the mount and user namespaces can reach the filesystem
    // and the session as us.
    let renderer_isolated = isolated.iter().any(|n| n == "user" || n == "mnt");

    // The capability reason rides along with whatever else `detail` says. A
    // `denied` with no explanation is the report being as unhelpful as the
    // file-existence check it replaces.
    let cap_note = if cap_detail.is_empty() {
        String::new()
    } else {
        format!("; bwrap: {}", cap_detail.lines().next().unwrap_or_default())
    };

    let detail = if !unreadable.is_empty() {
        format!(
            "could not read namespaces: {}{cap_note}",
            unreadable.join(", ")
        )
    } else if renderer_isolated {
        format!(
            "renderer contained; unshared: {}{cap_note}",
            isolated.join(", ")
        )
    } else {
        "renderer shares this process's namespaces — expected until ADR-0008 replaces the \
         relative helper-path relocation, which is what makes the sandbox impossible to \
         enable (spike Finding 3)"
            .into()
    };

    SandboxHealth {
        ok: unreadable.is_empty(),
        bwrap,
        xdg_dbus_proxy,
        web_process_found: true,
        isolated_namespaces: isolated,
        shared_namespaces: shared,
        renderer_isolated,
        sandbox_capability,
        detail,
    }
}

#[tauri::command]
fn report_selftest(app: tauri::AppHandle, report: SelfTestReport) {
    REPORTED.store(true, Ordering::SeqCst);

    let required_failed = report
        .checks
        .iter()
        .filter(|c| c.required && !c.passed)
        .count();
    let optional_failed = report
        .checks
        .iter()
        .filter(|c| !c.required && !c.passed)
        .count();

    let host = host_info();

    // The no-chdir invariant is a REQUIRED condition, not a note in the output.
    // Finding 3's relocation depends on it, and a violation is silent until the
    // webview needs a helper process — so it fails the run here instead.
    if !host.cwd_unchanged {
        eprintln!(
            "REQUIRED: working directory moved since startup (was {:?}).\n\
             WebKitGTK's helper path is relocated to a RELATIVE path and AppRun \
             chdirs into the AppDir so it resolves; a chdir() breaks the webview \
             the next time a helper is spawned. See docs/spike/README.md Finding 3.",
            host.startup_cwd
        );
    }

    let relocation = relocation_health();
    if !relocation.ok {
        eprintln!(
            "REQUIRED: the app could not tell whether the WebKit closure was relocated — {}. \
             ADR-0008's degradation path is 'run unsandboxed and say so'; not knowing which \
             state it is in means it cannot say either.",
            relocation.reason
        );
    }

    let store = store_health();
    if !store.ok {
        eprintln!(
            "REQUIRED: the store did not come up cleanly at {} — {}",
            store.path, store.detail
        );
    }

    // The locale the webview actually resolved is what the stamp must record —
    // 06 §3 rule 2. Taking it from the report rather than deriving one here is
    // the whole point: ICU's `uloc_getDefault` reads the POSIX environment
    // while WebKitGTK feeds JSC from GLib's language list, and a Rust-derived
    // locale would key the fixture under an ordering the UI does not display.
    let ingest = ingest_health(&report.collation.effective);
    if !ingest.ok {
        eprintln!(
            "REQUIRED: a message could not be stored with an ordering the UI agrees with — {}{}. \
             This is the first check in this binary that links ICU, so a failure here is as \
             likely to be the bundled libicu not resolving through the AppDir rpath as it is \
             to be the schema.",
            ingest.violations, ingest.detail
        );
    }

    let keyring = keyring_health();
    if !keyring.ok {
        eprintln!(
            "REQUIRED: could not determine whether this session has a keyring — {}. \
             Absence of a Secret Service is fine and expected (11 §2.1); being unable \
             to tell is not, because the app then cannot say where a credential would \
             be stored.",
            keyring.detail
        );
    }

    let sandbox = sandbox_health();
    if !sandbox.ok {
        eprintln!(
            "REQUIRED: could not measure the renderer's containment — {}. \
             The renderer NOT being contained is expected today (ADR-0008); being unable \
             to tell is not, because a report that says 'not isolated' when it never \
             looked reads identically to the real answer and would survive the sandbox \
             being turned on.",
            sandbox.detail
        );
    }

    let verdict = Verdict {
        ok: required_failed == 0
            && host.cwd_unchanged
            && store.ok
            && relocation.ok
            && ingest.ok
            && keyring.ok
            && sandbox.ok,
        required_failed,
        optional_failed,
        host,
        store,
        relocation,
        ingest,
        keyring,
        sandbox,
        report,
    };

    // stdout is the machine-readable channel the matrix runner parses.
    println!(
        "{}",
        serde_json::to_string_pretty(&verdict)
            .unwrap_or_else(|e| format!("{{\"ok\":false,\"error\":\"{e}\"}}"))
    );

    if *SELFTEST.get().unwrap_or(&false) {
        if !verdict.ok {
            app.exit(1);
            return;
        }
        // Hold the exit if a second window was asked for and has not rendered.
        // A watchdog rather than an indefinite wait: a compose window that never
        // loads must FAIL the run, not hang it.
        if COMPOSE_EXPECTED.load(Ordering::SeqCst) && !COMPOSE_READY.load(Ordering::SeqCst) {
            let handle = app.clone();
            std::thread::spawn(move || {
                for _ in 0..(COMPOSE_TIMEOUT_SECS * 10) {
                    if COMPOSE_READY.load(Ordering::SeqCst) {
                        handle.exit(0);
                        return;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
                eprintln!(
                    "COMPOSE WINDOW TIMEOUT after {COMPOSE_TIMEOUT_SECS}s — the second \
                     webview never reported. A second WebKitGTK webview spawns its own \
                     helper processes through the relocated libexec path (spike Finding 3)."
                );
                std::process::exit(2);
            });
            return;
        }
        app.exit(0);
    }
}

/// The store handles the app holds for the life of the process.
///
/// ⚠ A [`lm_store::Reader`], not a `Store`. A `rusqlite::Connection` is `Send`
/// and **not `Sync`**, so a `Store` cannot be shared across Tauri's command
/// threads at all; the pool exists precisely because the answer to that is
/// owned connections on their own threads and a cloneable handle in front.
struct StoreHandles {
    reader: lm_store::Reader,
    /// 06 §1's blob directory, beside the store. Held here so the protocol
    /// handlers and the IPC command open it once rather than per request.
    blobs: lm_blob::Blobs,
    /// The writer handle, for the one thing the reading pane writes: 10 §4's
    /// per-sender remote-content consent.
    writer: lm_store::Writer,
    /// ⚠ The body the `lmmail-body:` frame is currently allowed to fetch. See
    /// [`body::Current`] for why there is exactly one.
    current: body::Current,
    /// ⚠ Held, not merely created. Dropping the pool joins its threads and
    /// dropping the writer task stops it — so binding these to `_` at the call
    /// site would shut the store down at the end of `setup()`, and every later
    /// read would fail with a closed channel.
    _pool: lm_store::ReaderPool,
    _writer: lm_store::WriterTask,
}

/// Open the store and split it into the pool the app runs on.
///
/// ⚠ Returns `None` rather than panicking. A store that will not open is
/// already reported by the `store` health gate the matrix asserts on; taking
/// the window down as well would replace a diagnosable verdict with a process
/// that never draws anything.
fn store_handles() -> Option<StoreHandles> {
    let store = match lm_store::Store::open(store_path()) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("store: {e}");
            return None;
        }
    };
    let _ = calendar::ensure_default_calendars(store.conn());
    let _ = contacts::ensure_default_address_book(store.conn());
    // 02 §4's numbers: eight readers, bounded queues.
    let (writer, pool) = match store.split(lm_store::PoolConfig::default()) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("store split: {e}");
            return None;
        }
    };
    // ⚠ Beside store.db, per 06 §1's layout — derived from the store path so
    // the two cannot be pointed at different directories.
    let blobs = match lm_blob::Blobs::open(
        store_path()
            .parent()
            .unwrap_or_else(|| std::path::Path::new("."))
            .join("blobs"),
    ) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("blob store: {e}");
            return None;
        }
    };
    Some(StoreHandles {
        reader: pool.handle(),
        blobs,
        writer: writer.handle(),
        current: body::Current::default(),
        _pool: pool,
        _writer: writer,
    })
}

/// Every mailbox, for the sidebar — 03 §4.
#[tauri::command]
async fn list_mailboxes(
    state: tauri::State<'_, StoreHandles>,
) -> Result<Vec<list::MailboxRow>, String> {
    let token = tokio_util::sync::CancellationToken::new();
    state
        .reader
        .read(&token, move |conn| {
            list::mailboxes(conn).map_err(lm_store::StoreError::from)
        })
        .await
        .map_err(|e| e.to_string())
}

/// One page of the message list — 03 §5.
///
/// ⚠⚠ `async fn`, and it calls `read`, NOT `read_blocking`. HANDOFF has named
/// this exact hazard since session 4: `read_blocking` inside a runtime panics,
/// and a `#[tauri::command]` runs on tokio. The store's own tests assert that
/// panic HAPPENS rather than papering over it, which only means anything now
/// that there is a real call site to get wrong.
#[tauri::command]
async fn list_messages(
    state: tauri::State<'_, StoreHandles>,
    mailbox_id: i64,
    sort: list::Sort,
    offset: i64,
    limit: i64,
) -> Result<list::ListPage, String> {
    // ⚠ A fresh token per call. 02 §4's child-token tree — "closing a mailbox
    // cancels its outstanding fetches" — needs a per-mailbox parent to hang
    // these off, and that arrives with the scheduler. Written this way so the
    // seam is visible rather than absent.
    let token = tokio_util::sync::CancellationToken::new();
    state
        .reader
        .read(&token, move |conn| {
            list::page(conn, mailbox_id, sort, offset, limit).map_err(lm_store::StoreError::from)
        })
        .await
        .map_err(|e| e.to_string())
}

/// 04 §6 / 03 §9's search.
///
/// ⚠⚠ **`used_index` IS PART OF THE ANSWER, NOT DIAGNOSTICS.** Migration 0005
/// emptied `messages_fts`, so on any store older than 2026-08-21 a full-text
/// query returns nothing for existing mail. That is indistinguishable from
/// "nothing matched" in the rows alone, and 03 §5 is explicit that an empty
/// mailbox and a search that matched nothing are different situations — this
/// is a third one, and the UI can only say so if it is told.
///
/// ⚠ `async` + `read`, for the reason `list_messages` gives: a
/// `#[tauri::command]` runs on tokio, and `read_blocking` inside a runtime
/// panics in the packaged app.
/// One page of a mailbox COLLAPSED TO THREADS — 03 §5's default view.
///
/// ⚠⚠ A SEPARATE COMMAND rather than a `grouped: bool` on `list_messages`, and
/// the reason is the IPC boundary rather than taste: adding a required argument
/// to an existing command breaks every caller that does not pass it, and Tauri
/// reports that as a deserialisation failure at the moment the list is drawn.
/// Two commands returning the same `ListPage` cost one branch in the caller and
/// nothing else.
///
/// ⚠ Served by migration 0010's `mailbox_threads`. Before that table existed
/// this was a window function costing 344–359 ms a page, which is why the UI
/// could not use it — see `list::thread_page`.
#[tauri::command]
async fn list_threads(
    state: tauri::State<'_, StoreHandles>,
    mailbox_id: i64,
    sort: list::Sort,
    offset: i64,
    limit: i64,
) -> Result<list::ListPage, String> {
    let token = tokio_util::sync::CancellationToken::new();
    state
        .reader
        .read(&token, move |conn| {
            list::thread_page(conn, mailbox_id, sort, offset, limit)
                .map_err(lm_store::StoreError::from)
        })
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn search_messages(
    state: tauri::State<'_, StoreHandles>,
    query: String,
    offset: i64,
    limit: i64,
) -> Result<search::SearchPage, String> {
    let token = tokio_util::sync::CancellationToken::new();
    state
        .reader
        .read(&token, move |conn| {
            search::page(conn, &query, limit, offset)
                .map(search::SearchPage::from)
                .map_err(lm_store::StoreError::from)
        })
        .await
        .map_err(|e| e.to_string())
}

/// 03 §9 point 2's grouped suggestions.
///
/// ⚠ `now` is taken HERE and passed down, not read inside `suggest`: the Dates
/// group offers `date:today`, and a function that reads the clock inline cannot
/// be tested without waiting for tomorrow. Same argument `lm_search::compile`
/// makes, and the same shape `Housekeeping` and `sync_once` use.
///
/// ⚠ `async` + `read`, for the reason `list_messages` gives: a
/// `#[tauri::command]` runs on tokio, and `read_blocking` inside a runtime
/// panics in the packaged app.
#[tauri::command]
async fn search_suggestions(
    state: tauri::State<'_, StoreHandles>,
    prefix: String,
) -> Result<Vec<suggest::SearchSuggestionGroup>, String> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let token = tokio_util::sync::CancellationToken::new();
    state
        .reader
        .read(&token, move |conn| {
            suggest::suggest(conn, &prefix, now).map_err(lm_store::StoreError::from)
        })
        .await
        .map_err(|e| e.to_string())
}

/// 03 §9 point 5's smart mailboxes.
///
/// ⚠ `list` is a READ and `save`/`remove` are WRITES, so they take different
/// handles — the reader pool and the writer. Routing a write through the reader
/// is the mistake that shows up as "database is locked" under concurrency and
/// never in a test.
#[tauri::command]
async fn smart_mailboxes(
    state: tauri::State<'_, StoreHandles>,
) -> Result<Vec<smart::SmartMailbox>, String> {
    let token = tokio_util::sync::CancellationToken::new();
    state
        .reader
        .read(&token, move |conn| {
            smart::list(conn).map_err(lm_store::StoreError::from)
        })
        .await
        .map_err(|e| e.to_string())
}

/// Compose a message and put it on the queue — 04 §7's `compose → validate →
/// enqueue`.
///
/// ⚠⚠ THE MESSAGE IS BUILT HERE, NOT IN THE WEBVIEW. See `compose.rs`: a
/// template string in TypeScript is how a Subject carrying CRLF becomes a `Bcc:`
/// the user never addressed. Every header value goes through
/// `lm_mime::encode_word`.
///
/// ⚠ Returns as soon as the row is durable. The dispatcher sends it, so a slow
/// server does not block the compose window and a closed app does not lose the
/// message.
#[tauri::command]
async fn prepare_compose(
    state: tauri::State<'_, StoreHandles>,
    message_id: i64,
    mode: String,
) -> Result<Option<compose::ComposeSeed>, String> {
    let parsed_mode =
        compose::ReplyMode::parse(&mode).ok_or_else(|| format!("unknown compose mode: {mode}"))?;
    let blobs = state.blobs.clone();
    let token = tokio_util::sync::CancellationToken::new();
    state
        .reader
        .read(&token, move |conn| {
            compose::draft_from_message(conn, &blobs, message_id, parsed_mode)
        })
        .await
        .map_err(|e| e.to_string())
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct ComposeAttachmentInput {
    filename: String,
    mime_type: String,
    data_base64: String,
}

const OUTBOX_CHANGED_EVENT: &str = "outbox:changed";

#[tauri::command]
#[allow(clippy::too_many_arguments)]
async fn compose_and_queue(
    app: tauri::AppHandle,
    state: tauri::State<'_, StoreHandles>,
    account_id: i64,
    from: String,
    to: Vec<String>,
    cc: Option<Vec<String>>,
    bcc: Option<Vec<String>>,
    subject: String,
    body: String,
    html_body: Option<String>,
    attachments: Option<Vec<ComposeAttachmentInput>>,
    in_reply_to: Option<String>,
    references: Option<Vec<String>>,
    hold_secs: Option<u32>,
    send_at: Option<i64>,
    reply_to: Option<String>,
    priority: Option<String>,
) -> Result<i64, String> {
    let clean = |list: Vec<String>| -> Vec<String> {
        list.into_iter()
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty())
            .collect()
    };
    // ⚠ Refused here rather than at dispatch: a message with no recipient
    // cannot become sendable by waiting, and failing at the queue means the
    // compose window can say so while the user is still looking at it.
    let to = clean(to);
    let cc = clean(cc.unwrap_or_default());
    let bcc = clean(bcc.unwrap_or_default());
    let env = compose::build_envelope(&from, &to, &cc, &bcc);
    if env.to.is_empty() {
        return Err("add at least one recipient".into());
    }
    if env.from.is_empty() {
        return Err("this account has no address to send from".into());
    }

    let mut decoded_attachments = Vec::new();
    let mut total_attach_bytes = 0usize;
    for att in attachments.unwrap_or_default() {
        let bytes = compose::decode_base64(&att.data_base64)?;
        total_attach_bytes = total_attach_bytes.saturating_add(bytes.len());
        if total_attach_bytes > compose::MAX_ATTACHMENTS_BYTES {
            return Err("attachments exceed the 25 MB limit".into());
        }
        decoded_attachments.push(compose::Attachment {
            filename: att.filename,
            mime_type: att.mime_type,
            bytes,
        });
    }

    let now = unix_now();
    // ⚠ Content-derived, so the Message-ID of a double-clicked Send is the same
    // one — which is what makes the idempotency key below coalesce rather than
    // send twice with two different ids.
    let nonce = lm_blob::hash(body.as_bytes());
    let prev_recipients: Vec<String> = to
        .iter()
        .chain(cc.iter())
        .chain(bcc.iter())
        .cloned()
        .collect();
    let effective_date = send_at.filter(|&ts| ts > now).unwrap_or(now);
    let message = compose::build_full_message(
        &compose::ComposeDraft {
            from: env.from.clone(),
            to,
            cc,
            subject,
            body,
            html_body,
            attachments: decoded_attachments,
            in_reply_to,
            references: references.unwrap_or_default(),
            reply_to,
            priority,
        },
        effective_date,
        &nonce[..16],
    );
    let hold = hold_secs.unwrap_or(0);
    let id = state
        .writer
        .write(move |conn| {
            match submit::enqueue_submission_scheduled(
                conn, account_id, &env, &message, None, now, send_at, hold,
            ) {
                Ok(o) => {
                    let _ = contacts::record_previous_recipients(conn, &prev_recipients, now);
                    Ok(Ok(o.id))
                }
                Err(e) => Ok(Err(e.to_string())),
            }
        })
        .await
        .map_err(|e| e.to_string())??;

    // ⚠ After the row is durable, never before.
    submit::wake();
    let _ = tauri::Emitter::emit(&app, OUTBOX_CHANGED_EVENT, ());
    Ok(id)
}

#[tauri::command]
async fn cancel_submission(
    app: tauri::AppHandle,
    state: tauri::State<'_, StoreHandles>,
    op_id: i64,
    save_as_draft: Option<bool>,
) -> Result<bool, String> {
    let to_draft = save_as_draft.unwrap_or(false);
    let now = unix_now();
    let ok = state
        .writer
        .write(move |conn| {
            if to_draft {
                submit::cancel_submission_to_draft(conn, op_id, now)
            } else {
                submit::cancel_submission(conn, op_id)
            }
        })
        .await
        .map_err(|e| e.to_string())?;
    if ok {
        let _ = tauri::Emitter::emit(&app, OUTBOX_CHANGED_EVENT, ());
    }
    Ok(ok)
}

#[tauri::command]
async fn send_submission_now(
    app: tauri::AppHandle,
    state: tauri::State<'_, StoreHandles>,
    op_id: i64,
) -> Result<bool, String> {
    let ok = state
        .writer
        .write(move |conn| submit::send_submission_now(conn, op_id))
        .await
        .map_err(|e| e.to_string())?;
    if ok {
        submit::wake();
        let _ = tauri::Emitter::emit(&app, OUTBOX_CHANGED_EVENT, ());
    }
    Ok(ok)
}

#[tauri::command]
async fn reschedule_submission(
    app: tauri::AppHandle,
    state: tauri::State<'_, StoreHandles>,
    op_id: i64,
    send_at: i64,
) -> Result<bool, String> {
    let now = unix_now();
    let ok = state
        .writer
        .write(move |conn| submit::reschedule_submission(conn, op_id, send_at, now))
        .await
        .map_err(|e| e.to_string())?;
    if ok {
        submit::wake();
        let _ = tauri::Emitter::emit(&app, OUTBOX_CHANGED_EVENT, ());
    }
    Ok(ok)
}

#[allow(clippy::too_many_arguments)]
#[tauri::command]
async fn save_draft(
    state: tauri::State<'_, StoreHandles>,
    draft_id: Option<i64>,
    account_id: i64,
    from: String,
    to: Vec<String>,
    cc: Vec<String>,
    bcc: Vec<String>,
    subject: String,
    body_plain: String,
    body_html: Option<String>,
    rich_text: bool,
    in_reply_to: Option<String>,
    references: Vec<String>,
    sync_remote: bool,
) -> Result<i64, String> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);

    let (saved_id, notify_mb) = state
        .writer
        .write(move |conn| {
            use rusqlite::OptionalExtension;
            let exists: Option<i64> = conn
                .query_row("SELECT id FROM accounts WHERE id = ?1", [account_id], |r| {
                    r.get(0)
                })
                .optional()?;
            if exists.is_none() {
                return Ok(Err::<(i64, Option<i64>), String>(format!(
                    "account {account_id} does not exist"
                )));
            }

            let rec = lm_store::drafts::NewOrUpdateDraft {
                id: draft_id,
                account_id,
                to_addrs: serde_json::to_string(&to).unwrap_or_else(|_| "[]".into()),
                cc_addrs: serde_json::to_string(&cc).unwrap_or_else(|_| "[]".into()),
                bcc_addrs: serde_json::to_string(&bcc).unwrap_or_else(|_| "[]".into()),
                subject: subject.clone(),
                body_plain: body_plain.clone(),
                body_html: body_html.clone(),
                rich_text,
                in_reply_to: in_reply_to.clone(),
                references_hdr: serde_json::to_string(&references).unwrap_or_else(|_| "[]".into()),
            };
            let _ = &bcc;
            let id = lm_store::drafts::upsert(conn, &rec, now)?;
            let mut mb_to_notify = None;
            if sync_remote {
                let draft = compose::ComposeDraft {
                    from,
                    to,
                    cc,
                    subject,
                    body: body_plain,
                    html_body: if rich_text { body_html } else { None },
                    in_reply_to,
                    references,
                    attachments: Vec::new(),
                    reply_to: None,
                    priority: None,
                };
                if let Some((_, mb_id)) =
                    compose::enqueue_draft_remote_sync(conn, id, account_id, &draft, now)?
                {
                    mb_to_notify = Some(mb_id);
                }
            }
            Ok(Ok((id, mb_to_notify)))
        })
        .await
        .map_err(|e| e.to_string())??;

    if let Some(mb_id) = notify_mb {
        sync_engine::notify_outbound(account_id, mb_id);
    }
    Ok(saved_id)
}

#[tauri::command]
async fn delete_draft(
    state: tauri::State<'_, StoreHandles>,
    draft_id: i64,
) -> Result<bool, String> {
    state
        .writer
        .write(move |conn| lm_store::drafts::delete(conn, draft_id))
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn list_drafts(
    state: tauri::State<'_, StoreHandles>,
) -> Result<Vec<compose::SavedDraft>, String> {
    let token = tokio_util::sync::CancellationToken::new();
    let rows = state
        .reader
        .read(&token, move |conn| lm_store::drafts::list(conn, 20))
        .await
        .map_err(|e| e.to_string())?;
    Ok(rows
        .into_iter()
        .map(compose::SavedDraft::from_record)
        .collect())
}

#[tauri::command]
async fn save_attachment(
    state: tauri::State<'_, StoreHandles>,
    message_id: i64,
    part_id: i64,
) -> Result<body::SavedAttachment, String> {
    let token = tokio_util::sync::CancellationToken::new();
    let blobs = state.blobs.clone();
    let dir = body::default_downloads_dir();
    state
        .reader
        .read(&token, move |conn| {
            Ok(body::save_attachment_to_dir(
                conn, &blobs, message_id, part_id, &dir,
            ))
        })
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn open_attachment(
    state: tauri::State<'_, StoreHandles>,
    message_id: i64,
    part_id: i64,
) -> Result<body::SavedAttachment, String> {
    let token = tokio_util::sync::CancellationToken::new();
    let blobs = state.blobs.clone();
    let dir = body::attachment_cache_dir(message_id);
    let saved = state
        .reader
        .read(&token, move |conn| {
            Ok(body::save_attachment_to_dir(
                conn, &blobs, message_id, part_id, &dir,
            ))
        })
        .await
        .map_err(|e| e.to_string())??;
    body::open_attachment_file(std::path::Path::new(&saved.path))?;
    Ok(saved)
}

/// Mark a message read — 04 §8's `SetFlags`, from the reading pane.
///
/// ⚠⚠ THE LOCAL BIT AND THE QUEUE ROW, in that order. The list re-renders from
/// the local flag, so queueing alone would leave the message looking unread on
/// a client that is meant to work offline.
///
/// ⚠ `mailbox_id` is the one being VIEWED. A message can be in several and the
/// UID differs per mailbox, so marking read in one must not send a UID that
/// belongs to another.
#[tauri::command]
async fn mark_message_read(
    state: tauri::State<'_, StoreHandles>,
    message_id: i64,
    mailbox_id: i64,
) -> Result<(), String> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let queued = state
        .writer
        .write(move |conn| imap_ops::mark_read(conn, message_id, mailbox_id, now))
        .await
        // ⚠⚠ LOUD, because the CALLER deliberately ignores this. `App.tsx`
        // fires this and drops the result so a failure cannot stop the message
        // being displayed — which means stderr is the only place a failure can
        // ever be seen. A silent one cost a rig run to diagnose.
        .inspect_err(|e| eprintln!("lm-mail: mark_message_read({message_id}) failed: {e}"))
        .map_err(|e| e.to_string())?;

    // ⚠ Only when something was actually queued. `None` means the message was
    // already read, or has no UID — neither is work for the engine.
    if let Some((_, account_id)) = queued {
        sync_engine::notify_outbound(account_id, mailbox_id);
    }
    Ok(())
}

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

async fn run_message_batch<F>(
    state: &tauri::State<'_, StoreHandles>,
    message_ids: Vec<i64>,
    per_message: F,
) -> Result<usize, String>
where
    F: Fn(&rusqlite::Connection, i64, i64) -> Result<imap_ops::ActionOutcome, String>
        + Send
        + 'static,
{
    let now = unix_now();
    let (changed, notify) = state
        .writer
        .write(move |conn| {
            let mut changed = 0usize;
            let mut targets = std::collections::HashSet::new();
            for id in message_ids {
                match per_message(conn, id, now) {
                    Ok(imap_ops::ActionOutcome::Queued {
                        account_id,
                        mailbox_id,
                        ..
                    }) => {
                        changed += 1;
                        targets.insert((account_id, mailbox_id));
                    }
                    Ok(imap_ops::ActionOutcome::LocalOnly) => changed += 1,
                    Ok(imap_ops::ActionOutcome::NoOp) => {}
                    Err(e) => return Ok(Err(e)),
                }
            }
            Ok(Ok((changed, targets.into_iter().collect::<Vec<_>>())))
        })
        .await
        .map_err(|e| e.to_string())??;
    for (account_id, mb) in notify {
        sync_engine::notify_outbound(account_id, mb);
    }
    Ok(changed)
}

#[tauri::command]
async fn set_messages_flags(
    state: tauri::State<'_, StoreHandles>,
    message_ids: Vec<i64>,
    mailbox_id: Option<i64>,
    seen: Option<bool>,
    flagged: Option<bool>,
) -> Result<usize, String> {
    run_message_batch(&state, message_ids, move |conn, id, now| {
        imap_ops::set_message_flags(conn, id, mailbox_id, seen, flagged, now)
            .map_err(|e| e.to_string())
    })
    .await
}

#[tauri::command]
async fn archive_messages(
    state: tauri::State<'_, StoreHandles>,
    message_ids: Vec<i64>,
    mailbox_id: Option<i64>,
) -> Result<usize, String> {
    run_message_batch(&state, message_ids, move |conn, id, now| {
        imap_ops::archive_message(conn, id, mailbox_id, now).map_err(|e| e.to_string())
    })
    .await
}

#[tauri::command]
async fn delete_messages(
    state: tauri::State<'_, StoreHandles>,
    message_ids: Vec<i64>,
    mailbox_id: Option<i64>,
) -> Result<usize, String> {
    run_message_batch(&state, message_ids, move |conn, id, now| {
        imap_ops::delete_message(conn, id, mailbox_id, now).map_err(|e| e.to_string())
    })
    .await
}

#[tauri::command]
async fn move_messages(
    state: tauri::State<'_, StoreHandles>,
    message_ids: Vec<i64>,
    mailbox_id: Option<i64>,
    dest_mailbox_id: i64,
) -> Result<usize, String> {
    run_message_batch(&state, message_ids, move |conn, id, now| {
        imap_ops::move_message_to(conn, id, mailbox_id, dest_mailbox_id, now)
            .map_err(|e| e.to_string())
    })
    .await
}

#[tauri::command]
async fn create_mailbox(
    state: tauri::State<'_, StoreHandles>,
    account_id: i64,
    name: String,
) -> Result<i64, String> {
    let trimmed = name.trim().to_string();
    if trimmed.is_empty() {
        return Err("folder name is required".into());
    }
    if trimmed.chars().count() > 100 {
        return Err("folder name is too long".into());
    }
    let now = unix_now();
    let (mb_id, wake_imap) = state
        .writer
        .write(move |conn| {
            let kind: Option<String> = conn
                .query_row(
                    "SELECT kind FROM accounts WHERE id = ?1",
                    [account_id],
                    |r| r.get(0),
                )
                .ok();
            let Some(kind) = kind else {
                return Ok(Err("account not found".to_string()));
            };
            let exists: i64 = conn
                .query_row(
                    "SELECT count(*) FROM mailboxes WHERE account_id = ?1 AND lower(name) = lower(?2)",
                    rusqlite::params![account_id, trimmed],
                    |r| r.get(0),
                )
                .unwrap_or(0);
            if exists > 0 {
                return Ok(Err(format!("folder \"{trimmed}\" already exists")));
            }
            if let Err(e) = conn.execute(
                "INSERT INTO mailboxes (account_id, name, path) VALUES (?1, ?2, ?2)",
                rusqlite::params![account_id, trimmed],
            ) {
                return Ok(Err(e.to_string()));
            }
            let mb_id = conn.last_insert_rowid();
            let wake_imap = if kind == "imap" {
                let _ = lm_store::operations::enqueue(
                    conn,
                    lm_store::operations::NewOperation {
                        account_id,
                        mailbox_id: Some(mb_id),
                        kind: lm_store::operations::OpKind::CreateMailbox,
                        target: trimmed.clone(),
                        payload: Vec::new(),
                        idempotency_key: format!("create-mb:{account_id}:{trimmed}:{now}"),
                    },
                    now,
                );
                true
            } else {
                false
            };
            Ok(Ok((mb_id, wake_imap)))
        })
        .await
        .map_err(|e| e.to_string())??;
    if wake_imap {
        sync_engine::notify_outbound(account_id, mb_id);
    }
    Ok(mb_id)
}

#[tauri::command]
async fn get_signature(
    state: tauri::State<'_, StoreHandles>,
    account_id: i64,
) -> Result<Option<String>, String> {
    let token = tokio_util::sync::CancellationToken::new();
    state
        .reader
        .read(&token, move |conn| {
            compose::get_account_signature(conn, account_id)
        })
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn save_signature(
    state: tauri::State<'_, StoreHandles>,
    account_id: i64,
    signature_text: String,
) -> Result<(), String> {
    state
        .writer
        .write(move |conn| compose::set_account_signature(conn, account_id, &signature_text))
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn list_outbox(
    state: tauri::State<'_, StoreHandles>,
) -> Result<Vec<submit::OutboxEntry>, String> {
    let token = tokio_util::sync::CancellationToken::new();
    state
        .reader
        .read(&token, submit::list_outbox)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn retry_submission(
    app: tauri::AppHandle,
    state: tauri::State<'_, StoreHandles>,
    op_id: i64,
) -> Result<bool, String> {
    let ok = state
        .writer
        .write(move |conn| submit::retry_submission(conn, op_id))
        .await
        .map_err(|e| e.to_string())?;
    if ok {
        submit::wake();
        let _ = tauri::Emitter::emit(&app, OUTBOX_CHANGED_EVENT, ());
    }
    Ok(ok)
}

#[tauri::command]
async fn discard_submission(
    app: tauri::AppHandle,
    state: tauri::State<'_, StoreHandles>,
    op_id: i64,
) -> Result<bool, String> {
    let ok = state
        .writer
        .write(move |conn| submit::discard_submission(conn, op_id))
        .await
        .map_err(|e| e.to_string())?;
    if ok {
        let _ = tauri::Emitter::emit(&app, OUTBOX_CHANGED_EVENT, ());
    }
    Ok(ok)
}

#[tauri::command]
async fn list_rules(state: tauri::State<'_, StoreHandles>) -> Result<Vec<rules::Rule>, String> {
    let token = tokio_util::sync::CancellationToken::new();
    state
        .reader
        .read(&token, move |conn| Ok(rules::list_rules(conn)))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn save_rule(
    state: tauri::State<'_, StoreHandles>,
    rule: rules::RuleInput,
) -> Result<i64, String> {
    state
        .writer
        .write(move |conn| Ok(rules::save_rule(conn, &rule)))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn delete_rule(state: tauri::State<'_, StoreHandles>, rule_id: i64) -> Result<bool, String> {
    state
        .writer
        .write(move |conn| Ok(rules::delete_rule(conn, rule_id)))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn run_rules_on_messages(
    state: tauri::State<'_, StoreHandles>,
    message_ids: Vec<i64>,
    mailbox_id: i64,
) -> Result<usize, String> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let blobs = state.blobs.clone();
    let count = message_ids.len();
    let notify = state
        .writer
        .write(move |conn| {
            let mut pairs = Vec::new();
            for id in message_ids {
                match rules::apply_rules_to_message(conn, &blobs, id, mailbox_id, now) {
                    Ok(v) => pairs.extend(v),
                    Err(e) => return Ok(Err::<Vec<(i64, i64)>, String>(e)),
                }
            }
            Ok(Ok(pairs))
        })
        .await
        .map_err(|e| e.to_string())??;
    let mut seen = std::collections::HashSet::new();
    for (acc, mb) in notify {
        if seen.insert((acc, mb)) {
            sync_engine::notify_outbound(acc, mb);
        }
    }
    Ok(count)
}

#[tauri::command]
async fn mark_messages_junk(
    state: tauri::State<'_, StoreHandles>,
    message_ids: Vec<i64>,
    mailbox_id: Option<i64>,
    is_junk: bool,
) -> Result<usize, String> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let blobs = state.blobs.clone();
    let (applied, notify) = state
        .writer
        .write(move |conn| {
            let mut count = 0usize;
            let mut pairs = Vec::new();
            for id in message_ids {
                junk::train(conn, &blobs, id, is_junk)?;
                match imap_ops::mark_junk_message(conn, id, mailbox_id, is_junk, now) {
                    Ok(imap_ops::ActionOutcome::Queued {
                        account_id,
                        mailbox_id,
                        ..
                    }) => {
                        count += 1;
                        pairs.push((account_id, mailbox_id));
                    }
                    Ok(imap_ops::ActionOutcome::LocalOnly) => {
                        count += 1;
                    }
                    Ok(imap_ops::ActionOutcome::NoOp) => {}
                    Err(e) => return Ok(Err::<(usize, Vec<(i64, i64)>), String>(e.to_string())),
                }
            }
            Ok(Ok((count, pairs)))
        })
        .await
        .map_err(|e| e.to_string())??;
    let mut seen = std::collections::HashSet::new();
    for (acc, mb) in notify {
        if seen.insert((acc, mb)) {
            sync_engine::notify_outbound(acc, mb);
        }
    }
    Ok(applied)
}

#[tauri::command]
async fn list_calendars(
    state: tauri::State<'_, StoreHandles>,
) -> Result<Vec<calendar::CalendarInfo>, String> {
    let token = tokio_util::sync::CancellationToken::new();
    state
        .reader
        .read(&token, calendar::list_calendars)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn set_calendar_visible(
    state: tauri::State<'_, StoreHandles>,
    calendar_id: i64,
    visible: bool,
) -> Result<(), String> {
    state
        .writer
        .write(move |conn| Ok(calendar::set_calendar_visible(conn, calendar_id, visible)))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn list_occurrences(
    state: tauri::State<'_, StoreHandles>,
    start_utc: i64,
    end_utc: i64,
) -> Result<Vec<calendar::EventOccurrence>, String> {
    let token = tokio_util::sync::CancellationToken::new();
    state
        .reader
        .read(&token, move |conn| {
            Ok(calendar::list_occurrences(conn, start_utc, end_utc))
        })
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn save_event(
    state: tauri::State<'_, StoreHandles>,
    input: calendar::EventInput,
) -> Result<i64, String> {
    let now = unix_now();
    state
        .writer
        .write(move |conn| Ok(calendar::save_event(conn, input, now)))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn delete_event(state: tauri::State<'_, StoreHandles>, event_id: i64) -> Result<(), String> {
    state
        .writer
        .write(move |conn| Ok(calendar::delete_event(conn, event_id)))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn parse_natural_event(
    state: tauri::State<'_, StoreHandles>,
    text: String,
    tz_name: Option<String>,
) -> Result<Option<calendar::ParsedEventPreview>, String> {
    let now = unix_now();
    let token = tokio_util::sync::CancellationToken::new();
    state
        .reader
        .read(&token, move |conn| {
            Ok(calendar::parse_natural_event_preview(
                conn,
                &text,
                now,
                tz_name.as_deref(),
            ))
        })
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn message_imip(
    state: tauri::State<'_, StoreHandles>,
    message_id: i64,
) -> Result<Option<calendar::ImipInvite>, String> {
    let token = tokio_util::sync::CancellationToken::new();
    let blobs = state.blobs.clone();
    state
        .reader
        .read(&token, move |conn| {
            Ok(calendar::message_imip(conn, &blobs, message_id))
        })
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn respond_imip(
    state: tauri::State<'_, StoreHandles>,
    message_id: i64,
    partstat: String,
) -> Result<calendar::ImipRsvpResult, String> {
    let now = unix_now();
    let blobs = state.blobs.clone();
    let out = state
        .writer
        .write(move |conn| {
            Ok(calendar::respond_imip(
                conn, &blobs, message_id, &partstat, now,
            ))
        })
        .await
        .map_err(|e| e.to_string())??;
    if out.queued_op_id.is_some() {
        submit::wake();
    }
    Ok(out)
}

#[tauri::command]
async fn list_contacts(
    state: tauri::State<'_, StoreHandles>,
) -> Result<Vec<contacts::ContactInfo>, String> {
    let token = tokio_util::sync::CancellationToken::new();
    state
        .reader
        .read(&token, contacts::list_contacts)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn save_contact(
    state: tauri::State<'_, StoreHandles>,
    input: contacts::ContactInput,
) -> Result<contacts::ContactInfo, String> {
    state
        .writer
        .write(move |conn| Ok(contacts::save_contact(conn, input)))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn delete_contact(
    state: tauri::State<'_, StoreHandles>,
    contact_id: i64,
) -> Result<(), String> {
    state
        .writer
        .write(move |conn| Ok(contacts::delete_contact(conn, contact_id)))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn suggest_recipients(
    state: tauri::State<'_, StoreHandles>,
    query: String,
    thread_id: Option<i64>,
    limit: Option<usize>,
) -> Result<Vec<contacts::RecipientSuggestion>, String> {
    let now = unix_now();
    let token = tokio_util::sync::CancellationToken::new();
    state
        .reader
        .read(&token, move |conn| {
            contacts::suggest_recipients(conn, &query, thread_id, now, limit.unwrap_or(8))
        })
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn list_previous_recipients(
    state: tauri::State<'_, StoreHandles>,
) -> Result<Vec<contacts::PreviousRecipient>, String> {
    let token = tokio_util::sync::CancellationToken::new();
    state
        .reader
        .read(&token, contacts::list_previous_recipients)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn clear_previous_recipients(
    state: tauri::State<'_, StoreHandles>,
    addr: Option<String>,
) -> Result<usize, String> {
    state
        .writer
        .write(move |conn| contacts::clear_previous_recipients(conn, addr.as_deref()))
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn get_ai_settings(state: tauri::State<'_, StoreHandles>) -> Result<ai::AiSettings, String> {
    let token = tokio_util::sync::CancellationToken::new();
    state
        .reader
        .read(&token, ai::get_ai_settings)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn save_ai_settings(
    state: tauri::State<'_, StoreHandles>,
    settings: ai::AiSettings,
) -> Result<(), String> {
    state
        .writer
        .write(move |conn| Ok(ai::save_ai_settings(conn, settings)))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn list_provider_profiles(
    state: tauri::State<'_, StoreHandles>,
) -> Result<Vec<ai::ProviderProfileDto>, String> {
    let token = tokio_util::sync::CancellationToken::new();
    state
        .reader
        .read(&token, ai::list_provider_profiles)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn save_provider_profile(
    state: tauri::State<'_, StoreHandles>,
    input: ai::ProviderProfileInput,
) -> Result<i64, String> {
    state
        .writer
        .write(move |conn| Ok(ai::save_provider_profile(conn, input)))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn delete_provider_profile(
    state: tauri::State<'_, StoreHandles>,
    profile_id: i64,
) -> Result<(), String> {
    state
        .writer
        .write(move |conn| Ok(ai::delete_provider_profile(conn, profile_id)))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn get_ai_usage(state: tauri::State<'_, StoreHandles>) -> Result<ai::UsageSummary, String> {
    let now = unix_now();
    let token = tokio_util::sync::CancellationToken::new();
    state
        .reader
        .read(&token, move |conn| ai::get_usage_summary(conn, now))
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn ai_summarise_thread(
    state: tauri::State<'_, StoreHandles>,
    message_id: i64,
) -> Result<ai::ThreadSummaryResult, String> {
    let now = unix_now();
    state
        .writer
        .write(move |conn| Ok(ai::summarise_thread(conn, message_id, now)))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn ai_draft_reply(
    state: tauri::State<'_, StoreHandles>,
    message_id: i64,
    intent: String,
) -> Result<ai::DraftReplyResult, String> {
    let now = unix_now();
    state
        .writer
        .write(move |conn| Ok(ai::draft_reply(conn, message_id, &intent, now)))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn ai_extract_items(
    state: tauri::State<'_, StoreHandles>,
    message_id: i64,
) -> Result<ai::ExtractResult, String> {
    let now = unix_now();
    state
        .writer
        .write(move |conn| Ok(ai::extract_items(conn, message_id, now)))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn semantic_search_messages(
    state: tauri::State<'_, StoreHandles>,
    query: String,
    limit: Option<usize>,
) -> Result<Vec<ai::SemanticSearchHit>, String> {
    let token = tokio_util::sync::CancellationToken::new();
    state
        .reader
        .read(&token, move |conn| {
            Ok(ai::semantic_search(conn, &query, limit.unwrap_or(20)))
        })
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn list_mcp_servers(
    state: tauri::State<'_, StoreHandles>,
) -> Result<Vec<ai::McpServerDto>, String> {
    let token = tokio_util::sync::CancellationToken::new();
    state
        .reader
        .read(&token, ai::list_mcp_servers)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn save_mcp_server(
    state: tauri::State<'_, StoreHandles>,
    input: ai::McpServerInput,
) -> Result<i64, String> {
    state
        .writer
        .write(move |conn| Ok(ai::save_mcp_server(conn, input)))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn delete_mcp_server(
    state: tauri::State<'_, StoreHandles>,
    server_id: i64,
) -> Result<(), String> {
    state
        .writer
        .write(move |conn| Ok(ai::delete_mcp_server(conn, server_id)))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn list_automation_templates(
    state: tauri::State<'_, StoreHandles>,
) -> Result<Vec<automation::AutomationTemplateDto>, String> {
    let now = unix_now();
    let token = tokio_util::sync::CancellationToken::new();
    state
        .reader
        .read(&token, move |conn| {
            Ok(automation::list_automation_templates(conn, now))
        })
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn list_automations(
    state: tauri::State<'_, StoreHandles>,
) -> Result<Vec<automation::AutomationDto>, String> {
    let token = tokio_util::sync::CancellationToken::new();
    state
        .reader
        .read(&token, |conn| Ok(automation::list_automations(conn)))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn save_automation(
    state: tauri::State<'_, StoreHandles>,
    input: automation::AutomationInput,
) -> Result<i64, String> {
    let now = unix_now();
    state
        .writer
        .write(move |conn| Ok(automation::save_automation(conn, input, now)))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn delete_automation(
    state: tauri::State<'_, StoreHandles>,
    automation_id: i64,
) -> Result<(), String> {
    state
        .writer
        .write(move |conn| Ok(automation::delete_automation(conn, automation_id)))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn install_automation_template(
    state: tauri::State<'_, StoreHandles>,
    template_id: String,
) -> Result<i64, String> {
    let now = unix_now();
    state
        .writer
        .write(move |conn| {
            Ok(automation::install_automation_template(
                conn,
                &template_id,
                now,
            ))
        })
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn run_automation_now(
    state: tauri::State<'_, StoreHandles>,
    automation_id: i64,
    trigger_kind: String,
    message_ids: Vec<i64>,
    dry_run_override: Option<bool>,
) -> Result<automation::AutomationRunDto, String> {
    let now = unix_now();
    state
        .writer
        .write(move |conn| {
            Ok(automation::run_automation_now(
                conn,
                automation_id,
                &trigger_kind,
                message_ids,
                dry_run_override,
                now,
            ))
        })
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn list_automation_runs(
    state: tauri::State<'_, StoreHandles>,
    automation_id: Option<i64>,
    limit: Option<usize>,
) -> Result<Vec<automation::AutomationRunDto>, String> {
    let token = tokio_util::sync::CancellationToken::new();
    state
        .reader
        .read(&token, move |conn| {
            Ok(automation::list_automation_runs(
                conn,
                automation_id,
                limit.unwrap_or(50),
            ))
        })
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn list_pending_approvals(
    state: tauri::State<'_, StoreHandles>,
) -> Result<Vec<automation::PendingApprovalDto>, String> {
    let now = unix_now();
    state
        .writer
        .write(move |conn| Ok(automation::list_pending_approvals(conn, now)))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn decide_approval(
    state: tauri::State<'_, StoreHandles>,
    approval_id: String,
    decision: String,
) -> Result<automation::AutomationRunDto, String> {
    let now = unix_now();
    state
        .writer
        .write(move |conn| {
            Ok(automation::decide_approval(
                conn,
                &approval_id,
                &decision,
                now,
            ))
        })
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn list_audit_log(
    state: tauri::State<'_, StoreHandles>,
    run_id: Option<i64>,
    actor_filter: Option<String>,
    limit: Option<usize>,
) -> Result<Vec<automation::AuditLogEntryDto>, String> {
    let token = tokio_util::sync::CancellationToken::new();
    state
        .reader
        .read(&token, move |conn| {
            Ok(automation::list_audit_log(
                conn,
                run_id,
                actor_filter.as_deref(),
                limit.unwrap_or(200),
            ))
        })
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn export_audit_log(
    state: tauri::State<'_, StoreHandles>,
    format: String,
) -> Result<String, String> {
    let token = tokio_util::sync::CancellationToken::new();
    state
        .reader
        .read(&token, move |conn| {
            Ok(automation::export_audit_log(conn, &format))
        })
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn undo_automation_run(
    state: tauri::State<'_, StoreHandles>,
    run_id: i64,
) -> Result<automation::UndoRunReportDto, String> {
    let now = unix_now();
    state
        .writer
        .write(move |conn| Ok(automation::undo_automation_run(conn, run_id, now)))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn ai_triage_messages(
    state: tauri::State<'_, StoreHandles>,
    message_ids: Vec<i64>,
) -> Result<automation::TriageResultDto, String> {
    let now = unix_now();
    state
        .writer
        .write(move |conn| Ok(automation::triage_messages(conn, &message_ids, now)))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn ai_propose_meeting(
    state: tauri::State<'_, StoreHandles>,
    thread_id: i64,
    duration_mins: Option<i64>,
    days_ahead: Option<i64>,
) -> Result<automation::ScheduleProposalDto, String> {
    let now = unix_now();
    state
        .writer
        .write(move |conn| {
            Ok(automation::propose_meeting_times(
                conn,
                thread_id,
                duration_mins.unwrap_or(30),
                days_ahead.unwrap_or(5),
                now,
            ))
        })
        .await
        .map_err(|e| e.to_string())?
}

fn resolve_xdg_data_home() -> std::path::PathBuf {
    std::env::var_os("XDG_DATA_HOME")
        .map(std::path::PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| {
            std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".local/share"))
        })
        .unwrap_or_else(std::env::temp_dir)
}

#[tauri::command]
async fn import_mbox_path(
    state: tauri::State<'_, StoreHandles>,
    path: String,
    mailbox_name: Option<String>,
) -> Result<importer::ImportReportDto, String> {
    let now = unix_now();
    let blobs = state.blobs.clone();
    state
        .writer
        .write(move |conn| {
            Ok(importer::import_mbox_path(
                conn,
                &blobs,
                std::path::Path::new(&path),
                mailbox_name.as_deref(),
                now,
            ))
        })
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn import_thunderbird_profile(
    state: tauri::State<'_, StoreHandles>,
    profile_dir: String,
) -> Result<importer::ImportReportDto, String> {
    let now = unix_now();
    let blobs = state.blobs.clone();
    state
        .writer
        .write(move |conn| {
            Ok(importer::import_thunderbird_profile(
                conn,
                &blobs,
                std::path::Path::new(&profile_dir),
                now,
            ))
        })
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn export_contacts_vcard(state: tauri::State<'_, StoreHandles>) -> Result<String, String> {
    let token = tokio_util::sync::CancellationToken::new();
    state
        .reader
        .read(&token, |conn| Ok(importer::export_contacts_vcard(conn)))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn import_contacts_vcard(
    state: tauri::State<'_, StoreHandles>,
    vcard_text: String,
) -> Result<i64, String> {
    state
        .writer
        .write(move |conn| Ok(importer::import_contacts_vcard(conn, &vcard_text)))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn get_desktop_integration_status() -> Result<updater::DesktopIntegrationStatusDto, String> {
    let exe = std::env::current_exe().unwrap_or_else(|_| std::path::PathBuf::from("lm-mail"));
    Ok(updater::desktop_integration_status(
        &resolve_xdg_data_home(),
        &exe,
    ))
}

#[tauri::command]
async fn install_desktop_integration() -> Result<updater::DesktopIntegrationStatusDto, String> {
    let exe = std::env::current_exe().unwrap_or_else(|_| std::path::PathBuf::from("lm-mail"));
    updater::install_desktop_integration(&resolve_xdg_data_home(), &exe)
}

#[tauri::command]
async fn check_for_updates(
    state: tauri::State<'_, StoreHandles>,
) -> Result<updater::UpdateCheckResultDto, String> {
    let token = tokio_util::sync::CancellationToken::new();
    let target_dir = std::env::var("APPIMAGE").ok().and_then(|s| {
        std::path::PathBuf::from(s)
            .parent()
            .map(std::path::PathBuf::from)
    });
    let td_clone = target_dir.clone();
    let fallback = state
        .reader
        .read(&token, move |conn| {
            Ok(updater::check_for_updates(
                conn,
                env!("CARGO_PKG_VERSION"),
                None,
                td_clone.as_deref(),
            ))
        })
        .await
        .map_err(|e| e.to_string())??;
    if fallback.blocked_reason.is_some() {
        return Ok(fallback);
    }
    let live = tokio::task::spawn_blocking(move || {
        updater::check_github_latest(env!("CARGO_PKG_VERSION"), target_dir.as_deref())
    })
    .await
    .ok()
    .flatten();
    Ok(live.unwrap_or(fallback))
}

#[tauri::command]
async fn list_unified_messages(
    state: tauri::State<'_, StoreHandles>,
    kind: String,
    sort: list::Sort,
    offset: i64,
    limit: i64,
) -> Result<list::ListPage, String> {
    let token = tokio_util::sync::CancellationToken::new();
    state
        .reader
        .read(&token, move |conn| {
            list::unified_page(conn, &kind, sort, offset, limit).map_err(lm_store::StoreError::from)
        })
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn rename_mailbox(
    state: tauri::State<'_, StoreHandles>,
    mailbox_id: i64,
    new_name: String,
) -> Result<(), String> {
    let trimmed = new_name.trim().to_string();
    if trimmed.is_empty() {
        return Err("folder name is required".into());
    }
    state
        .writer
        .write(move |conn| {
            let role: Option<String> = conn
                .query_row(
                    "SELECT role FROM mailboxes WHERE id = ?1",
                    [mailbox_id],
                    |r| r.get(0),
                )
                .ok()
                .flatten();
            if matches!(
                role.as_deref(),
                Some("inbox" | "sent" | "drafts" | "archive" | "junk" | "trash")
            ) {
                return Ok(Err("cannot rename a system folder".to_string()));
            }
            if let Err(e) = conn.execute(
                "UPDATE mailboxes SET name = ?2, path = ?2 WHERE id = ?1",
                rusqlite::params![mailbox_id, trimmed],
            ) {
                return Ok(Err(e.to_string()));
            }
            Ok(Ok(()))
        })
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn delete_mailbox(
    state: tauri::State<'_, StoreHandles>,
    mailbox_id: i64,
) -> Result<(), String> {
    state
        .writer
        .write(move |conn| {
            let role: Option<String> = conn
                .query_row(
                    "SELECT role FROM mailboxes WHERE id = ?1",
                    [mailbox_id],
                    |r| r.get(0),
                )
                .ok()
                .flatten();
            if matches!(
                role.as_deref(),
                Some("inbox" | "sent" | "drafts" | "archive" | "junk" | "trash")
            ) {
                return Ok(Err("cannot delete a system folder".to_string()));
            }
            if let Err(e) = conn.execute("DELETE FROM mailboxes WHERE id = ?1", [mailbox_id]) {
                return Ok(Err(e.to_string()));
            }
            Ok(Ok(()))
        })
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn sync_caldav_source(
    state: tauri::State<'_, StoreHandles>,
    url: String,
    username: String,
    password: String,
) -> Result<String, String> {
    let writer = state.writer.clone();
    let now = unix_now();
    tokio::task::spawn_blocking(move || {
        writer
            .write_blocking(move |conn| {
                Ok(calendar::sync_caldav_or_ics(
                    conn, &url, &username, &password, now,
                ))
            })
            .map_err(|e| e.to_string())?
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn sync_carddav_source(
    state: tauri::State<'_, StoreHandles>,
    url: String,
    username: String,
    password: String,
) -> Result<String, String> {
    let writer = state.writer.clone();
    tokio::task::spawn_blocking(move || {
        writer
            .write_blocking(move |conn| {
                Ok(contacts::sync_carddav(conn, &url, &username, &password))
            })
            .map_err(|e| e.to_string())?
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn export_message_eml(
    state: tauri::State<'_, StoreHandles>,
    message_id: i64,
) -> Result<String, String> {
    let token = tokio_util::sync::CancellationToken::new();
    let blobs = state.blobs.clone();
    let dest_dir = body::default_downloads_dir();
    state
        .reader
        .read(&token, move |conn| {
            Ok(body::export_eml_to_dir(conn, &blobs, message_id, &dest_dir))
        })
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn apply_appimage_update(
    state: tauri::State<'_, StoreHandles>,
    version: String,
) -> Result<String, String> {
    let token = tokio_util::sync::CancellationToken::new();
    let local_only = state
        .reader
        .read(&token, |conn| {
            Ok(ai::get_ai_settings(conn)
                .map(|s| s.egress_mode == "local-only")
                .unwrap_or(false))
        })
        .await
        .map_err(|e| e.to_string())?;
    if local_only {
        return Err("Update downloads are disabled in local-only egress mode.".into());
    }
    let dest_dir = std::env::var("APPIMAGE")
        .ok()
        .and_then(|s| {
            std::path::PathBuf::from(s)
                .parent()
                .map(std::path::PathBuf::from)
        })
        .unwrap_or_else(body::default_downloads_dir);
    tokio::task::spawn_blocking(move || updater::download_and_verify_update(&version, &dest_dir))
        .await
        .map_err(|e| e.to_string())?
}

/// clock: a function reading `SystemTime::now()` inline is untestable.
#[tauri::command]
async fn save_smart_mailbox(
    state: tauri::State<'_, StoreHandles>,
    name: String,
    predicate: String,
) -> Result<i64, String> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    // ⚠⚠ THE REFUSAL IS A VALUE, NOT AN ERROR, AND WRAPPING IT WAS A CATEGORY
    // MISTAKE THAT REACHED THE SCREEN. `smart::save` returns a sentence written
    // for the user; routing it through `StoreError::Sql` made `Display` prepend
    // "sqlite: ", so 03 §9 point 5's naming row rendered
    //
    //     sqlite: a smart mailbox called "Mail from Alex" already exists
    //
    // — measured on the rig 2026-08-26. `smart.rs` goes to deliberate trouble to
    // keep "UNIQUE constraint failed" away from the user and the TRANSPORT put a
    // technical prefix back on. A name that is taken is not a store failure.
    //
    // ⚠ Two Results, on purpose. The OUTER one is still `StoreError` — a writer
    // that has died is a real failure and must not be reported as a rejected
    // name. The INNER one is the user's sentence, passed through untouched.
    // ⚠⚠ NOTHING AUTOMATED COVERS THIS. `a_duplicate_name_is_reported_in_words_a
    // _user_can_act_on` asserts on what `smart::save` RETURNS, which was correct
    // the whole time; the defect was between there and the webview, and the only
    // thing that saw it was a screenshot.
    state
        .writer
        .write(move |conn| Ok(smart::save(conn, &name, &predicate, now)))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn remove_smart_mailbox(
    state: tauri::State<'_, StoreHandles>,
    id: i64,
) -> Result<(), String> {
    state
        .writer
        .write(move |conn| {
            smart::remove(conn, id)
                .map(|_| ())
                .map_err(lm_store::StoreError::from)
        })
        .await
        .map_err(|e| e.to_string())
}

/// One message's body, for the reading pane — 10 §4.
///
/// ⚠ `async`, calling `read`, for the reason `list_messages` gives: a
/// `#[tauri::command]` runs on tokio and `read_blocking` inside a runtime
/// panics in the packaged app.
///
/// ⚠⚠ The sanitised HTML is NOT in the return value. It goes into the slot the
/// `lmmail-body:` handler serves from, and the UI gets a URL to point a frame
/// at. Returning the markup would mean the parent document holds attacker
/// bytes and writes them into the frame itself, which routes around the origin
/// separation that is the entire point of layer 3.
/// Whether 03 §14's onboarding should be shown.
///
/// ⚠ Derived from the store on every call rather than cached or flagged — see
/// [`setup_ipc::SetupState`].
#[tauri::command]
async fn setup_state(
    state: tauri::State<'_, StoreHandles>,
) -> Result<setup_ipc::SetupState, String> {
    let token = tokio_util::sync::CancellationToken::new();
    state
        .reader
        .read(&token, move |conn| {
            let n: i64 = conn
                .query_row("SELECT count(*) FROM accounts WHERE enabled = 1", [], |r| {
                    r.get(0)
                })
                .unwrap_or(0);
            Ok(setup_ipc::SetupState::from_count(n))
        })
        .await
        .map_err(|e| e.to_string())
}

/// 03 §14 screen 1's live suggestion — FR-1.2's network-free tiers.
///
/// ⚠ Pure and instant, so the UI can call it on every keystroke without a
/// spinner and without anything leaving the machine while someone is still
/// typing their address. No `spawn_blocking` because there is nothing blocking.
#[tauri::command]
fn suggest_account(email: String) -> setup_ipc::Suggestion {
    setup_ipc::suggest(&email)
}

/// ❗ THE ONE INBOUND SECRET IN THE APPLICATION — 10 §2.2, as amended.
///
/// The password arrives as a `String`, becomes a `Secret` on the first line,
/// and is never read back. [`setup_ipc::SetupOutcome`] has no field that could
/// carry it, and could not: 02 §5 requires every return type to be `Serialize`
/// and `lm_secrets::Secret` implements none, so a credential in a reply is a
/// compile error rather than a review item.
///
/// ⚠⚠ EVERYTHING REAL HAPPENS IN `spawn_blocking`, for three separate reasons
/// that each end in a panic or a stalled runtime: a blocking IMAP login, the
/// keyring's `block_on`, and `Writer::write_blocking` — which panics inside a
/// runtime BY DESIGN, and whose panic `lm-store`'s own tests assert happens.
/// This is session 9's `read_blocking` hazard three times over, and it would
/// fire in the packaged app on a user's machine rather than in a test.
#[tauri::command]
async fn create_account(
    state: tauri::State<'_, StoreHandles>,
    request: setup_ipc::SetupRequest,
    password: String,
) -> Result<setup_ipc::SetupOutcome, String> {
    // ⚠ Into a `Secret` immediately. The `String` Tauri deserialised is gone
    // after this line; what it left in the IPC buffer is not ours to wipe and
    // 10 §2.2 says so rather than implying otherwise.
    let secret = lm_secrets::Secret::from(password);
    let writer = state.writer.clone();
    let reader = state.reader.clone();
    let blobs = state.blobs.clone();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    tokio::task::spawn_blocking(move || {
        let outcome = setup_ipc::create_blocking(&writer, &request, secret, now);

        // ⚠⚠ START THE ENGINE FOR THE ACCOUNT THAT WAS JUST CREATED. Without
        // this, onboarding finishes and nothing syncs until the app is
        // restarted — the engine is started once at launch, and at launch there
        // were no accounts. That is a first-run experience of "I set it up and
        // no mail arrived".
        //
        // ⚠ Inside `spawn_blocking` deliberately: `start_or_restart` reads
        // through `read_blocking`, which ends in `blocking_send` and panics on
        // a tokio worker. Same hazard as the three this command already exists
        // to avoid.
        if matches!(outcome, setup_ipc::SetupOutcome::Created { .. }) {
            match sync_engine::start_or_restart(reader, writer, blobs) {
                Ok(true) => println!("SYNC_ENGINE_STARTED"),
                // ⚠ An account was just created, so `false` — meaning "no
                // usable account" — is a contradiction worth printing rather
                // than a quiet no-op.
                Ok(false) => eprintln!(
                    "sync engine: an account was created but none is loadable — \
                     it will not sync"
                ),
                Err(e) => eprintln!("sync engine: {e}"),
            }
        }
        outcome
    })
    .await
    .map_err(|e| format!("account setup did not finish: {e}"))
}

/// 03 §14's *"OAuth in a system browser window"* — FR-1.3.
///
/// ⚠⚠ **NO SECRET CROSSES THE IPC BOUNDARY IN EITHER DIRECTION HERE**, which is
/// the difference from `create_account`. 10 §2.2 permits one inbound secret
/// through one named command; this is not it — the credential is produced by
/// the provider, arrives on a loopback socket this process owns, and goes
/// straight to the keyring. The UI sends an address and a host and is told an
/// outcome.
///
/// ⚠⚠ EVERYTHING REAL HAPPENS IN `spawn_blocking`, for the same three reasons
/// `create_account` documents plus a fourth: this one WAITS ON A SOCKET for up
/// to three minutes while the user is in their browser. On a runtime worker
/// that is a worker gone for the length of a consent screen.
#[tauri::command]
async fn start_oauth(
    state: tauri::State<'_, StoreHandles>,
    request: setup_ipc::SetupRequest,
) -> Result<setup_ipc::SetupOutcome, String> {
    let writer = state.writer.clone();
    let reader = state.reader.clone();
    let blobs = state.blobs.clone();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    tokio::task::spawn_blocking(move || {
        let outcome = oauth_ipc::sign_in_blocking(&writer, &request, now);
        // ⚠ Same reasoning as `create_account`: the engine is started once at
        // launch, and at launch there were no accounts. Without this, an OAuth
        // sign-in finishes and nothing syncs until the app is restarted.
        if matches!(outcome, setup_ipc::SetupOutcome::Created { .. }) {
            match sync_engine::start_or_restart(reader, writer, blobs) {
                Ok(true) => println!("SYNC_ENGINE_STARTED"),
                Ok(false) => eprintln!(
                    "sync engine: an account was created but none is loadable — \
                     it will not sync"
                ),
                Err(e) => eprintln!("sync engine: {e}"),
            }
        }
        outcome
    })
    .await
    .map_err(|e| format!("the sign-in did not finish: {e}"))
}

/// 10 §2.3's *"re-consent affordance"* — the thing the spec named and nothing
/// provided.
///
/// ❗ **Before this, an account marked `Auth::Expired` could be recovered by
/// exactly one method: opening `store.db` in a SQL client and editing the
/// `state` column.** `Account::clear_auth_expired` existed, was tested, and had
/// no caller outside that test — the seventh capability in this tree to be
/// proven and unreachable, and the second found in as many sessions.
///
/// ⚠⚠ **Every field but the credential comes from the STORED account.** The UI
/// passes an id and nothing else. Taking the host or the address from the
/// request would let a re-consent quietly repoint an account at a different
/// server — a change of identity wearing the clothes of a repair.
#[tauri::command]
async fn reconsent_account(
    state: tauri::State<'_, StoreHandles>,
    account_id: i64,
) -> Result<setup_ipc::SetupOutcome, String> {
    let writer = state.writer.clone();
    let reader = state.reader.clone();
    let blobs = state.blobs.clone();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let token = tokio_util::sync::CancellationToken::new();
    // ⚠ Nested rather than converted: `read` demands `Result<T, StoreError>`,
    // and putting the setup error inside `T` keeps a mail-domain error out of
    // `lm-store` — the same rule `Pooled` follows in `sync_engine`.
    let account = state
        .reader
        .read(&token, move |c| Ok(lm_sync::setup::load_one(c, account_id)))
        .await;
    let account = match account {
        Ok(Ok(a)) => a,
        Ok(Err(e)) => return Err(format!("account {account_id}: {e}")),
        Err(e) => return Err(e.to_string()),
    };
    let req = setup_ipc::SetupRequest {
        email: account.email.clone(),
        username: Some(account.username.clone()),
        display_name: None,
        host: account.host.clone(),
        port: account.port,
        mailbox: None,
        // ⚠ From the STORED account, matching the comment on `reconsent_with`:
        // a re-consent replaces the credential and nothing else, so every other
        // field here is read back rather than chosen. A literal would be a
        // second place deciding an account's transport.
        security: account.security.tag().into(),
        smtp_host: None,
        smtp_port: None,
        smtp_username: None,
        smtp_security: None,
    };
    tokio::task::spawn_blocking(move || {
        let outcome =
            oauth_ipc::reconsent_with(&writer, account_id, &req, now, &oauth_ipc::open_in_browser);
        // ⚠ The engine drops an account that `needs_reconsent`, so it is not
        // polling this one at all. Clearing the marker changes nothing until
        // the engine is rebuilt from the store — the same reason
        // `create_account` restarts it.
        if matches!(outcome, setup_ipc::SetupOutcome::Created { .. }) {
            match sync_engine::start_or_restart(reader, writer, blobs) {
                Ok(true) => println!("SYNC_ENGINE_STARTED"),
                Ok(false) => eprintln!("sync engine: re-consent succeeded but no account loads"),
                Err(e) => eprintln!("sync engine: {e}"),
            }
        }
        outcome
    })
    .await
    .map_err(|e| format!("the re-consent did not finish: {e}"))
}

/// 03 §223's status dot, for the store-backed sidebar.
///
/// ⚠ A command rather than an event — see `account_status`. The blocker that
/// has stalled `sync:progress` for four sessions is about EMITTING, and this
/// reads.
#[tauri::command]
async fn account_status(
    state: tauri::State<'_, StoreHandles>,
) -> Result<Vec<account_status::AccountStatus>, String> {
    let token = tokio_util::sync::CancellationToken::new();
    state
        .reader
        .read(&token, move |c| Ok(account_status::load(c)))
        .await
        .map_err(|e| e.to_string())?
}

/// What [`remove_account`] would delete locally, for 03 §11's confirmation.
///
/// ⚠ A plain read. It is asked for when the dialog OPENS, not when Remove is
/// clicked, so the user is shown the size of the thing before agreeing to it
/// rather than after.
/// NFR-2's reading, reported the way [`ui_ready`] reports — 03 §5.
///
/// ⚠⚠ **THIS EXISTS BECAUSE "60 fps AT 200k ROWS" HAD NO INSTRUMENT.** The list
/// has scrolled 200,000 rows since 2026-08-31 and the app emitted no frame
/// times, so the bar moved from *unmeasurable* to *unmeasured* and stopped
/// there. The webview owns the only clock that can see a frame; this is how the
/// number gets out to a harness.
///
/// ⚠ Printed to stdout rather than returned, for `ui_ready`'s reason: the rig
/// reads the process's output, and a value returned across the IPC boundary
/// would have nowhere to go.
///
/// ⚠ `WITHIN` is the requirement's own question and is printed FIRST for that
/// reason. A mean would hide the stall that is the whole point — see
/// `apps/ui-next/src/lib/frames.ts`.
#[tauri::command]
#[allow(clippy::too_many_arguments)]
fn frame_report(
    frames: usize,
    p50: f64,
    p95: f64,
    p99: f64,
    worst: f64,
    within_budget_pct: f64,
    bursts: usize,
    fetches: usize,
    ipc_ms: f64,
    map_ms: f64,
    ipc_worst: f64,
    map_worst: f64,
    page_size: usize,
    list_commits: usize,
    list_p95: f64,
    list_worst: f64,
) {
    println!(
        "NFR2_FRAMES within={within_budget_pct}% p50={p50}ms p95={p95}ms \
         p99={p99}ms worst={worst}ms frames={frames} bursts={bursts}"
    );
    // ⚠ A SECOND LINE, not more fields on the first. The first line is the
    // REQUIREMENT's answer and the rig greps for it; this one is the diagnosis,
    // and burying the verdict inside it would make the number harder to find
    // every time somebody wants only the verdict.
    println!(
        "NFR2_PHASES page={page_size} fetches={fetches} ipc={ipc_ms}ms \
         map={map_ms}ms ipc_worst={ipc_worst}ms map_worst={map_worst}ms"
    );
    // ⚠⚠ A THIRD LINE, and it answers the OTHER HALF of NFR-2 — "a hard ceiling
    // of 8 ms for list rendering work". The first line cannot: a frame can miss
    // 16.6 ms because of compositing or an unrelated component, and frame time
    // does not say whose fault it was.
    // ⚠ `ceiling=8` is printed beside the measurement so a reader comparing them
    // does not have to remember which budget this one is.
    println!("NFR2_LIST commits={list_commits} p95={list_p95}ms worst={list_worst}ms ceiling=8ms");
}

#[tauri::command]
async fn account_footprint(
    state: tauri::State<'_, StoreHandles>,
    account_id: i64,
) -> Result<account_status::AccountFootprint, String> {
    let token = tokio_util::sync::CancellationToken::new();
    state
        .reader
        .read(&token, move |conn| {
            Ok(lm_sync::setup::footprint(conn, account_id))
        })
        .await
        .map_err(|e| e.to_string())?
        .map(account_status::AccountFootprint::from)
        .map_err(|e| e.to_string())
}

/// Turn one account's syncing on or off — 03 §11's Accounts pane.
///
/// ⚠⚠ **THE ENGINE IS RESTARTED, AND WITHOUT THAT THIS COMMAND IS A LIE.**
/// `Account::load_all` selects `WHERE enabled = 1`, but the driver read that
/// list when it started. Flipping the column alone leaves a "disabled" account
/// still being polled until the next launch — a switch that reports success and
/// changes nothing, which is the worst of the three possible outcomes.
///
/// ⚠⚠ `spawn_blocking`, for `create_account`'s reason rather than a new one:
/// `start_or_restart` reads through `read_blocking`, which ends in
/// `blocking_send` and PANICS on a tokio worker. The write itself would be
/// happy on the runtime; the restart beside it is what forces this thread.
#[tauri::command]
async fn set_account_enabled(
    state: tauri::State<'_, StoreHandles>,
    account_id: i64,
    enabled: bool,
) -> Result<(), String> {
    let writer = state.writer.clone();
    let reader = state.reader.clone();
    let blobs = state.blobs.clone();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    tokio::task::spawn_blocking(move || {
        writer
            .write_blocking(move |conn| {
                Ok(lm_sync::setup::set_enabled(conn, account_id, enabled, now))
            })
            .map_err(|e| e.to_string())?
            .map_err(|e| e.to_string())?;

        // ⚠ `Ok(false)` is NOT an error here, unlike in `create_account`.
        // Disabling the last enabled account leaves no usable account on
        // purpose — that is the feature working, and `setup_state` will bring
        // onboarding back because first run is derived from this same count.
        match sync_engine::start_or_restart(reader, writer, blobs) {
            Ok(true) => println!("SYNC_ENGINE_STARTED"),
            Ok(false) => println!("SYNC_ENGINE_IDLE_NO_ENABLED_ACCOUNT"),
            Err(e) => eprintln!("sync engine: {e}"),
        }
        Ok(())
    })
    .await
    .map_err(|e| format!("the account was not changed: {e}"))?
}

/// Remove an account and its locally stored mail — 03 §11's Accounts pane.
///
/// # ⚠⚠ LOCAL ONLY. THIS SENDS NOTHING TO THE MAIL SERVER
///
/// No IMAP session is opened and no command is issued. The account row and its
/// cascade go, the credential leaves the keyring, and the mail on the server is
/// exactly as it was — re-adding the address downloads it again. **The UI
/// promises the user this in the confirmation, and this is the code that has to
/// keep the promise**, so it is stated here rather than left to be inferred
/// from the absence of a network call.
///
/// ⚠⚠ `spawn_blocking`, for TWO of `create_account`'s three reasons: the
/// keyring's `block_on` (`KeyringCredentials::open` and the `delete` after it)
/// and `write_blocking`, which panics inside a runtime BY DESIGN.
///
/// ⚠ The engine is restarted for `set_account_enabled`'s reason — a removed
/// account the driver is still holding open is a socket against a mailbox that
/// no longer exists here.
#[tauri::command]
async fn remove_account(
    state: tauri::State<'_, StoreHandles>,
    account_id: i64,
) -> Result<(), String> {
    let writer = state.writer.clone();
    let reader = state.reader.clone();
    let blobs = state.blobs.clone();
    tokio::task::spawn_blocking(move || {
        // ⚠ Opened BEFORE the write. With no Secret Service there is nowhere to
        // remove the credential from, and deleting the row first would strand
        // it with nothing left to name it — the one outcome `lm_sync::setup::
        // remove_account`'s ordering exists to avoid.
        let secrets = lm_sync::driver::KeyringCredentials::open()
            .map_err(|e| format!("no place to remove the credential from: {e}"))?;

        writer
            .write_blocking(move |conn| {
                Ok(lm_sync::setup::remove_account(conn, &secrets, account_id))
            })
            .map_err(|e| e.to_string())?
            .map_err(|e| e.to_string())?;

        // See `set_account_enabled` — `false` is the expected answer when the
        // account just removed was the last one.
        match sync_engine::start_or_restart(reader, writer, blobs) {
            Ok(true) => println!("SYNC_ENGINE_STARTED"),
            Ok(false) => println!("SYNC_ENGINE_IDLE_NO_ENABLED_ACCOUNT"),
            Err(e) => eprintln!("sync engine: {e}"),
        }
        Ok(())
    })
    .await
    .map_err(|e| format!("the account was not removed: {e}"))?
}

#[tauri::command]
async fn message_body(
    state: tauri::State<'_, StoreHandles>,
    message_id: i64,
    dark: bool,
) -> Result<body::MessageBody, String> {
    let token = tokio_util::sync::CancellationToken::new();
    let blobs = state.blobs.clone();
    let current = state.current.clone();
    state
        .reader
        .read(&token, move |conn| {
            Ok(body::render(&blobs, &current, conn, message_id, dark))
        })
        .await
        .map_err(|e| e.to_string())?
}

/// 10 §4's "Always load from `<sender>`".
///
/// ⚠ There is deliberately no `deny_sender`, no `allow_all` and no toggle. The
/// list is additive consent; removing an entry belongs in the settings surface
/// that lists them, not on the message that granted it.
#[tauri::command]
async fn allow_remote_from(
    state: tauri::State<'_, StoreHandles>,
    address: String,
    display_name: Option<String>,
    message_id: Option<i64>,
) -> Result<(), String> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    state
        .writer
        .write(move |conn| {
            body::allow_sender(conn, &address, display_name.as_deref(), message_id, now)
                .map_err(lm_store::StoreError::from)
        })
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn sync_now(state: tauri::State<'_, StoreHandles>) -> Result<usize, String> {
    let token = tokio_util::sync::CancellationToken::new();
    let targets = state
        .reader
        .read(&token, move |conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT a.id,
                            COALESCE(
                              (SELECT m.id FROM mailboxes m
                                WHERE m.account_id = a.id AND m.role = 'inbox'
                                ORDER BY m.id LIMIT 1),
                              (SELECT m.id FROM mailboxes m
                                WHERE m.account_id = a.id
                                ORDER BY m.id LIMIT 1)
                            ) AS mb_id
                       FROM accounts a
                      WHERE a.enabled = 1 AND a.kind = 'imap'",
                )
                .map_err(lm_store::StoreError::from)?;
            let rows = stmt
                .query_map([], |r| {
                    Ok((r.get::<_, i64>(0)?, r.get::<_, Option<i64>>(1)?))
                })
                .map_err(lm_store::StoreError::from)?;
            let mut out = Vec::new();
            for row in rows {
                let (acc_id, mb_opt) = row.map_err(lm_store::StoreError::from)?;
                if let Some(mb_id) = mb_opt {
                    out.push((acc_id, mb_id));
                }
            }
            Ok(out)
        })
        .await
        .map_err(|e| e.to_string())?;
    Ok(sync_engine::trigger_sync_targets(&targets))
}

#[tauri::command]
async fn mark_all_read(
    state: tauri::State<'_, StoreHandles>,
    mailbox_id: i64,
) -> Result<usize, String> {
    let token = tokio_util::sync::CancellationToken::new();
    let ids = state
        .reader
        .read(&token, move |conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT DISTINCT mm.message_id
                       FROM message_mailboxes mm
                       JOIN messages m ON m.id = mm.message_id
                      WHERE mm.mailbox_id = ?1 AND (m.flags & 1) = 0",
                )
                .map_err(lm_store::StoreError::from)?;
            let rows = stmt
                .query_map([mailbox_id], |r| r.get::<_, i64>(0))
                .map_err(lm_store::StoreError::from)?;
            let mut ids = Vec::new();
            for r in rows {
                ids.push(r.map_err(lm_store::StoreError::from)?);
            }
            Ok(ids)
        })
        .await
        .map_err(|e| e.to_string())?;
    if ids.is_empty() {
        return Ok(0);
    }
    run_message_batch(&state, ids, move |conn, id, now| {
        imap_ops::set_message_flags(conn, id, Some(mailbox_id), Some(true), None, now)
            .map_err(|e| e.to_string())
    })
    .await
}

#[tauri::command]
async fn pick_local_path(mode: String, title: String) -> Result<Option<String>, String> {
    tokio::task::spawn_blocking(move || {
        let is_dir = mode == "dir";
        let kargs: Vec<&str> = if is_dir {
            vec!["--getexistingdirectory", "--title", &title]
        } else {
            vec!["--getopenfilename", "--title", &title]
        };
        if let Ok(out) = std::process::Command::new("kdialog").args(&kargs).output() {
            if out.status.success() {
                let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
                return Ok((!s.is_empty()).then_some(s));
            }
            if out.status.code() == Some(1) {
                return Ok(None);
            }
        }
        let zargs: Vec<&str> = if is_dir {
            vec!["--file-selection", "--directory", "--title", &title]
        } else {
            vec!["--file-selection", "--title", &title]
        };
        if let Ok(out) = std::process::Command::new("zenity").args(&zargs).output() {
            if out.status.success() {
                let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
                return Ok((!s.is_empty()).then_some(s));
            }
            if out.status.code() == Some(1) {
                return Ok(None);
            }
        }
        Err("No desktop file picker (kdialog/zenity) found; paste the path manually.".into())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn notify_desktop(title: String, body: String) -> Result<bool, String> {
    notify::send(&title, &body).await
}

#[tauri::command]
async fn create_calendar(
    state: tauri::State<'_, StoreHandles>,
    name: String,
    colour: String,
) -> Result<calendar::CalendarInfo, String> {
    state
        .writer
        .write(move |conn| Ok(calendar::create_local_calendar(conn, &name, &colour)))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn get_autostart() -> Result<bool, String> {
    Ok(updater::is_autostart_enabled())
}

#[tauri::command]
async fn set_autostart(enabled: bool) -> Result<bool, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    updater::set_autostart_enabled(enabled, &exe)
}

fn main() {
    // FIRST, before anything can move it. See HostInfo::startup_cwd.
    if let Ok(cwd) = std::env::current_dir() {
        let _ = STARTUP_CWD.set(cwd);
    }

    // ⚠⚠ NFR-1'S CLOCK, AND IT HAS TO SURVIVE AN EXEC. `relocate_or_exec`
    // below may REPLACE this process (ADR-0008), so an `Instant` taken here
    // would be thrown away by the very thing that makes cold start slow. The
    // stamp goes in the ENVIRONMENT, which the exec inherits, and the second
    // process finds it already set and keeps it.
    // ⚠ Wall clock, not monotonic: a monotonic value means nothing to another
    // process. The window is a launch, not a benchmark loop, so the wall
    // clock's weaknesses do not reach it.
    if std::env::var_os(START_NS_ENV).is_none() {
        if let Ok(d) = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
            std::env::set_var(START_NS_ENV, d.as_nanos().to_string());
        }
    }

    // ⚠ SECOND, and before Tauri touches WebKit: this may replace the process.
    // ADR-0008 — see `relocate_or_exec`.
    relocate_or_exec();
    stamp("relocate done");

    // ⚠ Before Tauri: this writes to the store and exits. It never starts a
    // window, so there is no path from launching the app to reaching it.
    let args: Vec<String> = std::env::args().collect();
    if let Some(i) = args.iter().position(|a| a == "--seed-from") {
        let Some(path) = args.get(i + 1) else {
            eprintln!("--seed-from needs a path to a recorded dialogue");
            std::process::exit(2);
        };
        // ⚠⚠ A RELATIVE PATH DOES NOT MEAN WHAT THE USER TYPED IT TO MEAN, and
        // the fix is `$OWD` rather than the cwd.
        //
        // `AppRun` runs `cd "$HERE"` before the binary starts — the other half
        // of the no-`chdir` rule — so by the time `main` runs the working
        // directory is already the mounted AppDir. ⚠ `STARTUP_CWD` does NOT
        // help: it is captured on the first line of `main`, which is already
        // after that chdir, so it holds the AppDir too. Its job is detecting a
        // LATER chdir by the app, not recovering where the user was.
        //
        // Both of those were measured rather than reasoned: the first version
        // used the cwd and failed on a path that plainly existed, and the
        // second used `STARTUP_CWD` and failed identically, reporting
        // `/tmp/.mount_Lm-mai…/crates/…`. The AppImage runtime exports `$OWD`
        // for exactly this, and outside an AppImage the cwd is already right.
        let given = std::path::Path::new(path);
        let resolved = if given.is_absolute() {
            given.to_path_buf()
        } else {
            match std::env::var_os("OWD") {
                Some(owd) => std::path::PathBuf::from(owd).join(given),
                None => given.to_path_buf(),
            }
        };
        match seed::run(&resolved, &store_path()) {
            Ok(s) => {
                println!(
                    "seeded {} messages into {} ({} threaded, {} skipped, \
                     {} blobs)",
                    s.messages, s.mailbox, s.threads, s.skipped, s.blobs
                );
                std::process::exit(0);
            }
            Err(e) => {
                eprintln!("seed failed: {e}");
                // ⚠ Only for a READ failure. The first version printed this
                // after "the store already holds 3 messages", which sends the
                // reader to look at a path that was resolved perfectly.
                if !given.is_absolute() && e.starts_with("cannot read ") {
                    eprintln!(
                        "note: `{path}` was resolved to `{}`. Inside an AppImage the \
                         working directory is the mounted image, so pass an absolute \
                         path if that is not where your file is.",
                        resolved.display()
                    );
                }
                std::process::exit(1);
            }
        }
    }

    // ⚠ Before Tauri, like `--seed-from` and `--sync-once`: writes to the store
    // and exits without a window. ⚠⚠ The password is read from STDIN, never
    // argv — see the module docs.
    if args.iter().any(|a| a == "--add-account") {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        match add_account::parse(&args).and_then(|a| add_account::run(&a, &store_path(), now)) {
            Ok(line) => {
                println!("{line}");
                std::process::exit(0);
            }
            Err(e) => {
                eprintln!("add-account: {e}");
                std::process::exit(2);
            }
        }
    }

    // ⚠ Also before Tauri, and for the same reason as `--seed-from`: it writes
    // to the store and exits without ever starting a window.
    //
    // ❗ THIS IS THE FIRST PATH FROM THE SHIPPED BINARY TO A SOCKET. Until it
    // existed, `lm_imap::connect` had no caller anywhere in the workspace and
    // `lto` + `strip` removed rustls entirely — `strings` on the binary found
    // zero rustls symbols. See `sync_once` and `.devenv/viewport.env`.
    if args.iter().any(|a| a == "--sync-once") {
        // ⚠ The wall clock is read HERE and passed down, so that nothing under
        // `lm-sync` reads a clock of its own — the property that makes the
        // scheduler's backoff and the blob sweep testable.
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        match sync_once::run(&store_path(), now) {
            Ok(r) => {
                for line in &r.lines {
                    println!("{line}");
                }
                println!(
                    "sync-once: {} messages, {} failures",
                    r.messages, r.failures
                );
                // ⚠ Non-zero when any account failed. A harness that scraped
                // only the summary line would otherwise score "0 messages, 3
                // failures" as a run that happened.
                std::process::exit(if r.failures == 0 { 0 } else { 1 });
            }
            Err(e) => {
                eprintln!("sync-once: {e}");
                std::process::exit(2);
            }
        }
    }

    // ⚠⚠ `--housekeeping-once` — ONE maintenance pass, then exit.
    //
    // ❗ WHY A FLAG AT ALL. `Maintenance` is SCHEDULED, NOT RUN, on the engine's
    // first iteration — `lm_sync::engine::maintain` says so in as many words —
    // so the first real pass is HOUSEKEEPING_INTERVAL after launch, an hour
    // later. 04 §172's attachment-text queue therefore could not be observed on
    // the rig at all, and a queue with tests but no observed caller is exactly
    // the state `lm_blob::Blobs::sweep` sat in for two sessions.
    //
    // ⚠⚠ IT RUNS THE RETENTION SWEEP TOO, because it calls the SAME
    // `Housekeeping::run` the engine calls rather than a re-implementation —
    // which is what makes it evidence. That sweep issues 06 §5's `DELETE`s, so
    // this flag can remove mail. It only collects orphans past the 24-hour
    // delay, and it is no more guarded than `--sync-once` or `--seed-from`,
    // but the consequence is named here rather than discovered.
    //
    // ⚠ Before Tauri, like those two: writes to the store and exits without
    // ever starting a window, so an ordinary launch cannot reach it.
    // ⚠⚠ `--reindex-once` — recover `fts_body` for rows 0008 blocked, then exit.
    //
    // ❗ WHY A FLAG RATHER THAN AUTOMATIC. This can rewrite `fts_body` for every
    // message in the store, and 0005 and 0006 both emptied `messages_fts`
    // without being able to repopulate it. A recovery pass that runs itself on
    // first launch after an upgrade would be the largest unattended write this
    // app performs, on the data a user cannot re-fetch. The owner asks for it.
    //
    // ⚠ It does NOT rewrite the index. It recovers `fts_body` and marks the row
    // `'pending'`, so `attach_text`'s queue — which already refuses a row with
    // no `fts_body` — does the six-column rewrite. One dangerous edit, one
    // place. See `reindex.rs`.
    //
    // ⚠ Before Tauri, like `--housekeeping-once` and `--sync-once`: writes to
    // the store and exits without starting a window.
    // ⚠⚠ `--search-once <query> [runs]` — NFR-3'S MEASUREMENT SURFACE, and it
    // exists because there was none.
    //
    // NFR-3 is "search latency ≤150 ms p95 for first page over 200k messages".
    // Until 2026-08-31 there was no way to ask this binary that question
    // without a window: `--sync-once`, `--reindex-once` and
    // `--housekeeping-once` all WRITE, and nothing READ. A rig that lifted the
    // SQL instead would be timing a query the product does not run — the
    // failure `measure-closure-query.sh` avoids by lifting it verbatim, and
    // avoids better here by not lifting it at all.
    //
    // ⚠ It calls `search::page`, the SAME function the `search_messages`
    // command calls, with the same clamped limit. What it does NOT include is
    // the IPC hop and the render, and that is stated rather than glossed: this
    // measures the store side of the requirement, which is the part that scales
    // with mailbox size.
    //
    // ⚠ p95 of the RUNS, and the runs are reported too. A single timing on a
    // warm page cache is not a p95, and a p95 over five runs is arithmetic
    // dressed as statistics — the count is an argument, so it is printed.
    if let Some(i) = args.iter().position(|a| a == "--search-once") {
        let Some(query) = args.get(i + 1) else {
            eprintln!("--search-once needs a query, e.g. --search-once \"invoice\"");
            std::process::exit(2);
        };
        let runs: usize = args
            .get(i + 2)
            .and_then(|v| v.parse().ok())
            .filter(|n| *n > 0)
            .unwrap_or(20);
        let path = store_path();
        match lm_store::Store::open(&path) {
            Ok(store) => {
                let conn = store.conn();
                let total: i64 = conn
                    .query_row("SELECT count(*) FROM messages", [], |r| r.get(0))
                    .unwrap_or(-1);
                let mut ms: Vec<f64> = Vec::with_capacity(runs);
                let mut hits = 0usize;
                let mut used_index = false;
                for _ in 0..runs {
                    let t0 = std::time::Instant::now();
                    match search::page(conn, query, 50, 0) {
                        Ok(p) => {
                            hits = p.page.rows.len();
                            used_index = p.used_index;
                        }
                        Err(e) => {
                            eprintln!("search-once: {e}");
                            std::process::exit(2);
                        }
                    }
                    ms.push(t0.elapsed().as_secs_f64() * 1000.0);
                }
                let mut sorted = ms.clone();
                sorted.sort_by(|a, b| a.partial_cmp(b).expect("no NaN from a duration"));
                // ⚠ Nearest-rank p95, and with 20 runs that is the 19th — said
                // plainly because "p95 of twenty" is a number people read as
                // more than it is.
                let idx = ((sorted.len() as f64) * 0.95).ceil() as usize;
                let p95 = sorted[idx.saturating_sub(1).min(sorted.len() - 1)];
                let p50 = sorted[sorted.len() / 2];
                println!(
                    "search-once: query={query:?} store={total} runs={runs} hits={hits} \
                     index={used_index} p50={p50:.1}ms p95={p95:.1}ms max={:.1}ms min={:.1}ms",
                    sorted[sorted.len() - 1],
                    sorted[0]
                );
                println!(
                    "search-once: every run (ms) = {}",
                    ms.iter()
                        .map(|v| format!("{v:.1}"))
                        .collect::<Vec<_>>()
                        .join(" ")
                );
                std::process::exit(0);
            }
            Err(e) => {
                eprintln!("search-once: cannot open {}: {e}", path.display());
                std::process::exit(2);
            }
        }
    }

    if args.iter().any(|a| a == "--uninstall") {
        let confirm_purge = args.iter().any(|a| a == "--confirm-purge-data");
        let xdg = resolve_xdg_data_home();
        let data_dir = store_path()
            .parent()
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| xdg.join("lm-mail"));
        match updater::uninstall_app(&xdg, &data_dir, confirm_purge) {
            Ok(removed) => {
                for p in removed {
                    println!("removed: {p}");
                }
                if !confirm_purge && data_dir.exists() {
                    println!(
                        "mail data preserved at {} (pass --confirm-purge-data to delete it)",
                        data_dir.display()
                    );
                }
                std::process::exit(0);
            }
            Err(e) => {
                eprintln!("uninstall failed: {e}");
                std::process::exit(2);
            }
        }
    }

    if args.iter().any(|a| a == "--mcp-server") {
        let path = store_path();
        match lm_store::Store::open(&path) {
            Ok(store) => {
                let mut srv =
                    lm_mcp::server::McpServer::new(mcp_bridge::StoreMcpBackend::new(&store));
                let stdin = std::io::stdin();
                let stdout = std::io::stdout();
                if let Err(e) = srv.serve_stdio(stdin.lock(), stdout.lock()) {
                    eprintln!("mcp-server: {e}");
                    std::process::exit(2);
                }
                std::process::exit(0);
            }
            Err(e) => {
                eprintln!("mcp-server: cannot open {}: {e}", path.display());
                std::process::exit(2);
            }
        }
    }

    if args.iter().any(|a| a == "--reindex-once") {
        let path = store_path();
        match lm_store::Store::open(&path) {
            Ok(store) => {
                let conn = store.conn();
                // ⚠ Beside store.db, per 06 §1, DERIVED from the store path so the
                // two cannot be pointed at different directories — the same
                // expression `sync_engine` and the Tauri path already use.
                // ⚠ `.` on no parent, NOT `unwrap_or_default()`: an empty
                // PathBuf would open the blob store at "" and fail with a
                // message naming nothing.
                let blobs_dir = path
                    .parent()
                    .unwrap_or_else(|| std::path::Path::new("."))
                    .join("blobs");
                match lm_blob::Blobs::open(&blobs_dir) {
                    Ok(blobs) => {
                        let before = reindex::blocked_count(conn).unwrap_or(-1);
                        // ⚠ Bounded. See `reindex_blocked`.
                        match reindex::reindex_blocked(conn, &blobs, 5_000) {
                            Ok(r) => {
                                let after = reindex::blocked_count(conn).unwrap_or(-1);
                                println!(
                                    "reindex-once: blocked {before} -> {after}; \
                                     recovered {}, no text part {}, blob missing {}",
                                    r.recovered, r.unrecoverable, r.missing_blob
                                );
                                // ⚠ Said out loud: the recovered rows are now
                                // queued, not indexed. Nothing searches better
                                // until housekeeping runs.
                                println!(
                                    "reindex-once: {} row(s) are now 'pending' — run \
                                     --housekeeping-once to rewrite their index rows",
                                    r.recovered
                                );
                                std::process::exit(0);
                            }
                            Err(e) => {
                                eprintln!("reindex-once: {e}");
                                std::process::exit(2);
                            }
                        }
                    }
                    Err(e) => {
                        eprintln!("reindex-once: blobs at {}: {e}", blobs_dir.display());
                        std::process::exit(2);
                    }
                }
            }
            Err(e) => {
                eprintln!("reindex-once: {e}");
                std::process::exit(2);
            }
        }
    }

    if args.iter().any(|a| a == "--housekeeping-once") {
        match sync_engine::housekeeping_once(&store_path(), std::time::SystemTime::now) {
            Ok(()) => {
                // ⚠ The pass prints its own lines — retention, snapshots, blobs
                // and the attachment-text queue each report through
                // `Housekeeping::run`. A second summary here would be a second
                // place for the counts to be wrong.
                println!("housekeeping-once: done");
                std::process::exit(0);
            }
            Err(e) => {
                eprintln!("housekeeping-once: {e}");
                std::process::exit(2);
            }
        }
    }

    // ⚠⚠ `--sync-daemon SECS` — the REAL engine wiring, without a window.
    //
    // ❗ Why this exists. After slice B the engine was *reachable* — the
    // AppImage grew 16 KB — and had still never performed a pass against a
    // server: the nine matrix images have no accounts, so `Runner::run` was
    // never entered. That is exactly the state `sync_once`'s own header warns
    // about: "being reachable is a compile-time property; being exercised is
    // not". `packaging/engine-live.sh` drives this.
    //
    // ⚠ It runs the SAME `sync_engine::start_or_restart` the GUI does, on the
    // same thread arrangement, and stops it the same way. A harness that built
    // its own runner would be testing a second copy of the wiring.
    if let Some(i) = args.iter().position(|a| a == "--sync-daemon") {
        let secs: u64 = args
            .get(i + 1)
            .and_then(|v| v.parse().ok())
            .unwrap_or_else(|| {
                eprintln!("--sync-daemon needs a duration in seconds, e.g. --sync-daemon 20");
                std::process::exit(2);
            });
        let Some(h) = store_handles() else {
            eprintln!("sync-daemon: the store would not open");
            std::process::exit(2);
        };
        match sync_engine::start_or_restart(h.reader.clone(), h.writer.clone(), h.blobs.clone()) {
            Ok(true) => println!("SYNC_ENGINE_STARTED"),
            Ok(false) => {
                // ⚠ An error, not an empty success — the same reasoning
                // `sync_once` gives. "Ran for 20 s and synced nothing" on a
                // store with no accounts is indistinguishable from an engine
                // that silently did nothing.
                eprintln!("sync-daemon: there are no enabled accounts in the store");
                std::process::exit(2);
            }
            Err(e) => {
                eprintln!("sync-daemon: {e}");
                std::process::exit(2);
            }
        }
        // ⚠⚠ NOTHING TRIGGERS A PASS HERE. The whole point is that the loop
        // decides on its own — this thread only waits. A harness that called
        // `refresh()` would be proving the driver again, not the engine.
        std::thread::sleep(std::time::Duration::from_secs(secs));
        let stats = sync_engine::stop();
        match stats {
            Some(st) => {
                println!(
                    "sync-daemon: {} pass(es), {} stored, {} failure(s), {} refusal(s)",
                    st.passes, st.stored, st.failures, st.refusals
                );
                std::process::exit(if st.failures == 0 { 0 } else { 1 });
            }
            None => {
                eprintln!("sync-daemon: the engine was not running at shutdown");
                std::process::exit(2);
            }
        }
    }

    let selftest = std::env::args().any(|a| a == "--selftest");
    let _ = SELFTEST.set(selftest);

    if selftest {
        std::thread::spawn(|| {
            std::thread::sleep(std::time::Duration::from_secs(SELFTEST_TIMEOUT_SECS));
            if !REPORTED.load(Ordering::SeqCst) {
                let host = host_info();
                eprintln!(
                    "SELFTEST TIMEOUT after {SELFTEST_TIMEOUT_SECS}s — the webview never reported.\n\
                     distro={} display={} appimage={} webkit_exec_path={}\n\
                     This means WebKitGTK failed to start or failed to load the page.",
                    host.distro, host.display_server, host.appimage, host.webkit_exec_path
                );
                // Hard exit: the Tauri event loop may itself be wedged, so a
                // graceful app.exit() is not reliable here.
                std::process::exit(2);
            }
        });
    }

    let handles = store_handles();
    stamp("store open");

    // ⚠⚠ 02 §3's SYNC ENGINE, ON ITS OWN OS THREAD. Started here rather than in
    // `setup()` because it needs no `AppHandle` and because a failure to start
    // it must not take the window down — a mail client that cannot sync is
    // still a mail client that can read what it already has.
    //
    // ⚠ Silent when there is no usable account, which is the state of every one
    // of the nine matrix images: `spawn` returns `Ok(None)` and prints nothing,
    // so the matrix's output is byte-identical to before.
    if let Some(h) = &handles {
        match sync_engine::start_or_restart(h.reader.clone(), h.writer.clone(), h.blobs.clone()) {
            Ok(true) => println!("SYNC_ENGINE_STARTED"),
            Ok(false) => {}
            // Reported, never swallowed: the user configured an account and
            // expects it to sync.
            Err(e) => eprintln!("sync engine: {e}"),
        }

        // ⚠⚠ STARTED UNCONDITIONALLY, unlike the engine, and that is deliberate.
        // The engine is silent with no enabled account; the submit dispatcher
        // has to run even then, because a queued message must survive a restart
        // and be retried — that is the entire reason 04 §7 separates *enqueue*
        // from *submit*. Its first act on an empty queue is to read nothing and
        // sleep, so the matrix images pay one idle thread and print nothing.
        //
        // ⚠ `[127.0.0.1]` as the EHLO name: an address literal is always valid,
        // where a hostname this machine cannot prove is one some submission
        // servers reject.
        submit::start_or_restart(
            h.reader.clone(),
            h.writer.clone(),
            "[127.0.0.1]".to_string(),
        );
    }

    stamp("sync engine started");
    let mut builder = tauri::Builder::default();
    if let Some(h) = handles {
        // ⚠⚠ The protocol handlers are registered BEFORE `manage`, and they
        // capture their own clones rather than reaching for
        // `AppHandle::state()`. A handler runs on the webview's own thread
        // while a `#[tauri::command]` may be awaiting the same reader, and
        // `state()` panics if the type was never managed — which is exactly the
        // case when the store failed to open, i.e. the moment the app is
        // already in trouble. Captured clones make a handler's dependencies
        // visible in its signature and impossible to be absent.
        let bs = std::sync::Arc::new(body::BodyState {
            reader: h.reader.clone(),
            blobs: h.blobs.clone(),
            current: h.current.clone(),
        });

        // Layer 3 — the isolated origin, and layer 4's header with it.
        let b = bs.clone();
        builder = builder.register_uri_scheme_protocol(lm_sanitize::BODY_SCHEME, move |_, req| {
            body::serve_body(&b.current, &req.uri().to_string())
        });
        // Layer 5 — parts of THIS message.
        //
        // ⚠⚠ ASYNCHRONOUS, and for two reasons that both matter. This is the
        // only handler that touches the store, and `Reader::read_blocking`
        // ends in `tokio::mpsc::Sender::blocking_send`, which PANICS when
        // called from a thread that is inside a runtime — the hazard HANDOFF
        // has named since session 4, and it would panic in the packaged app
        // rather than in a test. A freshly spawned OS thread is not inside any
        // runtime, so the question stops being one. It is also the only
        // handler that can be slow, and a synchronous one blocks the webview
        // thread while SQLite works.
        let b = bs.clone();
        builder = builder.register_asynchronous_uri_scheme_protocol(
            lm_sanitize::CID_SCHEME,
            move |_, req, responder| {
                let b = b.clone();
                let uri = req.uri().to_string();
                std::thread::spawn(move || responder.respond(body::serve_cid(&b, &uri)));
            },
        );
        // Layer 5 — nothing, until there is an HTTP client to fetch with.
        let b = bs.clone();
        builder = builder
            .register_uri_scheme_protocol(lm_sanitize::REMOTE_SCHEME, move |_, req| {
                body::serve_remote(&b, &req.uri().to_string())
            });
        // Layer 6 — where a click goes instead of the network.
        builder = builder.register_uri_scheme_protocol(lm_sanitize::LINK_SCHEME, {
            let b = bs.clone();
            move |ctx, req| body::serve_link(&b, ctx.app_handle(), &req.uri().to_string())
        });

        builder = builder.manage(h);
    }
    let app = builder
        .invoke_handler(tauri::generate_handler![
            report_selftest,
            selftest_requested,
            sort_by_ingest_key,
            search_messages,
            search_suggestions,
            smart_mailboxes,
            save_smart_mailbox,
            remove_smart_mailbox,
            wm_button_layout,
            open_compose,
            prepare_compose,
            compose_ready,
            ui_ready,
            modifier_default,
            list_messages,
            list_threads,
            list_mailboxes,
            message_body,
            allow_remote_from,
            suggest_account,
            create_account,
            start_oauth,
            reconsent_account,
            account_status,
            frame_report,
            account_footprint,
            set_account_enabled,
            remove_account,
            setup_state,
            compose_and_queue,
            cancel_submission,
            send_submission_now,
            reschedule_submission,
            save_draft,
            delete_draft,
            list_drafts,
            save_attachment,
            open_attachment,
            mark_message_read,
            set_messages_flags,
            archive_messages,
            delete_messages,
            get_signature,
            save_signature,
            list_outbox,
            retry_submission,
            discard_submission,
            list_rules,
            save_rule,
            delete_rule,
            run_rules_on_messages,
            mark_messages_junk,
            list_calendars,
            set_calendar_visible,
            list_occurrences,
            save_event,
            delete_event,
            parse_natural_event,
            message_imip,
            respond_imip,
            list_contacts,
            save_contact,
            delete_contact,
            suggest_recipients,
            list_previous_recipients,
            clear_previous_recipients,
            get_ai_settings,
            save_ai_settings,
            list_provider_profiles,
            save_provider_profile,
            delete_provider_profile,
            get_ai_usage,
            ai_summarise_thread,
            ai_draft_reply,
            ai_extract_items,
            semantic_search_messages,
            list_mcp_servers,
            save_mcp_server,
            delete_mcp_server,
            list_automation_templates,
            list_automations,
            save_automation,
            delete_automation,
            install_automation_template,
            run_automation_now,
            list_automation_runs,
            list_pending_approvals,
            decide_approval,
            list_audit_log,
            export_audit_log,
            undo_automation_run,
            ai_triage_messages,
            ai_propose_meeting,
            import_mbox_path,
            import_thunderbird_profile,
            export_contacts_vcard,
            import_contacts_vcard,
            get_desktop_integration_status,
            install_desktop_integration,
            check_for_updates,
            sync_now,
            mark_all_read,
            pick_local_path,
            notify_desktop,
            move_messages,
            create_mailbox,
            create_calendar,
            get_autostart,
            set_autostart,
            list_unified_messages,
            rename_mailbox,
            delete_mailbox,
            sync_caldav_source,
            sync_carddav_source,
            export_message_eml,
            apply_appimage_update
        ])
        // LM_MAIL_THEME lets the screenshot harness capture each viewing mode
        // (docs/03-ui-spec.md §2.1) without driving the UI. It goes through the
        // same path the real appearance setting will: a token swap applied to a
        // live window, not a reload (FR-12.3).
        //
        // This is on_page_load, not setup: setup runs before the document
        // exists, so the eval would land in a page that has no __setTheme yet
        // and be silently lost. The value is validated against the three known
        // modes before interpolation — it is going into a JS string literal.
        .on_page_load(|window, payload| {
            if payload.event() != tauri::webview::PageLoadEvent::Finished {
                return;
            }
            if let Ok(theme) = std::env::var("LM_MAIL_THEME") {
                if matches!(theme.as_str(), "light" | "dark" | "oled") {
                    let _ = window.eval(format!("window.__setTheme('{theme}')"));
                }
            }
            // Opens the compose window at startup so the second webview can be
            // exercised headlessly in the matrix. Same non-empty test as below.
            if std::env::var("LM_MAIL_OPEN_COMPOSE").is_ok_and(|v| !v.is_empty() && v != "0") {
                // Reported, not swallowed. A `let _ =` here meant a failed second
                // window looked identical to one that opened and never rendered,
                // which is exactly the ambiguity this env var exists to remove.
                COMPOSE_EXPECTED.store(true, Ordering::SeqCst);
                // ⚠ `None`: there is no UI theme to read here — this fires
                // from `on_page_load` before any React state exists. The
                // `LM_MAIL_THEME` eval below reaches the compose window on its
                // own page-load and `<Compose/>` honours it, which is the path
                // the screenshot harness actually uses.
                match open_compose(window.app_handle().clone(), None, None, None) {
                    Ok(()) => println!("COMPOSE_WINDOW_CREATED"),
                    Err(e) => eprintln!("COMPOSE_WINDOW_FAILED: {e}"),
                }
            }
            // §6's address display, for the same reason: it is a state the
            // screenshot harness has to be able to reach without driving the
            // Settings sheet. Same empty-string caveat as below.
            if std::env::var("LM_MAIL_SHOW_ADDRESSES").is_ok_and(|v| !v.is_empty() && v != "0") {
                drive(window, "window.__setAddresses(true)");
            }
            // 03 §5's list virtualises only when flat, and Group by Thread is
            // ON by default — so NFR-2 cannot be driven without this.
            if std::env::var("LM_MAIL_GROUP_BY_THREAD").is_ok_and(|v| v == "0") {
                drive(window, "window.__setGrouped(false)");
            }
            // NFR-2's frame probe. ⚠ OFF unless asked: a permanent
            // `requestAnimationFrame` loop pins a core and stops the compositor
            // idling, which would degrade the very thing it measures.
            // ⚠ Non-empty and not "0", for the reason `LM_MAIL_OPEN_SETTINGS`
            // documents two hooks down — `FOO="" cmd` sets the variable, and
            // `var_os(..).is_some()` is true for the empty string.
            if std::env::var("LM_MAIL_FRAME_PROBE").is_ok_and(|v| !v.is_empty() && v != "0") {
                drive(window, "window.__frameProbe(true)");
            }
            // Rows per fetch, for the PAGE-size experiment.
            // ⚠ Parsed here rather than passed through as a string: an
            // unparseable value must not reach the webview as `NaN`, which
            // `setPageSize` would refuse while the run still LOOKED configured.
            // A bad value is refused HERE, loudly, and the run keeps the
            // default — which the frame summary then reports, so the log says
            // which size was really used either way.
            if let Ok(v) = std::env::var("LM_MAIL_PAGE_SIZE") {
                match v.parse::<usize>() {
                    Ok(n) if (1..=500).contains(&n) => {
                        drive(window, &format!("window.__setPageSize({n})"));
                    }
                    _ => eprintln!(
                        "LM_MAIL_PAGE_SIZE: refusing {v:?} — want an integer in 1..=500; \
                         keeping the default"
                    ),
                }
            }
            // Same purpose for the Settings window, which is where the
            // appearance and menu-bar controls live (docs/03-ui-spec.md §11)
            // and so cannot be photographed from the main window alone.
            // Tested for a non-empty value, not merely for being set: a shell
            // that prefixes `LM_MAIL_OPEN_SETTINGS="" cmd` sets the variable to
            // the empty string, and `var_os(..).is_some()` is true for that —
            // which opened the sheet in every screenshot, not just the one.
            if std::env::var("LM_MAIL_OPEN_SETTINGS").is_ok_and(|v| !v.is_empty() && v != "0") {
                drive(window, "window.__openSettings()");
            }
        })
        .build(tauri::generate_context!())
        .expect("failed to start the Tauri application");

    // ⚠⚠ 02 §5's `sync:progress` GETS ITS EMITTER HERE, and the position is the
    // decision. The engine has been running since well before `Builder` — see
    // the comment at its start — so this is the earliest moment an `AppHandle`
    // exists to emit through.
    //
    // ⚠ After `build()` rather than inside `.setup()`, though both run at a
    // point where the handle exists. A `.setup()` closure returns `Result` and
    // an `Err` from it aborts the application; this cannot fail because there
    // is no `Result` to return. The engine was kept off the startup path so
    // that "sync failed to start" could never become "the window never
    // appeared", and wiring its emitter through a fallible callback would have
    // put that back one line below the comment explaining why it was avoided.
    //
    // ⚠ Events emitted before this line are dropped, which is bounded by the
    // gap between the engine thread starting and `build()` returning, and is
    // named in 02 §5.
    sync_engine::set_emitter(app.handle().clone());
    // ⚠ The last thing the core does before the webview is on its own. Whatever
    // separates this from `ui_ready` belongs to WebKit and the frontend.
    stamp("tauri built, webview starting");

    app
        // ⚠⚠ `build` + `run(callback)` rather than `run(context)`, purely so
        // `RunEvent::Exit` is reachable. Without it the engine thread is only
        // ever killed by the process exiting, which skips the writer's
        // drain-on-shutdown contract.
        .run(|_app, event| {
            if matches!(event, tauri::RunEvent::Exit) {
                // ⚠ `take()`: this callback is FnMut and may fire more than
                // once; shutting down twice would join an already-joined
                // thread.
                // ⚠⚠ Sends Shutdown THROUGH THE CHANNEL before joining, so the
                // loop wakes out of `recv_timeout` at once. Waiting for the
                // 60 s idle ceiling would exceed the matrix's 45 s watchdog and
                // score a clean exit as an app that hung.
                if let Some(stats) = sync_engine::stop() {
                    println!(
                        "sync engine: {} pass(es), {} stored, {} failure(s)",
                        stats.passes, stats.stored, stats.failures
                    );
                }
                // ⚠ The submit dispatcher gets the same treatment and for the
                // same reason: it sleeps in `recv_timeout`, so only a message
                // through its channel returns it promptly. Left out, exit would
                // wait on its 30 s tick — inside the matrix's 45 s watchdog
                // today, which is exactly the kind of margin that stops being
                // true when a tick is tuned.
                submit::stop();
            }
        });
}

#[cfg(test)]
mod tests {
    use super::{
        bwrap_capability_at, ingest_health_at, is_web_process, parse_ppid, sort_by_ingest_key,
        store_health_at,
    };

    /// ⚠⚠ **EVERY EVENT THIS APP EMITS IS USELESS WITHOUT THIS GRANT, AND ITS
    /// ABSENCE IS INVISIBLE TO EVERY OTHER CHECK.**
    ///
    /// Tauri v2 denies any command a capability does not grant, and the
    /// frontend's `listen` is a command. `window-controls.json` deliberately
    /// does not include `core:default` — this app grants permissions one at a
    /// time (10 §8) — so `core:event:allow-listen` has to be there explicitly.
    ///
    /// ❗ It was NOT, and `App.tsx` had subscribed to `lm://link-clicked` since
    /// 10 §4 layer 6 landed. That subscription **never received anything**: the
    /// promise rejected, nothing caught it, and an unhandled rejection inside a
    /// webview is reported by no test, no `tsc` run and no matrix image. It
    /// surfaced only when 02 §5's `sync:progress` was driven on the rig and the
    /// status dot would not move while a pass was provably in flight.
    ///
    /// ⚠ This asserts the GRANT and not the behaviour — only the rig can show
    /// an event arriving. What it buys is that removing the grant fails here
    /// instead of silently switching every subscription in the app off.
    #[test]
    fn the_capability_grants_the_event_listen_command() {
        let raw = include_str!("../capabilities/window-controls.json");
        let v: serde_json::Value = serde_json::from_str(raw).expect("capability is valid JSON");
        let perms: Vec<&str> = v["permissions"]
            .as_array()
            .expect("permissions is an array")
            .iter()
            .map(|p| p.as_str().expect("permission is a string"))
            .collect();
        assert!(
            perms.contains(&"core:event:allow-listen"),
            "the frontend cannot subscribe to ANY event without this grant; \
             permissions were {perms:?}"
        );
        assert!(
            v["windows"]
                .as_array()
                .expect("windows is an array")
                .iter()
                .any(|w| w == "main"),
            "the grant must cover the main window, which is where App.tsx runs"
        );
    }

    /// The support matrix is written down twice — the default `MATRIX` block in
    /// `packaging/test-matrix.sh` and the job matrix in
    /// `.github/workflows/appimage.yml` — and the two must agree. A comment
    /// saying so is not a guarantee; drift is silent, and the failure mode is
    /// the worst kind: a distribution that everyone believes is covered and is
    /// not, discovered when a user reports it.
    ///
    /// Kept as a test rather than a lint because `cargo test` now gates CI.
    #[test]
    fn support_matrix_matches_between_script_and_workflow() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(|p| p.parent())
            .expect("crates/lm-app/../..");

        let script = std::fs::read_to_string(root.join("packaging/test-matrix.sh"))
            .expect("packaging/test-matrix.sh");
        let workflow = std::fs::read_to_string(root.join(".github/workflows/appimage.yml"))
            .expect(".github/workflows/appimage.yml");

        // Script: the heredoc between `MATRIX=$(cat <<'EOF'` and `EOF`.
        let body = script
            .split_once("MATRIX=$(cat <<'EOF'")
            .and_then(|(_, rest)| rest.split_once("\nEOF"))
            .map(|(b, _)| b)
            .expect("default MATRIX heredoc not found — has the script changed shape?");
        let mut from_script: Vec<String> = body
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(|l| l.replace('|', " "))
            .collect();

        // Workflow: `- { image: "ubuntu:22.04",  pm: apt }`
        let mut from_workflow: Vec<String> = workflow
            .lines()
            .filter_map(|l| {
                let l = l.trim();
                let rest = l.strip_prefix("- {")?;
                let image = rest.split_once("image:")?.1.trim();
                let image = image.trim_start_matches('"');
                let image = image.split('"').next()?;
                let pm = rest
                    .split_once("pm:")?
                    .1
                    .trim()
                    .trim_end_matches('}')
                    .trim();
                Some(format!("{image} {pm}"))
            })
            .collect();

        assert!(
            !from_script.is_empty() && !from_workflow.is_empty(),
            "parsed nothing — the check would pass vacuously.\n  script: {from_script:?}\n  workflow: {from_workflow:?}"
        );

        from_script.sort();
        from_workflow.sort();
        assert_eq!(
            from_script, from_workflow,
            "the support matrix has drifted between packaging/test-matrix.sh and \
             .github/workflows/appimage.yml. A distribution present in one and \
             absent from the other is believed covered and is not."
        );
    }

    /// Finding 3's relocation depends on the process never changing directory,
    /// and the runtime assertion in `report_selftest` only catches a `chdir`
    /// that actually executes. This catches one that merely *exists* — on a
    /// code path the self-test does not reach, or behind a conditional that is
    /// false today.
    ///
    /// Scans source rather than behaviour deliberately: the invariant is
    /// "nothing in this tree calls chdir", which is a property of the text.
    use super::{parse_gnome_layout, parse_kwin_buttons};

    // --- KWin ---------------------------------------------------------------
    // Every case below is one this development machine cannot produce: it runs
    // KDE with the keys absent, so only the default right-hand path has ever
    // executed outside these tests.

    #[test]
    fn kwin_default_puts_the_cluster_on_the_right() {
        // KWin's own defaults when the user has never touched the setting,
        // which is what this machine reports and what the app renders.
        let (side, order) = parse_kwin_buttons("MS", "HIAX").unwrap();
        assert_eq!(side, "right");
        assert_eq!(order, ["minimise", "maximise", "close"]);
    }

    #[test]
    fn kwin_honours_a_user_who_moved_the_buttons_left() {
        // The whole reason the layout is read rather than assumed from
        // XDG_CURRENT_DESKTOP. Never exercised on this machine.
        let (side, order) = parse_kwin_buttons("XIA", "MS").unwrap();
        assert_eq!(side, "left");
        assert_eq!(order, ["close", "minimise", "maximise"]);
    }

    #[test]
    fn kwin_preserves_order_rather_than_normalising_it() {
        // "close, minimise, maximise" is the macOS order; a KDE user with that
        // arrangement should get it, not our idea of the right one.
        let (_, order) = parse_kwin_buttons("", "XIA").unwrap();
        assert_eq!(order, ["close", "minimise", "maximise"]);
    }

    #[test]
    fn kwin_drops_letters_it_does_not_know() {
        // KWin gains decoration buttons over time; an unknown letter is not an
        // error, and must not shift the ones we do understand.
        let (side, order) = parse_kwin_buttons("MSFB", "HIAXQZ").unwrap();
        assert_eq!(side, "right");
        assert_eq!(order, ["minimise", "maximise", "close"]);
    }

    #[test]
    fn kwin_with_no_window_controls_anywhere_falls_through() {
        // A user who removed all three. None is not the same as a default —
        // returning None lets wm_button_layout() fall back deliberately.
        assert!(parse_kwin_buttons("MS", "H").is_none());
    }

    // --- GNOME --------------------------------------------------------------
    // This code path has NEVER run: the machine has no GNOME session, so
    // gsettings is never consulted. These are the only thing standing behind it.

    #[test]
    fn gnome_default_layout() {
        let (side, order) = parse_gnome_layout("appmenu:minimize,maximize,close").unwrap();
        assert_eq!(side, "right");
        assert_eq!(order, ["minimise", "maximise", "close"]);
    }

    #[test]
    fn gnome_strips_the_quoting_gsettings_adds() {
        // `gsettings get` returns the value quoted, with a trailing newline.
        let (side, order) = parse_gnome_layout("'appmenu:minimize,maximize,close'\n").unwrap();
        assert_eq!(side, "right");
        assert_eq!(order, ["minimise", "maximise", "close"]);
    }

    #[test]
    fn gnome_left_hand_layout() {
        let (side, order) = parse_gnome_layout("close,minimize,maximize:appmenu").unwrap();
        assert_eq!(side, "left");
        assert_eq!(order, ["close", "minimise", "maximise"]);
    }

    #[test]
    fn gnome_close_only_is_the_shipping_default_on_some_versions() {
        // GNOME has shipped `appmenu:close` by default. One button is a valid
        // answer, not a malformed one.
        //
        // This function reports the desktop faithfully and must keep doing so.
        // Completing the set is a UI policy and lives in `lib/host.ts`
        // (`completeOrder`), because `decorations: false` means a control this
        // app does not draw is a control that does not exist anywhere — there
        // is no titlebar to fall back to. Do not "fix" that here by padding the
        // order; the two layers are answering different questions.
        let (side, order) = parse_gnome_layout("appmenu:close").unwrap();
        assert_eq!(side, "right");
        assert_eq!(order, ["close"]);
    }

    #[test]
    fn gnome_rejects_a_value_with_no_titlebar_separator() {
        // No colon means this is not a button-layout value at all — more likely
        // an error message from gsettings than a layout.
        assert!(parse_gnome_layout("minimize,maximize,close").is_none());
        assert!(parse_gnome_layout("").is_none());
    }

    #[test]
    fn gnome_with_no_controls_falls_through() {
        assert!(parse_gnome_layout("appmenu:spacer").is_none());
    }

    /// The runtime assertion is only worth having if it can report *false*.
    /// Observing `cwd_unchanged: true` on a healthy run proves nothing on its
    /// own — a function that returns `true` unconditionally would look
    /// identical.
    ///
    /// In a test binary `main()` never runs, so `STARTUP_CWD` is unset. That is
    /// the "cannot vouch for it" branch, and it must answer false rather than
    /// assume the invariant holds.
    #[test]
    fn cwd_check_reports_false_when_it_cannot_vouch() {
        assert!(
            super::STARTUP_CWD.get().is_none(),
            "precondition: main() has not run in a test binary"
        );
        let (cwd, unchanged) = super::cwd_still_startup();
        assert!(
            !unchanged,
            "an unverifiable cwd must not report as unchanged"
        );
        assert_eq!(
            cwd, "",
            "with no recorded startup cwd there is nothing to report"
        );
    }

    #[test]
    fn an_absent_keyring_passes_the_gate_but_an_undeterminable_one_does_not() {
        // 11 §2.1: "Launching on a system with no Secret Service must work."
        // None of the nine matrix images has one, so a gate that required a
        // keyring would fail every run — and a gate that passed on ANY outcome
        // would be watching nothing. The line is drawn at "could we tell".
        for absent in [
            lm_secrets::Keyring::Absent,
            lm_secrets::Keyring::NoSessionBus,
        ] {
            let h = super::keyring_health_from(absent.clone());
            assert!(h.ok, "{absent:?} should pass: absence is a capability");
            assert_eq!(h.backend, "encrypted-vault");
            assert!(h.detail.is_empty());
        }

        for present in [
            lm_secrets::Keyring::Available,
            lm_secrets::Keyring::Activatable,
        ] {
            let h = super::keyring_health_from(present.clone());
            assert!(h.ok, "{present:?} should pass");
            assert_eq!(h.backend, "secret-service");
        }

        // The one that must go red, and must say why.
        let h = super::keyring_health_from(lm_secrets::Keyring::Unknown(
            "the session bus did not answer".into(),
        ));
        assert!(!h.ok, "an undeterminable keyring reported ok");
        assert_eq!(h.capability, "unknown");
        assert!(
            h.detail.contains("did not answer"),
            "the gate failed without saying why: {:?}",
            h.detail
        );
        // Even when it cannot tell, it must still name somewhere to put a
        // credential — 10 §2.1's "never a fallback: plaintext on disk".
        assert_eq!(h.backend, "encrypted-vault");
    }

    /// ⚠ The four states are strings that cross into the harness, so a typo
    /// here is a matrix assertion that can never match. Pinned as literals.
    #[test]
    fn every_bwrap_capability_state_is_reachable_and_spelled_as_the_matrix_expects() {
        // absent: nothing at the path WebKitGTK would exec.
        let (cap, detail) =
            bwrap_capability_at(std::path::Path::new("/nonexistent/bwrap-that-is-not-there"));
        assert_eq!(cap, "absent");
        assert!(detail.is_empty(), "absent should carry no detail: {detail}");

        // usable: a stand-in that ignores the arguments and exits 0. This is
        // the shape of a host where the namespaces ARE permitted.
        let (cap, _) = bwrap_capability_at(std::path::Path::new("/bin/true"));
        assert_eq!(cap, "usable");

        // denied: present, runs, and refuses. This is Ubuntu 24.04 and default
        // Docker — the state a file-existence check reports as `bwrap: true`.
        let (cap, _) = bwrap_capability_at(std::path::Path::new("/bin/false"));
        assert_eq!(cap, "denied");
    }

    /// The real probe, whatever this machine happens to be. It must always
    /// reach a conclusion the harness knows how to read — never a fifth string.
    #[test]
    fn the_live_capability_probe_returns_a_known_state() {
        let (cap, _) = super::bwrap_capability();
        assert!(
            matches!(cap.as_str(), "absent" | "denied" | "usable" | "unknown"),
            "unknown capability string {cap:?} would silently fail every matrix assertion"
        );
    }

    /// The ingest gate can go red, and says why.
    ///
    /// Same reason `a_store_that_cannot_open_fails_the_gate` exists: this gates
    /// the verdict on nine images, and nine green results are not evidence that
    /// red is reachable. ⚠ It is doubly worth having here — every invariant
    /// this gate checks is one whose violation is SILENT in the product, so the
    /// gate is the only thing that would ever say anything.
    #[test]
    fn an_ingest_that_cannot_run_fails_the_gate() {
        let dir = std::env::temp_dir().join(format!("lm-ingest-gate-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let blocker = dir.join("blocked");
        std::fs::write(&blocker, b"not a directory").unwrap();

        let health = ingest_health_at(blocker, "en-US");
        assert!(!health.ok, "an ingest that could not run reported ok");
        assert!(
            health.detail.contains("scratch store would not open"),
            "the gate failed without saying why: {:?}",
            health.detail
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The green path, so the red one above is not the only observed outcome —
    /// and so the ICU link is exercised by `cargo test`, not only by the matrix.
    #[test]
    fn a_healthy_ingest_reports_the_rows_it_wrote_and_no_violations() {
        let dir = std::env::temp_dir().join(format!("lm-ingest-ok-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let health = ingest_health_at(dir.clone(), "en-US");
        assert!(health.ok, "{} {}", health.violations, health.detail);
        assert_eq!(health.messages, 5);
        assert_eq!(health.memberships, 6, "five in INBOX, one added to Archive");
        assert!(health.violations.is_empty());
        // Reported rather than only asserted: a probe that ingested nothing
        // would report no violations either.
        assert!(!health.icu_version.is_empty());

        // ⚠⚠ The list QUERY, not the data. Everything above proves the rows
        // are right; this proves the query that reads them followed the
        // recompute's slot flip. 06 §3 makes the ORDER BY column a runtime
        // choice, and a query that cached the slot name orders by the column
        // the recompute abandoned — no error, no violation, just a mailbox
        // sorted under a collation the user no longer has.
        assert_eq!(
            health.list_slot, "b",
            "the recompute published slot b; the list query must follow it"
        );

        // ⚠ German: `Ärger` sorts with `A`, and `bo` after both. The fixture
        // names were chosen so the order is locale-SENSITIVE — a query that
        // fell back to codepoint order would put `Zeta` before `Ärger`, and a
        // query that fell back to the DATE would return insertion order.
        let de = ingest_health_at(dir.join("de"), "de-DE");
        assert!(de.ok, "{} {}", de.violations, de.detail);
        assert_eq!(
            de.list_order, "Anna,Ärger,bo,Émile,Zeta",
            "the list query did not order by the collation the stamp names"
        );
        assert_ne!(
            de.list_order,
            ["Zeta", "Ärger", "Anna", "Émile", "bo"].join(","),
            "that is insertion order — the query ordered by date, not by sender"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The self-test affordance is not product surface.
    ///
    /// A command the renderer can call is a command hostile HTML can eventually
    /// reach (10 §1, T1/T3), and this one exists only so the webview can check
    /// itself against the store's ordering.
    #[test]
    fn the_ordering_comparison_command_is_refused_outside_a_selftest() {
        // SELFTEST is a OnceLock; in a test binary nothing has set it, which is
        // exactly the "not a self-test run" state.
        let e = sort_by_ingest_key("en-US".into(), vec!["b".into(), "a".into()])
            .expect_err("a self-test affordance answered a normal caller");
        assert!(e.contains("self-test affordance"), "{e}");
    }

    #[test]
    fn a_store_that_cannot_open_fails_the_gate() {
        // A regular file where a directory has to be: `create_dir_all` cannot
        // succeed, so the store cannot be created. This is the shape of the
        // real failures — a read-only home, a full disk, a path that is not
        // what was expected — and it proves the verdict can actually go red.
        let dir = std::env::temp_dir().join(format!("lm-store-gate-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let blocker = dir.join("blocked");
        std::fs::write(&blocker, b"not a directory").unwrap();

        let health = store_health_at(blocker.join("store.db"));
        assert!(!health.ok, "a store that cannot be created reported ok");
        assert!(
            !health.detail.is_empty(),
            "the gate failed without saying why, which is the failure mode this \
             whole exercise exists to avoid"
        );
        assert_eq!(health.schema_version, -1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_healthy_store_reports_wal_fts5_and_the_expected_schema() {
        let dir = std::env::temp_dir().join(format!("lm-store-ok-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let health = store_health_at(dir.join("store.db"));
        assert!(health.ok, "detail: {}", health.detail);
        assert_eq!(health.journal_mode.to_lowercase(), "wal");
        assert!(health.fts5);
        assert_eq!(health.schema_version, lm_store::expected_version());
        assert!(health.detail.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn no_chdir_anywhere_in_the_tree() {
        fn walk(dir: &std::path::Path, out: &mut Vec<String>) {
            let Ok(entries) = std::fs::read_dir(dir) else {
                return;
            };
            for e in entries.flatten() {
                let p = e.path();
                if p.is_dir() {
                    // `gen/` is Tauri's generated output, `target/` is build
                    // artefacts; neither is ours to police.
                    let name = p
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .to_string();
                    if name != "gen" && name != "target" {
                        walk(&p, out);
                    }
                } else if p.extension().is_some_and(|x| x == "rs") {
                    let Ok(text) = std::fs::read_to_string(&p) else {
                        continue;
                    };
                    for (i, line) in text.lines().enumerate() {
                        // Skip the comments and this test, which necessarily
                        // name the thing they forbid.
                        let t = line.trim_start();
                        if t.starts_with("//") || t.starts_with("///") {
                            continue;
                        }
                        if line.contains("set_current_dir") && !line.contains("no_chdir") {
                            out.push(format!("{}:{}: {}", p.display(), i + 1, line.trim()));
                        }
                    }
                }
            }
        }

        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut hits = Vec::new();
        walk(&root.join("src"), &mut hits);

        assert!(
            hits.is_empty(),
            "the process must never chdir() — WebKitGTK's helper path is \
             relocated to a RELATIVE path and AppRun chdirs into the AppDir so \
             it resolves. A chdir breaks the webview the next time a helper is \
             spawned. See docs/spike/README.md Finding 3 for the alternatives \
             if this ever has to change.\nFound:\n  {}",
            hits.join("\n  ")
        );
    }

    /// The `/proc/<pid>/stat` parse, against the shapes that break the obvious
    /// version of it. Field 2 is the executable name in parentheses and is NOT
    /// escaped: it can contain spaces and parentheses, so splitting on
    /// whitespace and taking field 4 reads the wrong number — silently, and on
    /// exactly the processes worth measuring. Scanning from the LAST `)` is
    /// what makes this correct.
    #[test]
    fn ppid_is_parsed_past_a_comm_containing_spaces_and_parens() {
        // Ordinary.
        assert_eq!(
            parse_ppid("42 (lm-mail) S 7 42 42 0 -1 4194304").unwrap(),
            7
        );
        // A comm with a space — `WebKitWebProcess` is tame, but a renderer is
        // not the only thing this walks past on the way up.
        assert_eq!(parse_ppid("42 (weird name) S 7 42 42 0").unwrap(), 7);
        // A comm containing parentheses. Splitting on whitespace yields "name"
        // here and parses 0 or fails; the real answer is still 7.
        assert_eq!(parse_ppid("42 (odd (name)) S 7 42 42 0").unwrap(), 7);
        // Truncated and malformed input must be None rather than a wrong pid.
        assert!(parse_ppid("42 (lm-mail)").is_none());
        assert!(parse_ppid("nonsense").is_none());
        assert!(parse_ppid("").is_none());
    }

    /// `renderer_isolated` is deliberately not "any namespace differs".
    ///
    /// A renderer with its own pid and net namespaces but sharing `mnt` and
    /// `user` is REARRANGED, not contained: it still reads the filesystem and
    /// acts on the session as us. Reporting that as isolation would overstate
    /// the containment 10 §4 claims, which is the one direction this report
    /// must never err in.
    #[test]
    fn only_user_or_mnt_count_as_containment() {
        let decide = |isolated: &[&str]| isolated.iter().any(|n| *n == "user" || *n == "mnt");
        assert!(!decide(&[]));
        assert!(!decide(&["pid", "net"]));
        assert!(!decide(&["pid", "net", "ipc"]));
        assert!(decide(&["user"]));
        assert!(decide(&["mnt"]));
        assert!(decide(&["user", "mnt", "pid", "net"]));
    }

    /// ⚠ The renderer is identified by `cmdline`, never by `comm`.
    ///
    /// `comm` is capped at 15 characters by the kernel and `WebKitWebProcess` is
    /// 16, so it reads back TRUNCATED as `WebKitWebProces`. An equality test
    /// against the real name can never match — the first version of this code
    /// did exactly that and found no renderer on any of the nine images.
    ///
    /// The truncated form is asserted here as a NEGATIVE so nobody "fixes" this
    /// by matching it: `WebKitNetworkProcess` truncates to `WebKitNetworkPr`,
    /// and a prefix rule loose enough to catch one would catch the other, which
    /// would measure the network process's namespaces and call them the
    /// renderer's.
    #[test]
    fn the_renderer_is_found_by_cmdline_not_by_truncated_comm() {
        // Real values observed on this machine.
        assert!(is_web_process(
            "././/libexec/webkit2gtk-4.1/WebKitWebProcess"
        ));
        assert!(is_web_process(
            "usr/libexec/webkit2gtk-4.1/WebKitWebProcess"
        ));
        assert!(is_web_process(
            "/usr/lib/x86_64-linux-gnu/webkit2gtk-4.1/WebKitWebProcess"
        ));
        assert!(is_web_process("WebKitWebProcess"));
        // The truncated `comm` form is NOT the renderer's name.
        assert!(!is_web_process("WebKitWebProces"));
        // A different helper entirely, whose truncation looks confusingly close.
        assert!(!is_web_process(
            "././/libexec/webkit2gtk-4.1/WebKitNetworkProcess"
        ));
        assert!(!is_web_process("WebKitNetworkPr"));
        // Substring matches must not count: only the basename decides.
        assert!(!is_web_process("/opt/WebKitWebProcessWrapper"));
        assert!(!is_web_process(""));
    }
}

#[cfg(test)]
mod window_capability_tests {
    /// Every window label the app creates must appear in the window-controls
    /// capability.
    ///
    /// ⚠⚠ WRITTEN 2026-08-19, AFTER SHIPPING THE BUG IT CATCHES. §7's compose
    /// window was created with `decorations: false` and was **absent from this
    /// capability**, so `core:window:allow-start-dragging` and
    /// `allow-close` were never granted to it. The consequences were entirely
    /// silent:
    ///
    /// - its `data-tauri-drag-region` bar existed and did nothing — the window
    ///   could not be moved;
    /// - once window controls were added they were inert, because
    ///   `windowCommand` catches the rejected invoke and returns `false`;
    /// - the only way out of the window was a window manager that happened to
    ///   bind Alt+F4.
    ///
    /// ⚠ The matrix's `controls=N` gate does NOT cover this. It counts what the
    /// document DREW, and drawn-but-forbidden counts the same as drawn-and-
    /// working. That is why this test reads the capability file instead: it is
    /// the only check that can tell those two apart.
    #[test]
    fn every_window_label_has_the_window_controls_capability() {
        const CAPABILITY: &str = include_str!("../capabilities/window-controls.json");

        // The labels this binary creates: `main` from tauri.conf.json, and
        // `compose` from `open_compose`.
        const LABELS: [&str; 2] = ["main", "compose"];

        let conf = include_str!("../tauri.conf.json");
        assert!(
            conf.contains("\"label\": \"main\""),
            "tauri.conf.json no longer declares a `main` window; LABELS is stale"
        );
        assert!(
            include_str!("main.rs").contains("\"compose\","),
            "open_compose no longer creates a `compose` window; LABELS is stale"
        );

        let doc: serde_json::Value =
            serde_json::from_str(CAPABILITY).expect("capability file is valid JSON");
        let windows: Vec<&str> = doc["windows"]
            .as_array()
            .expect("windows array")
            .iter()
            .map(|w| w.as_str().expect("window label is a string"))
            .collect();

        for label in LABELS {
            assert!(
                windows.contains(&label),
                "window `{label}` is missing from capabilities/window-controls.json. \
                 With `decorations: false` that window cannot be moved or closed by \
                 anything the app provides, and nothing else will report it. \
                 Listed: {windows:?}"
            );
        }
    }

    /// The four permissions the app-drawn titlebar needs.
    ///
    /// ⚠ `start-dragging` is in the list because without it a `decorations:
    /// false` window cannot be MOVED — a failure that looks like a dead drag
    /// region rather than a missing permission.
    #[test]
    fn the_window_capability_grants_what_an_undecorated_window_needs() {
        const CAPABILITY: &str = include_str!("../capabilities/window-controls.json");

        // ⚠ PARSED, not substring-matched. The first version asserted
        // `!CAPABILITY.contains("core:default")` and failed — against a correct
        // file, because the file's own DESCRIPTION says it deliberately does
        // not include `core:default`. A text search over a document that
        // explains itself finds the explanation.
        let doc: serde_json::Value =
            serde_json::from_str(CAPABILITY).expect("capability file is valid JSON");
        let perms: Vec<&str> = doc["permissions"]
            .as_array()
            .expect("permissions array")
            .iter()
            .map(|p| p.as_str().expect("permission is a string"))
            .collect();

        for perm in [
            "core:window:allow-start-dragging",
            "core:window:allow-minimize",
            "core:window:allow-toggle-maximize",
            "core:window:allow-close",
        ] {
            assert!(
                perms.contains(&perm),
                "missing permission: {perm} in {perms:?}"
            );
        }
        // 10 §8: capabilities are granted one at a time.
        assert!(
            !perms.contains(&"core:default"),
            "core:default would grant far more than the titlebar needs"
        );
    }

    /// ⚠⚠ **THE PARENT WINDOW'S CSP HAS TO ADMIT THE FRAME, AND IT DID NOT.**
    /// Found on the viewport rig 2026-08-19, and findable no other way.
    ///
    /// 10 §4 layer 3 puts the body in an iframe on the `lmmail-body:` scheme.
    /// An iframe's `src` is governed by the **parent** document's
    /// `frame-src`, which falls back to `default-src` — and this app's CSP was
    /// `default-src 'self'`. A custom scheme is not `'self'`, so WebKit refused
    /// the frame before the protocol handler was ever reached.
    ///
    /// ⚠ It failed COMPLETELY SILENTLY: no app log line, no error branch in the
    /// UI, no `Loading…`. The pane rendered its header and then blank space,
    /// which looks exactly like a message with an empty body. Every one of the
    /// 69 unit tests over the handlers passed throughout — they call
    /// `serve_body` directly and never go near a webview, so not one of them
    /// could see it.
    ///
    /// This test cannot reproduce that (there is no webview here). What it does
    /// is make the two halves of the coupling fail together: the scheme the
    /// sanitiser mints and the scheme the window is allowed to frame.
    #[test]
    fn the_window_csp_admits_the_body_frames_scheme() {
        let conf: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tauri.conf.json"))
                .expect("tauri.conf.json"),
        )
        .expect("valid json");
        let csp = conf["app"]["security"]["csp"]
            .as_str()
            .expect("a csp is set");

        assert!(
            csp.contains(&format!("frame-src 'self' {}:", lm_sanitize::BODY_SCHEME)),
            "the reading pane's frame will be blocked by the parent CSP, silently: {csp}"
        );
        // ⚠⚠ `'self'` IS REQUIRED HERE AND ITS ABSENCE COST A WHOLE MATRIX RUN.
        // `frame-src` does not ADD to `default-src` — it REPLACES the fallback.
        // So naming `frame-src lmmail-body:` to admit the reading pane silently
        // stopped the app framing ITSELF, and the self-test opens its compose
        // probe as a same-origin iframe (`selftest/interaction.ts`,
        // `openComposeProbe`). Two required checks went red on every image for
        // a reason that had nothing to do with compose. Exactly the mechanism
        // that blocked the body frame, in the opposite direction.
        assert!(
            csp.contains("frame-src 'self'"),
            "the self-test's compose probe frames this origin; without 'self' \
             every compose check fails on every matrix image: {csp}"
        );
        // ⚠ And the frame grant is NARROW. `frame-src 'self' lmmail-body: https:`
        // would also pass the check above while letting a future edit frame
        // anything at all.
        assert!(
            !csp.contains("frame-src *") && !csp.contains("frame-src https:"),
            "frame-src was widened beyond the body scheme: {csp}"
        );
        // ⚠⚠ **THIS BLOCK USED TO ASSERT THE DEFECT.** It read:
        //
        //     // The other three schemes are resolved INSIDE the frame, against
        //     // the frame's own CSP — they must not appear here.
        //     for inner in [CID_SCHEME, REMOTE_SCHEME, LINK_SCHEME] {
        //         assert!(!csp.contains(inner), …);
        //     }
        //
        // ❗❗ That is true of `lmmail-cid:` and `lmmail-remote:`, which are
        // SUBRESOURCE loads inside the frame, and FALSE of `lmmail-link:`,
        // which is a NAVIGATION of the frame — and a frame's navigation is
        // governed by the PARENT's `frame-src`, exactly as this test's own
        // header says of the frame's initial `src`. So layer 6 was dead for as
        // long as it has existed, and a test was requiring the thing that
        // killed it. Measured on the rig 2026-08-31 by removing BOTH sandbox
        // mechanisms (no change) and then adding this one scheme (the
        // confirmation bar appeared): docs/spike/layer6-*-2026-08-31-s27.log.
        //
        // ⚠ The two subresource schemes stay excluded, and for the reason the
        // old comment gave — it was right about them.
        for inner in [lm_sanitize::CID_SCHEME, lm_sanitize::REMOTE_SCHEME] {
            assert!(
                !csp.contains(inner),
                "{inner} is a subresource of the frame and belongs to the \
                 frame's own CSP, not the window's: {csp}"
            );
        }
        assert!(
            csp.contains(&format!(
                "frame-src 'self' {}: {}:",
                lm_sanitize::BODY_SCHEME,
                lm_sanitize::LINK_SCHEME
            )),
            "a link click NAVIGATES the body frame to {}:, and frame-src is what \
             permits it. Without it layer 6 never runs and nothing reports why: {csp}",
            lm_sanitize::LINK_SCHEME
        );
        assert!(csp.starts_with("default-src 'self'"), "{csp}");
        // ⚠ `img-src data:` was added here speculatively while chasing the
        // blank frame and then removed: nothing in the shell uses a data URL —
        // the icons are inline SVG elements, not images — so it widened the
        // application's own CSP for no caller. A grant nobody needs is a grant
        // nobody notices being used.
        assert!(
            !csp.contains("data:"),
            "the shell has no data: URLs; this grant has no caller: {csp}"
        );
    }
}
