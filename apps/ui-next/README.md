# `apps/ui-next` — the M0 frontend

React 19 + TypeScript + Vite, per [02 §4](../../docs/02-architecture.md#4-repository-layout).
This is what M0 builds on, and **it is what ships.**

## The parity gate, and what it caught

`frontendDist` pointed at `apps/ui/dist` — a single hand-written `index.html`
carrying **63 self-test checks** — right up until 2026-08-12. Those checks are
what the nine-image matrix actually asserts, and they are the evidence behind
[R1 being retired](../../docs/13-roadmap.md). Switching before this app reached
parity would have traded real evidence for a nicer stack, so the switch was
**gated on evidence, not preference**: the React build had to pass the same
checks on all nine images first.

It does, at **64/64 with 0 optional gaps** (now 73/73 as the shell has grown) —
[matrix-2026-08-12.md](../../docs/spike/matrix-2026-08-12.md). `apps/ui/` is
deleted, which is the job the spike README always said it had.

**The gate earned its cost.** It caught a defect the browser could not have
shown, because it only appears under a particular session locale: sorting by
sender put `billing@example.com` after `Sam Okafor` on `archlinux:latest` and
before it on the other eight, from one binary. That is the 64th check — the one
the spike never had.

⚠️ **The cause named there was wrong twice, and the fix built on it is gone.**
It was not "a host with no ICU locale data". The 29 MB `libicudata.so.70` is
bundled with the complete CLDR set on every image; `archlinux:latest` ships
`LANG=C.UTF-8` and ICU maps `C`/`POSIX` to `en-US-u-va-posix`, whose collation
is codepoint-ish. The ASCII fold written against the wrong cause has been
deleted: [`src/lib/collate.ts`](src/lib/collate.ts) now uses ICU collation
following the user's locale (NFR-8), refusing `C`/`POSIX`, with a per-app
override seam. See [Finding 15](../../docs/spike/README.md#finding-15--the-icu-data-was-never-missing-and-the-fold-was-the-wrong-answer)
and [collation-2026-08-12.md](../../docs/spike/collation-2026-08-12.md).

The matrix now pins `LANG` and reports the collation pair on every verdict line,
because a green run otherwise cannot say which case it exercised. Locale
*following* is the one part the matrix structurally cannot verify — no support
image has generated locales — so `packaging/collate-locale-matrix.sh` supplies
that row, the same way `keyring-matrix.sh` does for the Secret Service.

## Parity status

| Area | State |
| --- | --- |
| Tokens — light / dark / OLED, high contrast, focus ring | ported |
| Chrome — menu bar, window controls, toolbar, search, status bar | ported |
| Sidebar — sections, status dots, VIP-unread rule, disclosure, collapse | ported |
| Message list — indicators, date tiers, threads, sort/group, empty state, multi-select, grid semantics | ported |
| Reading pane — expandable header, addresses, attachment chips, bulk panel | ported |
| Layout modes, sidebar collapse | ported |
| Search — text and `from:`/`subject:` token pills | ported |
| Compose window — second webview, asserted on every image | ported |
| Menu bar — nine menus, dropdowns, live checkmarks, keyboard navigation | ported |
| Settings sheet — General, reachable without the menu bar (§3.2 rule 1) | ported |
| Keyboard shortcuts — §12, modifier from the host | ported |
| IPC — `wm_button_layout`, `modifier_default`, window commands, `open_compose` | ported |
| Self-test harness — **73 checks** (63 from the spike, 10 new) | ported, all passing on all nine images. ⚠ Runs only when asked — see below |
| Calendar, assistant surface, message actions | not started (needs M1) |

## ⚠️ The self-test runs only when asked

`--selftest` on the binary, or `?selftest=1` in a browser session
(`localhost:1467/?selftest=1`). A plain launch runs nothing.

It used to run on every mount. The suite drives the **live** window — 9 theme
switches, 4 layout changes, sidebar and menu bar toggling, `fontSize` doubled to
32px, the document mirrored to RTL — so an ordinary start repainted the whole
window **13 times in 1.58 s**, including single-frame flashes of the light
palette (`#ECECEC`) between dark frames. Measured, before and after: 13 theme
repaints → **1**, with 73/73 unchanged when asked.

**The checks were not made gentler, and should not be.** Driving real state is
why they catch what inspection cannot — Findings 12, 13 and 14 all came out of
it. The defect was that they ran unbidden.

⚠️ If you are iterating in the browser and the checks seem to have vanished, you
probably dropped the parameter. And if you change the gate, note that the matrix
**cannot** see it stuck open — every image passes `--selftest`, so a gate wired
to `true` is green on all nine. `packaging/perturb-selftest-gate.sh` is what
covers that direction. See
[Finding 16](../../docs/spike/README.md#finding-16--the-app-ran-its-acceptance-suite-in-front-of-the-user-).

⚠️ **Testing note — React commits asynchronously.** A probe that acts and
immediately reads the DOM sees the *previous* render. This produced a convincing
"nothing works at all" during the port — thread expansion, multi-select, sort and
disclosure all appeared dead — when every one of them was fine.

Waiting a fixed interval is **not** sufficient, and that cost a full matrix
round: the harness waited on `Promise.race(two rAFs, 50 ms timer)`, resolving on
whichever came *first*, so under a loaded container the timer won and checks read
a DOM React had not yet written. Two images failed and seven passed on the same
binary; one of them passed on a re-run. The controls now use `flushSync`, which
commits before returning — ordered rather than merely likely.

## The typed boundary is real, and it was tested

`src/ipc/*.ts` is generated from the Rust structs by `ts-rs` — run `cargo test`
to regenerate. Those files are **committed on purpose**: they are the contract
between core and UI, and a diff on them is how a boundary change becomes visible
in review rather than at runtime.

Demonstrated rather than assumed: renaming `cwd_unchanged` to `cwd_still_ok` in
`crates/lm-app/src/main.rs` and regenerating makes this app fail to compile —

```
src/App.tsx(17,5): error TS2322: Type '"cwd_unchanged"' is not assignable to type 'keyof HostInfo'
```

— which is precisely the guarantee 02 §4 asks for: a UI expecting a field the
core does not send fails at `tsc`, not at runtime.

## Commands

Run these inside the pinned build container, not on the host — the host is
immutable and has no Node:

```sh
docker run --rm --network host -v "$PWD:/work" -w /work/apps/ui-next \
  lm-mail/build-base:22.04 npm install
docker run --rm -v "$PWD:/work" -w /work/apps/ui-next \
  lm-mail/build-base:22.04 npm run build      # or: typecheck
```

Dev server is port **1466**, claimed in `~/Dev/DevEnv/registry/ports.tsv` with `strictPort`
so a collision fails loudly rather than sliding to another port. Port **1467**
serves the *built* output and is what `.claude/launch.json` starts.

The AppImage build runs `npm run build` itself (see `packaging/build-appimage.sh`),
so `dist/` is never the artifact of record — the AppImage is.
