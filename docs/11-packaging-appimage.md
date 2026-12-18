# 11 — Packaging and Distribution

Requirements: FR-11, NFR-9. The AppImage is the reference artifact; everything else is secondary and built from the same core.

## 1. Why AppImage is the reference format

The target user is a macOS switcher. They expect to download a thing and run it. AppImage is the only Linux format where that is literally true — no package manager, no repository, no runtime, no `flatpak install`, no permission prompt before first launch.

The costs are real and accepted: no sandbox ([10 §9](10-security-privacy.md#9-appimage-and-sandboxing--an-honest-statement)), no automatic dependency updates (we ship them, so we own their CVEs), no desktop integration unless the user has `appimaged` or does it manually (we offer to do it on first run), and a larger download than a native package.

A Flatpak follows post-1.0 for users who want confinement. It is not the reference because it is not the format that makes the first thirty seconds effortless.

## 2. Build environment

**Base: Ubuntu 22.04** (glibc 2.35). This is the oldest base that supports the required WebKitGTK version and covers every distribution in the support matrix. Building on a newer base would raise the glibc floor and break Debian 12 and RHEL 9 derivatives; building on an older one cannot supply WebKitGTK 4.1.

```
Toolchain:   pinned in rust-toolchain.toml
Node:        pinned in .nvmrc (frontend build only, not shipped)
Container:   ghcr.io/lm-mail/build-base:22.04 (pinned by digest)
Targets:     x86_64-unknown-linux-gnu (P0), aarch64-unknown-linux-gnu (P1)
```

### 2.1 Bundled vs system

| Library | Decision | Reason |
| --- | --- | --- |
| `libwebkit2gtk-4.1` | **Bundle** | Version skew across distributions is the single largest source of rendering and crash variance |
| `libgtk-3` and its stack | **Bundle** | Required by the above and equally version-sensitive |
| `libc`, `libstdc++`, `libgcc` | **System** | Never bundle; the 22.04 baseline is the compatibility contract |
| `libssl` | **Neither** | `rustls` throughout; no OpenSSL in the tree |
| `libsecret` | **System, dlopen'd** | Absent on minimal systems — its absence must degrade to the encrypted vault, not fail to start |
| `libnotify` | **System, dlopen'd** | Optional; XDG portal is the primary path |
| Graphics drivers (`libGL`, `libEGL`, `libGLESv2`, `libgbm`, `libdrm`, Mesa, `libvulkan`) | **System** | Bundling breaks GPU acceleration and local-model offload. `libGLESv2` is `dlopen`'d, so it never appears in `ldd` — found only by launching |
| `libwayland-client`, `libwayland-server` | **System** | **Driver-coupled after all.** Mesa's EGL vendor (`libEGL_mesa.so.0`) links both, so a bundled 22.04 copy shadows the host's and strands the host's own Mesa with undefined symbols — `EGL_BAD_PARAMETER`, and WebKit aborts. Bundled from Finding 2 until [Finding 10](spike/README.md#finding-10--the-exclude-list-was-wrong-about-wayland-in-the-other-direction) reversed it; Finding 2's failure was really a test container with no desktop baseline, fixed properly by Finding 5 |
| `libwayland-cursor`, `libwayland-egl` | **Bundle** | Not in Mesa's link closure, so they carry none of the above risk |
| `libselinux`, `libpcre2-8` | **Bundle** | SELinux is a distribution policy choice, not a universal — Arch ships no `libselinux` at all ([Finding 8](spike/README.md#finding-8--the-exclude-list-was-also-wrong-about-selinux)) |
| X11 client libs (`libX11`, `libXi`, `libxcb`, …), `libdbus-1` | **System** | Present on any desktop that can run a GUI app; coupled to the running session |
| `libselinux` (and `libpcre2-8`) | **Bundle** | Pulled in by glib on Debian-family builds, but **SELinux is a distribution policy choice** — Arch ships no `libselinux` at all. Not driver- or session-coupled. Second spike finding of the same shape — see [Finding 8](spike/README.md#finding-8--the-exclude-list-was-also-wrong-about-selinux) |
| `libz`, `libcap`, `libmount`, `libblkid`, `libuuid` | **System** | Core to every distribution's base install, unlike `libselinux`. If a matrix image ever proves otherwise, the row moves to **Bundle** — the burden of proof is on the exclusion |
| `llama-server` | **Bundle** | Statically linked where possible; CPU and GPU-capable variants selected at runtime |
| `libicu` | **Bundle** | Required by the bundled WebKit regardless; `libicudata.so.70` is 29 MB and carries the **complete CLDR collation set** (170 tailorings), which the UI uses directly via `Intl.Collator` — see [Finding 15](../docs/spike/README.md#finding-15--the-icu-data-was-never-missing-and-the-fold-was-the-wrong-answer). ✅ **Decided 2026-08-13:** the Rust side uses **this ICU4C, not `icu4x`** — a second CLDR data set would make agreement with `Intl.Collator` a claim to verify, where sharing one library makes it structural. `lm-collate` links it; **`lm-store` does not** — it takes precomputed key bytes, so `#![forbid(unsafe_code)]` stays meaningful at the store boundary and the store's tests run without ICU. See [sender-sort-key-2026-08-13.md](../docs/spike/sender-sort-key-2026-08-13.md) |
| Fonts (Inter, Inter Display) | **Bundle** | Cannot depend on the system having them |
| Model weights | **Never** | NFR-9. Downloaded on demand to `$XDG_DATA_HOME`. |

`dlopen`'d optional libraries are probed at startup and their absence is reported as a capability, not an error. Launching on a system with no Secret Service must work.


**Library loading uses `$ORIGIN` rpaths, never `LD_LIBRARY_PATH`.** Every bundled object
is patched with an `$ORIGIN`-relative rpath — each `.so` individually, because `RUNPATH`
is not inherited by an object's own dependencies — and `AppRun` sets no library path at
all.

This is a correctness requirement, not a style preference. `LD_LIBRARY_PATH` is inherited
by **every child process, including ones we do not own**. With it set, the bundle reaches
into unrelated host binaries: it is how our wayland reached the host's Mesa
([Finding 10](spike/README.md#finding-10--the-exclude-list-was-wrong-about-wayland-in-the-other-direction)),
and how our glib reached the host's `xdg-dbus-proxy` and killed it with a missing symbol
([real-desktop.md §4](spike/real-desktop.md)). An rpath says *these libraries are mine*;
`LD_LIBRARY_PATH` says *these libraries are everyone's*. The exclude list is a second
line of defence for this, not the first.

## 3. AppDir layout

```
Lm-mail.AppDir/
├── AppRun                              # entry: sets env, execs the binary
├── lm-mail.desktop
├── lm-mail.png                         # 256×256, plus hicolor sizes below
├── .DirIcon -> lm-mail.png
└── usr/
    ├── bin/
    │   ├── lm-mail
    │   └── llama-server
    ├── lib/
    │   ├── libwebkit2gtk-4.1.so.0
    │   ├── libgtk-3.so.0
    │   └── …                           # closure minus the exclude list
    ├── libexec/
    │   └── webkit2gtk-4.1/
    │       ├── WebKitNetworkProcess
    │       └── WebKitWebProcess
    └── share/
        ├── applications/lm-mail.desktop
        ├── icons/hicolor/{16,32,48,64,128,256,512}x*/apps/lm-mail.png
        ├── metainfo/io.lmmail.LmMail.metainfo.xml
        ├── fonts/{Inter,InterDisplay}/*.woff2
        ├── icu/                        # ICU data
        └── lm-mail/
            ├── ui/                     # built frontend assets
            └── models.json             # model catalogue (metadata only)
```

**`AppRun`** sets the module paths before exec. The canonical file is [`packaging/AppRun`](../packaging/AppRun); the shape is:

```sh
#!/bin/sh
HERE="$(dirname "$(readlink -f "$0")")"
export LD_LIBRARY_PATH="$HERE/usr/lib:$LD_LIBRARY_PATH"
export GIO_MODULE_DIR="$HERE/usr/lib/gio/modules"
export GDK_PIXBUF_MODULE_FILE="$HERE/usr/lib/gdk-pixbuf-2.0/2.10.0/loaders.cache"
export XDG_DATA_DIRS="$HERE/usr/share:${XDG_DATA_DIRS:-/usr/local/share:/usr/share}"
export LM_MAIL_APPIMAGE=1
export LM_MAIL_RESOURCE_DIR="$HERE/usr/share/lm-mail"
cd "$HERE" || exit 1          # required — see below
exec "$HERE/usr/bin/lm-mail" "$@"
```

> ⚠️ **`WEBKIT_EXEC_PATH` does not work.** Setting it is the advice repeated in most WebKitGTK AppImage guides, and this document previously repeated it too. On WebKitGTK 2.50 the helper-process directory is a **compile-time absolute path** with no environment override — the string does not exist in the library at all. The symptom is an app that starts, initialises GTK, opens a window, and then dies with `Failed to spawn child process .../WebKitNetworkProcess`.
>
> The build instead rewrites that compiled-in string to a **relative** path (`usr/libexec/webkit2gtk-4.1`), which is why `AppRun` must `cd "$HERE"`, and why **the application must never `chdir()` at runtime**. Full analysis, rejected alternatives, and the durable fix: [M0 spike, Finding 3](spike/README.md#finding-3--webkitgtk-250-ignores-webkit_exec_path-).

Sandbox note: WebKitGTK's own sandbox is left **enabled**. Some AppImage guides recommend `WEBKIT_DISABLE_COMPOSITING_MODE=1` or disabling the sandbox to work around rendering issues; we do neither, and any rendering issue is fixed rather than worked around by removing a security boundary.

## 4. Build pipeline

```
xtask package
  ├─ 1. cargo build --release --locked --target <triple>
  ├─ 2. npm ci && npm run build            # frontend → usr/share/lm-mail/ui
  ├─ 3. assemble AppDir
  ├─ 4. linuxdeploy --appdir ... --plugin gtk
  │       (excludes per exclude-list; glibc-linked libs left to the system)
  ├─ 5. strip binaries, drop static archives and headers
  ├─ 6. appimagetool --comp zstd --sign --sign-key <key>
  ├─ 7. zsyncmake → Lm-mail-<ver>-x86_64.AppImage.zsync
  └─ 8. emit SHA256SUMS + detached GPG signature
```

Size budget (NFR-9, ≤120 MB compressed):

| Component | Approx. |
| --- | --- |
| WebKitGTK + GTK closure | 68 MB |
| `lm-mail` binary | 22 MB |
| `llama-server` | 8 MB |
| Frontend assets | 3 MB |
| Fonts | 2 MB |
| ICU data | 9 MB |
| Icons and metadata | <1 MB |
| **Total (zstd)** | **~95 MB** |

CI fails the build if the artifact exceeds the budget, so size regressions are caught at the commit that causes them.

## 5. Desktop integration (FR-11.2)

### 5.1 `.desktop`

```ini
[Desktop Entry]
Type=Application
Name=Lm-mail
GenericName=Mail and Calendar
Comment=Mail and calendar client with local and API LLM automation
Exec=lm-mail %U
Icon=lm-mail
Terminal=false
Categories=Network;Email;Calendar;
MimeType=x-scheme-handler/mailto;x-scheme-handler/webcal;message/rfc822;text/calendar;text/vcard;
StartupWMClass=lm-mail
StartupNotify=true
Keywords=email;mail;calendar;imap;caldav;
Actions=Compose;NewEvent;

[Desktop Action Compose]
Name=New Message
Exec=lm-mail --compose

[Desktop Action NewEvent]
Name=New Event
Exec=lm-mail --new-event
```

### 5.2 AppStream metainfo

`io.lmmail.LmMail.metainfo.xml` with `<id>`, `<name>`, `<summary>`, `<description>`, `<launchable>`, `<provides>`, screenshots, `<releases>` with per-version notes, `<content_rating>`, and `<url type="bugtracker|homepage|help|donation">`. Validated with `appstreamcli validate --strict` in CI, and the `.desktop` entry with `desktop-file-validate`.

> Two things the spike caught here: action groups require a matching `Actions=` key in `[Desktop Entry]`, and more than one *main* category (`Network` **and** `Office`) makes the app appear twice in some menus. Both are hard errors in `appimagetool`, which validates the desktop file before packaging.

The `<releases>` block is what surfaces release notes in software centres and in the in-app updater, so it is generated from the changelog rather than hand-maintained.

### 5.3 First-run integration offer

On first launch, if no desktop entry for this AppImage exists and `appimaged` is not running, offer once:

> **Add Lm-mail to your applications?**
> This copies a launcher to `~/.local/share/applications` and registers `mailto:` links. Nothing else is installed, and removing the AppImage removes the app.
> `[ Not now ]  [ Add ]`

Accepting writes the `.desktop` with an absolute `Exec` path, installs icons into `~/.local/share/icons/hicolor`, runs `update-desktop-database`, and registers the scheme handlers with `xdg-mime`. Declining is remembered. The app is fully functional either way.

Moving the AppImage is detected on next launch (the recorded path no longer matches) and the desktop entry is offered for update rather than left dangling.

## 6. Updates (FR-11.3)

**zsync delta** against `https://dl.lmmail.io/stable/Lm-mail-x86_64.AppImage.zsync`. A typical point release transfers 5–15 MB rather than the full ~95 MB, because most of the payload is unchanged bundled libraries.

Flow:
1. Check on launch and every 24 h (respecting egress policy — never in `local-only`).
2. Compare the AppStream `<releases>` version against the running version.
3. Notify non-modally: version, size, release notes, `Update` / `Later` / `Skip this version`.
4. On accept: zsync-fetch to a temp file beside the current AppImage (same filesystem, for atomic rename).
5. **Verify the GPG signature and SHA-256 before touching anything.** A verification failure aborts, keeps the current binary, and reports it as a security event.
6. `chmod +x`, atomic `rename(2)` over the running file (safe on Linux — the running process keeps its inode).
7. Offer restart. Never restart without consent, and never mid-compose.

Security updates are labelled as such and say what they fix. Auto-update is offered as a setting and defaults to **notify only** — silently replacing the binary that holds a user's mail credentials should be their choice.

Write-permission failures (AppImage in `/opt`, read-only mount) are detected before download, with an instruction to download manually rather than a failure after fetching 95 MB.

## 7. Runtime environment handling

| Concern | Handling |
| --- | --- |
| Wayland vs X11 | Native Wayland when `WAYLAND_DISPLAY` is set, X11 fallback. Fractional scaling honoured via `GDK_SCALE`/`GDK_DPI_SCALE` and the compositor's scale, with per-monitor DPI. |
| Portals | File chooser, notifications, and URI opening go through `xdg-desktop-portal` when available, with direct GTK/`xdg-open` fallback. |
| Tray | StatusNotifierItem via D-Bus. Absent on stock GNOME — detected, and the tray setting is hidden rather than shown as broken. |
| Autostart | Optional `~/.config/autostart/lm-mail.desktop` with `--minimised`, off by default. |
| Single instance | D-Bus name `io.lmmail.LmMail`; a second launch raises the window and forwards `mailto:` arguments. |
| Themes | GTK theme is read for the accent colour hint only; the app draws its own controls. `prefers-color-scheme` is derived from the desktop's colour-scheme setting via the portal's settings interface. |
| Locale | `LANG`/`LC_*` respected; overridable in settings. |
| Suspend/resume | `org.freedesktop.login1` `PrepareForSleep` drives connection teardown and rebuild ([04 §2.5](04-mail-engine.md#25-idle-lifecycle)). |

## 8. Distribution channels

| Channel | Content | Cadence |
| --- | --- | --- |
| `stable` | Release builds | Every 4–6 weeks |
| `beta` | Release candidates | Weekly during a release cycle |
| `nightly` | `main` builds | Daily, unsigned, no zsync |

Published to GitHub Releases with `SHA256SUMS`, `SHA256SUMS.asc`, and the `.zsync` file. Listed on AppImageHub. The signing key fingerprint is published in `SECURITY.md` and on the website, and is not rotated without an announcement and an overlap period.

## 9. Support matrix

Verified in CI on every release by launching the AppImage in each container and running a smoke suite (start, render, open settings, quit clean).

| Distribution | Versions |
| --- | --- |
| Ubuntu | 22.04, 24.04, 26.04 |
| Fedora | 40, 41, 42 |
| Debian | 12, 13 |
| Arch | rolling |
| openSUSE | Tumbleweed, Leap 15.6 |
| Linux Mint | 21, 22 |
| Pop!_OS | 22.04 |

Failure on any matrix entry blocks the release.

## 10. Uninstall

Deleting the AppImage removes the application. A `--uninstall` flag additionally removes the desktop entry, icons, MIME registrations, and — after an explicit confirmation naming the paths — the data directory and keyring items.

An app that leaves state behind after the user deletes it is a bad citizen; an app that deletes a user's mail without asking is worse. The flag does the first by default and the second only on confirmation.
