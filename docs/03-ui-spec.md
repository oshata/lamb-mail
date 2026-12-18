# 03 — UI Specification

## 1. Visual era: Big Sur → Sequoia, not Liquid Glass

The reference is macOS **11 Big Sur through 15 Sequoia** (2020–2024). This is a hard constraint, not a starting point.

**In:**
- Full-height sidebar spanning from under the traff-light controls to the window bottom, with a translucent material behind it.
- Unified toolbar merged into the title bar; no separate title strip; toolbar items are borderless glyph buttons.
- Selection as a filled rounded rectangle (radius 6) inset from the sidebar edges.
- Window corner radius 10, drop shadow with a hairline border.
- Vibrancy expressed as **layered translucency**: a blurred backdrop, a translucent tint layer, and a subtle noise/dither layer. Content behind is desaturated and blurred, not refracted.
- Flat filled symbol glyphs, coloured per mailbox type.
- Spring-based motion for sheets, popovers, and disclosure.

**Out — rejected by default:**
- Refractive glass, specular highlights, edge light-bending, or any material that appears to have thickness and optical properties.
- The macOS 26 control geometry: pill-shaped floating toolbars, detached rounded control clusters, edge-to-edge content flowing under translucent chrome.
- Concentric-radius layout rules derived from the Tahoe design system.
- Dynamic tinting driven by wallpaper or content colour sampling.

Any design proposal that introduces the above is rejected unless it comes with an explicit, recorded decision to change the target era (which would be an ADR, not a design review comment).

## 2. Design tokens

All values live in one token file (`apps/ui-next/src/tokens.css`) and are the only source of colour, spacing, radius, and timing. Components never hardcode values.

### 2.1 Colour

Semantic tokens only, in **three viewing modes**: Light, Dark, and OLED. The palette below is the Lm-mail palette — chosen to sit in the same family as the reference without sampling it.

| Token | Light | Dark | OLED | Use |
| --- | --- | --- | --- | --- |
| `bg.window` | `#ECECEC` | `#1E1E1E` | `#000000` | Window base beneath materials |
| `bg.content` | `#FFFFFF` | `#1C1C1E` | `#000000` | Message list, reading pane, calendar canvas |
| `bg.sidebar` | `rgba(246,246,246,0.72)` | `rgba(38,38,40,0.72)` | `#000000` (opaque) | Sidebar material |
| `bg.raised` | `#FFFFFF` | `#2C2C2E` | `#0E0E10` | Popovers, sheets, menus |
| `fill.selected` | `#3478F6` | `#3478F6` | `#4C8DFF` | Focused selection |
| `fill.selected.inactive` | `#D4D4D6` | `#3A3A3C` | `#1C1C1E` | Selection when the pane lacks focus |
| `fill.hover` | `rgba(0,0,0,0.045)` | `rgba(255,255,255,0.06)` | `rgba(255,255,255,0.08)` | Row hover |
| `text.primary` | `#000000` | `#FFFFFF` | `#E8E8EA` | Subject, sender, body |
| `text.secondary` | `rgba(0,0,0,0.55)` | `rgba(255,255,255,0.55)` | `rgba(232,232,234,0.60)` | Preview, dates, counts |
| `text.tertiary` | `rgba(0,0,0,0.30)` | `rgba(255,255,255,0.30)` | `rgba(232,232,234,0.36)` | Placeholders, disabled |
| `separator` | `rgba(0,0,0,0.10)` | `rgba(255,255,255,0.10)` | `rgba(255,255,255,0.16)` | Hairlines |
| `accent` | user-selected, default `#3478F6` | same | brightened variant | Buttons, focus rings, links |
| `unread.dot` | `#3478F6` | `#3478F6` | `#4C8DFF` | Unread indicator |

#### OLED mode is not "darker dark"

On an OLED panel a `#000000` pixel is switched off. That is the entire point of the mode — power saving and true contrast — and it drives four rules that make OLED genuinely different from Dark rather than a tinted copy:

1. **True black, or it is pointless.** `bg.window` and `bg.content` must be exactly `#000000`. `#0A0A0A` looks nearly identical and saves essentially nothing, because the pixel is still lit. Any proposal that softens the black to "reduce harshness" has removed the feature.
2. **Never pure white text.** `#FFFFFF` on `#000000` produces halation — the bloom around glyphs on OLED, worsened by PWM dimming — and is fatiguing at length in a text-dense app. `text.primary` is `#E8E8EA`, which measures 17.2:1 against black: far above the WCAG AA requirement while avoiding the artefact.
3. **Translucency is dropped, not reduced.** Blurring a backdrop into a black surface yields black. The sidebar's vibrancy is replaced by an opaque fill plus a slightly stronger hairline, which also removes a per-frame `backdrop-filter` pass — OLED mode is the cheapest mode to render, not the most expensive.
4. **Separators and accents are lifted.** Low-alpha whites band visibly against true black, so `separator` rises from `0.10` to `0.16` alpha, and the accent brightens to `#4C8DFF` to avoid chromatic fringing at glyph edges on subpixel-rendered OLED.

A known OLED artefact this cannot fix: **near-black smearing** during fast scrolling, where dark greys transition slowly. It is a panel property, not a rendering bug. The mitigation is design-side — avoid large low-luminance gradients in scrolling regions, which the message list already does.

#### Selecting a mode

`prefers-color-scheme` only distinguishes light from dark, so OLED is an application-level choice layered on the dark branch. The setting is therefore two controls, not four:

```
Appearance:  ( ) Light   ( ) Dark   (•) Match system
Dark variant: ( ) Dark   (•) OLED          ← applies to Dark and to Match system
```

Both controls live in **Settings → Appearance** ([§11](#11-settings)), reachable from the menu bar, the toolbar gear, or `⌘,` / `Ctrl+,`.

**There is no appearance toggle in the toolbar, the sidebar, or any other chrome.** This is a deliberate reversal of an earlier draft of [§3.3](#33-toolbar), which put one in the toolbar's right group. Appearance is a set-once preference: a user picks a mode when they install the app and revisits it perhaps twice a year, usually because they changed monitors. A control that permanently occupies the toolbar to serve that is spending the most valuable pixels in the window on nothing, and it invites the failure mode where the mode gets flipped by a mis-click — which, in an app you keep open all day, is a jarring full-window repaint. The reference client does not put one there either.

Implementation is a `data-theme="light|dark|oled"` attribute on the root element. Under *Match system* the renderer resolves `prefers-color-scheme` and substitutes the user's dark variant. Switching is instantaneous and never re-renders message content — themes are token swaps, and the isolated message frame gets its own token set injected rather than being reloaded.

**Flag colours** (7, fixed): red `#FF3B30`, orange `#FF9500`, yellow `#FFCC00`, green `#34C759`, blue `#007AFF`, purple `#AF52DE`, grey `#8E8E93`.

Every foreground/background pair ships with a computed contrast ratio in the token file and a test that fails the build below WCAG 2.2 AA (4.5:1 body, 3:1 large text and UI components) **in all three modes** — NFR-7. Adding a mode means adding a column to that test, not an exemption from it.

### 2.2 Type

Bundled **Inter** (body/UI) and **Inter Display** (≥20 px), with `system-ui, sans-serif` fallback. `Inter` has the `cv05`/`cv08` character variants enabled for a closer feel to the reference at small sizes.

| Role | Size / line-height / weight |
| --- | --- |
| Sidebar item | 13 / 18 / 500 |
| Sidebar section header | 11 / 14 / 600, uppercase, `text.secondary`, tracking +0.4 |
| List sender | 13 / 17 / 600 |
| List subject | 13 / 17 / 400 |
| List preview | 12 / 16 / 400, `text.secondary` |
| List date | 11 / 14 / 400, `text.secondary` |
| Reading header (subject) | 17 / 22 / 600 |
| Body | 14 / 21 / 400 |
| Compose body | 14 / 21 / 400 |
| Calendar event chip | 11 / 13 / 500 |
| Calendar hour label | 10 / 12 / 400, `text.secondary` |

Message body rendering respects the sender's HTML but clamps font sizes to 10–32 px to prevent layout attacks.

**Sizes above are ratios, expressed relative to a 16 px base.** 13 px is 0.8125 rem, 11 px is 0.6875 rem, and so on — the proportions in this table are the design, the absolute size belongs to the user. §15 requires the UI to reflow from 100% to 200% text scale, and a px scale cannot: it simply ignores the setting. Row and chrome heights are **minimums** for the same reason, or scaled text clips inside a box sized for the unscaled kind.

Measured before the change: 30 px-based font declarations, 0 relative, and doubling the root font size moved nothing. After: body 13 → 26 px at 200%, sidebar rows 24 → 36 px, nothing clipped. Asserted by the self-test.

### 2.3 Metrics and motion

| Token | Value |
| --- | --- |
| `radius.window` | 10 px |
| `radius.selection` | 6 px |
| `radius.popover` | 10 px |
| `radius.control` | 6 px |
| `space.1 … space.6` | 4, 8, 12, 16, 24, 32 px |
| `sidebar.width` | 220 px default, 180–400 draggable |
| `list.width` | 320 px default, 260–600 draggable |
| `row.height.compact` | 28 px (0 preview lines) |
| `row.height.default` | 68 px (2 preview lines) |
| `toolbar.height` | 52 px |
| `motion.fast` | 120 ms, `cubic-bezier(0.4, 0, 0.2, 1)` |
| `motion.standard` | 200 ms, same curve |
| `motion.spring` | `spring(1, 180, 22, 0)` — popovers, sheets, disclosure |
| `motion.sheet` | 320 ms spring, translate + fade |

Under `prefers-reduced-motion: reduce`, all transforms become opacity-only crossfades at `motion.fast`, and the spring is replaced by a linear ease.

## 3. Window and chrome

### 3.1 Structure

```
┌────────────────────────────────────────────────────────────────────────────┐
│ Lm-mail  File  Edit  View  Mailbox  Message  Format  Window  Help     ⌄ ⌃ ✕ │  menu bar (26)
├────────────────────────────────────────────────────────────────────────────┤
│       [◫] [⟳] [🗑] [↩] [↪] [⚑]        [ 🔍 Search ]      [✎] [⌘] [⚙]      │  toolbar (52)
├──────────────┬──────────────────────┬──────────────────────────────────────┤
│              │                      │                                      │
│  SIDEBAR     │   MESSAGE LIST       │   READING PANE                       │
│  (220)       │   (320)              │   (flex)                             │
│              │                      │                                      │
│  Favourites  │  ┌────────────────┐  │  ┌────────────────────────────────┐  │
│   Inbox   12 │  │ ● Sender    2:14│  │  │ Subject                        │  │
│   VIP      3 │  │   Subject       │  │  │ From · To · Date         [⌄]   │  │
│   Flagged    │  │   Preview text… │  │  ├────────────────────────────────┤  │
│   Drafts     │  ├────────────────┤  │  │                                │  │
│   Sent       │  │   Sender   Mon  │  │  │  message body (isolated frame) │  │
│              │  │   Subject       │  │  │                                │  │
│  Smart       │  │   Preview text… │  │  │                                │  │
│   Unread   8 │  └────────────────┘  │  └────────────────────────────────┘  │
│   Today      │                      │                                      │
│              │                      │                                      │
│  ▾ Work      │                      │                                      │
│   Inbox      │                      │                                      │
│   Archive    │                      │                                      │
├──────────────┴──────────────────────┴──────────────────────────────────────┤
│ 1,204 messages, 12 unread                          ⟳ Updated just now       │  status (24)
└────────────────────────────────────────────────────────────────────────────┘
```

**Window controls and the drag region are both the app's responsibility, and neither is optional.** Tauri decorations are off so the sidebar material can run to the window edge — which removes the title bar the window manager would otherwise have drawn, and with it *both* the buttons and the only surface the user can drag. Supplying one without the other produces a window that cannot be moved. That shipped once (see [the M0 spike](spike/real-desktop.md#5-the-window-could-not-be-moved-minimised-maximised-or-closed--fixed-)).

1. **Drag region.** The menu-bar and toolbar rows carry `data-tauri-drag-region`; the interactive children inside them do not, which is the whole mechanism — Tauri begins a drag only when the event target itself carries the attribute. Double-clicking either row zooms.
2. **Window controls** sit at the trailing end of the **menu-bar row**, not the toolbar. They are drawn in the host desktop's idiom — Breeze-shaped glyphs on KDE rather than macOS traffic lights — because controls that look unlike every other window in the session are the same familiarity trap as placing them on the left by fiat. This is a deliberate departure from the reference, and one of the few.
3. **Side and order come from the window manager at runtime**, read from its own configuration (`kwinrc`'s `ButtonsOnLeft`/`ButtonsOnRight`, GNOME's `button-layout` gsetting) rather than inferred from `XDG_CURRENT_DESKTOP` — a KDE user who has moved their buttons to the left is still a KDE user. Falls back to `minimise, maximise, close` on the right, the near-universal Linux default.
4. **The desktop decides placement; the app guarantees capability.** The set is always **all three** controls, whatever the window manager's layout asks for. This is not a liberty taken with the desktop's preference — it is forced by rule 2. Modern GNOME defaults to `appmenu:close`, which is correct advice for an app whose titlebar the WM draws, and wrong here: with decorations off there *is* no titlebar, so a control this app does not draw is not a control located elsewhere, it is a capability the window does not have. Controls the desktop omits are appended in the conventional order, so a layout that asks for `close` first still gets `close` first. Found on `linuxmintd/mint22-amd64`, which ships the GNOME schema — [spike Finding 13](spike/README.md).
5. **Hiding the menu bar (§3.2) must not hide the window controls.** They move to the toolbar row instead. A toggle that can remove the only way to close the window is a bug, not a preference — the same rule §3.2 already applies to Settings.

### 3.2 Menu bar

**The app draws its own menu bar, inside the window, and it is on by default.**

This is the single largest structural departure from the reference, and it is forced by the platform. macOS has exactly one menu bar, owned by the system, at the top of the screen; every Mac app puts its menus there and none of them draws its own. Linux has no such thing to put them in. KDE Plasma ships no global menu by default — it is an opt-in panel widget most users never add — and GNOME has no application menu bar at all. An app that assumes the macOS arrangement on Linux ships with File, Edit, and View simply missing.

Menu titles, matching the reference's structure so the muscle memory transfers:

```
Lm-mail   File   Edit   View   Mailbox   Message   Format   Window   Help
```

The first menu carries **About**, **Settings…** (`Ctrl+,`), and **Quit** — the macOS application-menu convention rather than the GTK *Edit → Preferences* one, because the whole premise of this app is that the reference's layout is the one being reproduced. `Ctrl+,` is bound regardless, since that is the cross-desktop shortcut users will try.

**Toggling it off** — *Settings → General → Show menu bar in window*, also `View → Show Menu Bar` — exists for users who want maximum vertical space in a list-dense app.

⚠️ **It does not currently serve the KDE global-menu case, and cannot.** An earlier draft of this section justified the toggle partly by "KDE users who have added the global-menu widget and would otherwise get the menus twice". Measured on a live Plasma 6.7.3 session, that premise is false: the app owns no D-Bus name and exports neither `com.canonical.dbusmenu` nor `org.gtk.Menus`, because its menus are HTML drawn inside the webview and were never GTK menus to export. The global menu is fed by exported menu models, so **the menus cannot appear twice — they cannot appear in the global menu at all.**

The real consequence runs the other way. A KDE user with the Global Menu widget gets an *empty* global menu when Lm-mail is focused, and if they then switch off the in-window bar — the very thing this toggle appears to invite them to do — they have **no menus anywhere**. Rules 1 and 2 below keep that from stranding them, which is exactly why those rules exist, but the toggle should not advertise a global-menu integration that does not exist. Making it real means exporting a DBusMenu from the Rust side and keeping it in sync with the HTML bar; that is M0-or-later work, not a spike concern.

Hiding a menu bar is how applications strand people, so two rules apply:

1. **Settings is never only in the menu bar.** The toolbar gear and `Ctrl+,` both reach it, so the setting that hides the menus can always be found again. A toggle that can hide its own undo is a bug, not a preference.
2. **Nothing is menu-bar-only.** Every command in the menus is reachable from the toolbar, a context menu, or a keyboard shortcut. The menu bar is a discovery surface and an accessibility surface, never the sole path to a capability.

The bar uses the same `bg.chrome` material as the toolbar, 26 px tall, with a 12.5 px type size — one step down from body text, matching how platform menu bars read as chrome rather than content.

### 3.3 Toolbar

Left group: sidebar toggle, refresh (spins during sync), delete, archive, reply, reply-all, forward, flag.
Centre: search field, 320 px, expanding to 480 px on focus.
Right group: compose (accent-filled), assistant, settings.

The right group ends in **settings**, not an appearance toggle. An earlier draft of this section put a light/dark control there; [§2.1](#selecting-a-mode) explains why it was removed and why appearance belongs in Settings only.

Toolbar items are borderless 28×28 glyph buttons with a 6 px hover fill. Disabled items are `text.tertiary`, never hidden — a toolbar whose contents move is a toolbar you cannot learn.

Glyphs are **inline SVG, not an icon font.** The AppImage cannot assume the host has any particular font, and a missing glyph font renders as tofu boxes rather than degrading — which is precisely what the first spike screenshot showed before the icons were redrawn as paths.

### 3.4 Layout modes

- **Classic (default)** — the three-column layout above.
- **Wide/vertical** — sidebar, then list above reading pane. Toggled from View, remembered per window.
- **List-only** — reading pane collapsed; Return opens a message in its own window.

All three are implemented in the M0 spike and covered by the self-test, which asserts the column count per mode and that the reading pane is actually hidden in list-only — a menu that offers a layout it cannot enter is the defect [§3.1](#31-structure) already had with the window controls.

Pane widths persist per layout mode. `⌥` + drag on a divider resets it to default.

## 4. Sidebar

**Sections:** Favourites (user-pinned, drag-reorderable), Smart Mailboxes, then one section per account, then **On My Computer** (local mailboxes — the reference says "On My Mac", which this app cannot honestly claim).

**Item anatomy:** 24 px row; 16 px coloured glyph; label; right-aligned count. Unread counts in `text.secondary`; if the mailbox contains VIP unread, the count takes `accent`.

**Behaviours:**
- Hover reveals a disclosure triangle for containers; the triangle does not occupy space when absent.
- Drop target: dragging messages onto a mailbox moves them; holding over a collapsed container for 600 ms springs it open.
- Right-click menu: Get Info, Rebuild, Mark All as Read, Export Mailbox, Edit Smart Mailbox, Remove.
- Account rows show a status dot: syncing (pulsing accent), error (red), offline (grey outline), idle (calm accent). Clicking the error dot opens the account's error detail, not settings.
  - **Amended 2026-08-21, when `sync:progress` landed.** This list named three states and the dot could only ever be driven by durable account state, so a healthy account was *always* "syncing" and **the pulse never stopped** — an animation that is always running says nothing. `idle` is the resting state, and `syncing` now means a pass is actually in flight. ⚠ The two differ in opacity as well as in motion, because `prefers-reduced-motion` switches the animation off and two states that look identical under it are one state.
  - **The circuit breaker's backoff (02 §8) is surfaced here as quiet text on the account row, not as the dot.** ⚠ Deliberately not the red dot: it is reserved for the state that needs the user, and a network blip that trips three passes must not present as a revoked credential. The step is shown, never a countdown — the remaining time is stale before it renders, because nothing re-emits while the loop is asleep.
- Collapsing the sidebar (`⌥⌘S`, the toolbar button, or *View ▸ Show Sidebar*) takes it to 0 width; the message list and reading pane take the space.

  ⚠️ **The collapse is currently instant, not animated.** Two animated approaches were built and measured against a browser newer than the one that ships: transitioning `grid-template-columns` left the computed value pinned at its start for the whole transition, so nothing moved; sizing the column `auto` and animating the aside's own `width` made the track stop tracking the declared width and collapse to the scrollbar even when open. An explicit track variable is predictable in both states, and correctness in the target engine (WebKitGTK 2.50, older than the one that failed the other two) is worth more here than the transition. Revisit with `@property` for an animatable custom property once the engine floor allows.

  No **floating reveal button** is drawn: the toolbar's sidebar button is always visible and already is the reveal affordance, so a second one would be duplicate chrome. That button, the menu item and the shortcut all toggle the same state.

**Unified mailboxes.** Named as the reference names them — **All Inboxes**, **All Drafts**, **All Sent** — not "Unified Inbox". Each is a real virtual mailbox, not a smart mailbox: it supports the same operations and discloses per-account sub-rows.

**Disclosure never changes selection.** Expanding All Inboxes to see what it aggregates is not the same as leaving it, so the chevron toggles and the selected mailbox stays selected. The chevron rotates rather than swapping glyph, so the motion reads as "this opened" rather than "this is now a different control".

**Account sections collapse**, and a collapsed one shows the account's aggregate unread count in its header. Without that, collapsing an account hides the single number that would tell you to open it again — which makes collapsing a way to lose mail rather than a way to tidy up.

## 5. Message list

Virtualised (TanStack Virtual) with fixed row heights per density so scroll position math is exact. A 200k-row mailbox renders ~30 DOM rows.

**Row (default density, 68 px):**
```
┌──────────────────────────────────────────────────────────┐
│ ●  Alex Rivera                              2:14 PM  ⚑ ▸ │
│    Re: Q3 planning deck                                  │
│    Thanks — I moved the section on retention up front…   │
└──────────────────────────────────────────────────────────┘
  ↑                                                 ↑    ↑
  unread dot                                     flag  thread count
```

- Unread: 8 px `accent` dot in a 20 px gutter. Read messages leave the gutter empty (no ghost).
- Threaded: the row shows the latest message; a count chevron on the right expands children inline, indented 20 px, with a hairline connector.
- Date: relative for today ("2:14 PM"), weekday within 7 days ("Mon"), then `d MMM`, then `d MMM yyyy`.
- Attachment indicator: paperclip after subject.
- Multi-select: `⇧` range, `⌘` toggle. Selection of >1 replaces the reading pane with a count and bulk-action panel.
- Swipe-equivalents on trackpad: two-finger swipe left reveals Archive/Delete, right reveals Mark Unread/Flag, with rubber-band resistance and a commit threshold at 40% of row width.

**Sort and group** live in a list header that is **off by default and shown from View → Show Sort Bar** — not in a persistent bar, and ⚠️ **not on hover**, which is what this said until 2026-08-13.

The hover version was implemented as `display: none` → `display: flex` on `.list:hover`, so the header **entered the layout** and pushed every row down ~26 px the moment the pointer crossed the list, then back on the way out. A row that moves under the cursor turns a click into a click on a different message, so this was a correctness bug wearing a cosmetic one's clothes. Reported by the owner; the matrix runs headless and never moves a pointer, so no check could have found it.

Nothing was lost by making it explicit: every control in the bar — the three sort keys and Group by Thread — is **already in the View menu**, so the bar was always a shortcut rather than the only route. A required check asserts the bar is hidden by default, appears when asked, and that **no stylesheet rule reveals it on hover** — the last of those because JS cannot simulate `:hover`, so absence of the rule is the only thing testable from inside the page.

**Empty states** are specific: "No messages" differs from "No results for 'quarterly'" differs from "Mailbox not synced yet — syncing now" with a progress affordance.

## 6. Reading pane

**Header:** subject at 17/600; then a single line of `From` with avatar, expandable via a chevron into full `To`/`Cc`/`Bcc`/`Date`/`Security`. Collapsed by default — the reference behaviour, and it keeps the body above the fold.

**Addresses.** *Settings → General → Show email addresses in the reading pane* renders each party as `Alex Rivera (ar@me.com)`, in both the `From` line and `To`/`Cc`. Off by default, matching the reference, which shows display names alone.

This is a security control, not a formatting preference. The display name is chosen by the sender and costs nothing to forge; the address is the part that has to be right, and a reader who wants to check it should not have to open a menu to do it. Two rules follow: the address is rendered quieter than the name it qualifies, because it is there to be checked rather than read; and it is omitted when it merely repeats the display name, so a sender called `billing@example.com` does not render as `billing@example.com (billing@example.com)`.

Display names and addresses are attacker-controlled strings placed next to trusted chrome, so they are escaped at the render boundary and the self-test asserts it.

**Security row** appears only when relevant: signature validity (S/MIME or PGP), encryption state, and a "Blocked N remote images" notice with `Load` / `Always load from Alex Rivera`.

**Body** renders in the isolated frame described in [02 §6](02-architecture.md#6-message-rendering-isolation). Plain-text bodies are rendered natively (not through the frame) with linkification and quote-level folding: quoted blocks past depth 1 collapse to a `⋯` chip that expands in place.

**Attachments** render as a chip strip below the body: type glyph, filename, size, with Quick Look (space bar) opening a preview overlay for images, PDFs, and text.

**Thread view:** when a conversation is open, prior messages appear as collapsed 28 px summary rows above the current one, expanding in place on click. The reading pane never becomes a scroll of full bodies by default.

**Invitations** (iMIP) render above the body as a card: title, time, location, organiser, attendee list with response states, an availability strip showing conflicts from the local calendar, and Accept / Maybe / Decline buttons. Responding writes the event, sends the REPLY, and collapses the card to a status line.

## 7. Compose window

A separate window (not a sheet), because the reference behaviour is that composing does not block reading.

```
┌──────────────────────────────────────────────────────────┐
│ ●●●                                    [🖇] [⚿] [▶ Send] │
├──────────────────────────────────────────────────────────┤
│ From:    Alex <alex@example.com>                    [⌄]  │
│ To:      ⟨Sam Okafor ⓧ⟩ ⟨finance@… ⓧ⟩ |                  │
│ Subject: Q3 planning deck                                │
├──────────────────────────────────────────────────────────┤
│                                                          │
│  body                                                    │
│                                                          │
├──────────────────────────────────────────────────────────┤
│  [B] [I] [U] [≡] [🔗] [Aa]        Draft saved 12:04      │
└──────────────────────────────────────────────────────────┘
```

- Recipients are token pills with inline validity state; an unresolvable address is amber, not blocking.
- Autocomplete ranks CardDAV contacts and previous recipients together, deduplicated by address, showing source on the right.
- The formatting bar is hidden in plain-text mode rather than disabled.
- Send is the only filled button in the window.
- Attachment drop anywhere in the window body.
- Safety checks (FR-3.8) fire on Send and present as a compact confirm sheet, never as a modal that loses the draft.

## 8. Calendar

A distinct top-level mode in the same window, switched via `⌘1` / `⌘2` or the sidebar's mode switcher — not a separate application.

### 8.1 Layout

```
┌────────────────────────────────────────────────────────────────────────────┐
│ ●●●  [◫]  [ Day  Week  Month  Year ]   ‹ Today ›     [🔍]  [+]             │
├──────────────┬─────────────────────────────────────────────────────────────┤
│  ‹ Aug 2026 ›│  Mon 10   Tue 11   Wed 12   Thu 13   Fri 14                 │
│  M T W T F S │ ─────────────────────────────────────────────────────────── │
│        1 2 3 │ all-day │ ▓ Team offsite ▓▓▓▓▓▓▓▓▓▓                          │
│  4 5 6 7 8 9 │ ─────────────────────────────────────────────────────────── │
│ ...          │  9 AM   │        │ ▓ Standup                                │
│              │ 10 AM   │ ▓ 1:1  │                                          │
│  CALENDARS   │ 11 AM   │        │           ▓ Design review                │
│  ☑ Work      │ 12 PM   │        │                                          │
│  ☑ Personal  │  1 PM   │ ▓ Lunch w/ Sam                                    │
│  ☐ Holidays  │  2 PM   │        │                                          │
└──────────────┴─────────────────────────────────────────────────────────────┘
```

- Mini-calendar with the current month; drag across it to select a range and jump.
- Calendar list with colour swatches and checkboxes; unchecking hides without unsubscribing.
- The current-time indicator is a 1 px accent line with a 6 px dot at the left edge, in Day and Week only.
- Events are rounded rectangles filled with the calendar colour at 22% alpha, a 3 px full-opacity left bar, and text in the colour's readable variant.
- Overlapping events lay out side by side with a 4 px gap; more than three concurrent collapse to "+N more" opening a popover list.

### 8.2 Event creation and the inspector

Creation paths, all equal-status:
1. Click-drag on the canvas → creates a block and opens the inspector anchored to it.
2. `⌘N` → opens the natural-language field.
3. `+` in the toolbar → same as `⌘N`.

**Natural-language entry** is a single-line field. As the user types, a live preview strip below shows the parse: **title**, *date*, *time*, *duration*, *location*, *attendees*, each as a chip the user can click to correct. Parsing is deterministic first (a grammar over date/time/duration/preposition patterns, ICU-aware, locale-driven); the LLM fallback (FR-7.6) engages only when the deterministic parser fails, is clearly labelled, and never fires automatically in `local-only` mode without a local model configured.

**The inspector is a popover**, anchored to the event, dismissed by Escape (revert) or Return/click-away (commit). It contains: title, location with autocomplete, all-day toggle, start/end with timezone, repeat, travel time, alert, calendar picker, invitees, URL, notes. Adding invitees expands an availability strip showing each attendee's free/busy where known.

Never a modal dialog. Editing an event must not stop the user from looking at the rest of their calendar.

**Recurring edits** prompt with three choices — This Event / This and Future / All Events — exactly once, as an inline confirm inside the popover.

## 9. Search

Focus with `⌘F` (in-message) or `⌘⌥F` (global). The global field:

1. On focus, it expands and shows scope chips: All Mailboxes / Current Mailbox / Current Account.
2. Typing shows a suggestion list grouped as **People**, **Subjects**, **Mailboxes**, **Attachments**, **Dates**.
3. Selecting a suggestion converts it to a **token pill** (`from: Alex Rivera`) that can be individually removed with `⌫` or its `ⓧ`.
4. Free text alongside tokens is full-text matched.
5. Results replace the message list; the sidebar shows a transient "Search Results" item. Saving it (`⌘⇧S`) creates a smart mailbox pre-filled with the same predicate.

**Built in the M0 spike:** the field is a real input, `field:value` converts to a removable token pill on space, free text applies alongside tokens, results replace the list, and the empty state names the query rather than saying "No results" — §5 is explicit that an empty mailbox and a search that matched nothing are different situations.

**~~Not built, and deliberately not half-built:~~ ALL FOUR ARE NOW BUILT.** This
paragraph listed scope chips (All Mailboxes / Current Mailbox / Current
Account), the grouped suggestion list, the transient "Search Results" sidebar
item, and saving a search as a smart mailbox, on the grounds that each "needs
real mailboxes behind it to mean anything". Real mailboxes arrived; the four
landed across 2026-08-21 and 2026-08-26, point 5 last. Struck through rather
than deleted, because the paragraph went on reading as true for days after the
first two shipped — which is the failure this file keeps having.

⚠ **Point 5's saved predicate is the SCOPED query string, not the token pills
alone.** The scope is a chip the user can set, so saving the unscoped form would
produce a smart mailbox that opens later showing mail they had just filtered
out. The cost, stated because it is a real one: a saved predicate can contain a
`mailbox:` term nobody typed.

⚠ **The predicate is stored as 04 §6.2 QUERY TEXT, not as 06 §3.7's JSON AST** —
see migration 0007 for the argument. Opening a saved search sends that text
straight to `search_messages` rather than re-deriving a query from it, so there
is one parse between a saved mailbox and SQL rather than two that can disagree.

⚠️ A filtered list keeps each message's **original index**. Selection, the reading pane and the bulk panel all key off it, so renumbering rows while filtering opens the wrong message — silently, and only while a filter is active. Asserted by the self-test.

**Semantic search** (FR-7.5) is an additional toggle in the search field — a `⌥` glyph labelled "Related" — that unions lexical results with embedding-nearest results using reciprocal-rank fusion. Off by default; results from semantic matching carry a subtle marker so the user knows why a non-matching message appeared.

## 10. Assistant surface

The assistant is a **right-hand inspector panel**, toggled with `⌘⌥A`, not a chat window and not a floating overlay. It is contextual: it operates on whatever is selected.

```
┌──────────────────────────────┐
│ Assistant            [⚙] [✕] │
├──────────────────────────────┤
│ Thread: Q3 planning deck     │
│ 8 messages · 4 participants  │
├──────────────────────────────┤
│  Summarise                   │
│  Draft a reply               │
│  Extract action items        │
│  Find related                │
│  Schedule a meeting          │
├──────────────────────────────┤
│  ▸ output streams here       │
│                              │
├──────────────────────────────┤
│  claude-opus-5  · 1.2k tok   │
│  ⓘ Sent to Anthropic         │
└──────────────────────────────┘
```

Rules for this surface:
- **The provenance line is not optional.** The footer always states which model ran and, for hosted providers, that data left the machine. In `local-only` mode it reads "Local · nothing left this machine."
- **Actions, not chat.** The primary affordances are named verbs. A free-text box exists below them but is secondary.
- **Output is inert.** Generated text is never applied automatically. "Draft a reply" opens a compose window pre-filled; it does not send. Extracted items go to a review list; they do not create anything.
- **Approval requests interrupt visibly.** When an automation needs confirmation, a card appears in the panel *and* a badge on the toolbar button, showing the exact tool, its arguments, and Approve/Deny/Always-allow-this-tool.
- **Cancel is always present** during generation, and cancelling aborts the request rather than hiding it.

## 11. Settings

A single window (a sheet on the main window, not a separate top-level app window), opened from **Lm-mail → Settings…**, the toolbar gear, or `⌘,` / `Ctrl+,`. Three entry points because [§3.2](#32-menu-bar) allows the menu bar to be hidden, and a preferences window you can lock yourself out of is a defect.

Panes, in order:

| Pane | Contents |
| --- | --- |
| **General** | Default account, check-for-mail interval, `Show menu bar in window` ([§3.2](#32-menu-bar)), startup behaviour, default layout mode |
| **Appearance** | Appearance (Light / Dark / Match system), Dark variant (Dark / OLED), accent colour, message-list density, `Dim images in dark modes` (FR-12.6) |
| **Accounts** | Per-account credentials, folder mapping, signature, sync window |
| **Composing** | Default format, quoting style, signature placement, spelling |
| **Rules** | Message rules and smart-mailbox definitions |
| **Assistant** | Provider selection, `local-only` mode, per-tool approval defaults, redaction policy ([07](07-llm-integration.md), [10 §6](10-security-privacy.md#6-llm-specific-privacy)) |
| **Extensions** | MCP servers: install, inspect declared tools, scope, enable/disable ([08](08-mcp-conformance.md)) |
| **Privacy** | Remote-image loading, read receipts, telemetry (off by default), diagnostics bundle |

Rules for this surface:

- **Every setting applies immediately.** No OK/Apply/Cancel. A preference that needs a confirm step is a preference whose effect you cannot see, which is a sign it belongs somewhere else.
- **Destructive settings confirm inline**, in place, naming what will happen — removing an account states how much local mail is deleted and offers to keep it.
- **No setting is the only way to do something.** Settings is where a choice is *made permanent*, not where a capability lives; anything you can do here you can do from a menu, a shortcut, or a context menu.
- **Search across panes** (`Ctrl+F` inside the window) matches setting labels and their help text, because eight panes is past the point where scanning works.

## 12. Keyboard map

Modifier convention: `⌘` maps to **`Ctrl` on KDE and `Super` everywhere else**, with the preference retained either way.

The split is forced by measurement, not taste. On a default Plasma session 71 `Meta+…` combinations are already bound, and **11 of the 30 bindings below collide** — including `⌘1`/`⌘2`, which are the Mail/Calendar switch and the most-used pair in the app, plus `⌘W` and `⌘Q`. These are *compositor grabs*: KWin takes them before any application sees them, and on Wayland the app cannot override or even observe them. Defaulting to `Super` on KDE therefore ships bindings that are **dead**, not merely contested — the measurement is in [the spike's real-desktop notes](spike/real-desktop.md#8-open-question-for-the-owner--super-on-plasma).

Elsewhere `Super` remains the default, because the macOS muscle memory is the point and GNOME's `Super` usage is lighter. The preference exists because that muscle memory is not universal.

### Global
| Keys | Action |
| --- | --- |
| `⌘N` | New message (Mail) / New event (Calendar) |
| `⌘1` / `⌘2` | Mail / Calendar mode |
| `⌘,` | Settings |
| `⌘F` | Find in message |
| `⌘⌥F` | Search all |
| `⌘⌥A` | Toggle assistant |
| `⌘⌥S` | Toggle sidebar |
| `⌘⇧N` | Get new mail (all accounts) |
| `⌘W` / `⌘Q` | Close window / Quit |

### Mail
| Keys | Action |
| --- | --- |
| `↑` `↓` | Previous / next message |
| `←` `→` | Collapse / expand thread |
| `Space` / `⇧Space` | Page down / up in message |
| `⌘R` | Reply |
| `⌘⇧R` | Reply all |
| `⌘⇧F` | Forward |
| `⌘⌫` | Delete |
| `⌘⇧U` | Toggle read/unread |
| `⌘⇧L` | Flag (repeat cycles colour) |
| `⌃⌘A` | Archive |
| `⌘⇧J` | Move to Junk |
| `⌘⌥↑` / `⌘⌥↓` | Previous / next unread |
| `⌘⇧D` | Send (in compose) |
| `⌘⇧S` | Save search as smart mailbox |
| `⌘[` / `⌘]` | Back / forward through viewed messages |

### Calendar
| Keys | Action |
| --- | --- |
| `⌘1`–`⌘4` (in Calendar mode) | Day / Week / Month / Year |
| `⌘T` | Go to today |
| `⌘⇧T` | Go to date… |
| `←` `→` | Previous / next period |
| `⌘I` | Show inspector for selection |
| `⌫` | Delete selected event |
| `⌘D` | Duplicate event |

Every action is discoverable in a menu with its shortcut shown, and the full map is printable from Help. No action is keyboard-only or mouse-only (NFR-7).

## 13. Notifications

Delivered through the XDG Desktop Portal, with a StatusNotifierItem tray icon showing unread count.

| Event | Default | Content |
| --- | --- | --- |
| New mail (VIP) | Notify | Sender, subject, first line; actions: Reply, Archive, Mark Read |
| New mail (other) | Badge only | — |
| Event alert | Notify | Title, time, location; actions: Snooze 5m, Open |
| Invitation received | Notify | Organiser, title, time; actions: Accept, Decline, Open |
| Send failure | Notify | Recipient, reason; action: Open Outbox |
| Approval required | Notify | Tool name and target; action: Review |
| Sync error (persistent) | Notify once, then sidebar only | Account, reason; action: Open settings |

Notification content is suppressed in a "hide previews" mode (metadata only), and all notification categories are individually configurable.

## 14. Onboarding

Four screens, skippable after the first:

1. **Add account** — one email field, autoconfiguration, OAuth in a system browser window. Manual entry behind "Set up manually".
2. **Choose look** — Light / Dark / OLED / Match system, accent colour, message list density. Live-previewed on sample data. OLED is offered with a one-line explanation of what it does (true black, saves power on OLED panels) rather than presented as a nameless third option.
3. **AI setup** — three cards: *Off* (default, pre-selected), *Local model* (shows detected hardware and a fit estimate before any download), *Hosted API* (provider, key entry, an explicit statement of what data would be sent). Nothing downloads or connects without a click.
4. **Import** — offer to import from Apple Mail export, Thunderbird profile, or skip.

The first sync runs behind the UI; the app is usable while it fills in, with a progress line in the status bar rather than a blocking spinner.

## 15. Accessibility

- **Keyboard:** every interactive element reachable by Tab in a logical order, and *operable* once reached — a `role="button"` that does nothing on Enter is worse than no role at all, because it tells assistive technology the control works. Activation is delegated from one handler rather than wired per control, so a control added later cannot forget. Focus ring is a 2 px `accent` outline with a 2 px offset on `:focus-visible`, never suppressed without an equivalent put back in its place (the search field suppresses its own and draws the ring on its container instead, because there the container is the control).
- **AT-SPI:** the webview exposes an accessibility tree via WebKit's ATK bridge. Every custom control has a role, name, and state; the virtualised list uses `role="grid"` with correct `aria-rowcount` so screen readers announce position in the true set, not the rendered window.
- **Contrast:** enforced at build time from tokens (§2.1).
- **Motion:** `prefers-reduced-motion` honoured throughout.
- **Text scaling:** the UI reflows correctly from 100% to 200% text scale; no fixed-height container clips scaled text.
- **High contrast:** a distinct token set triggered by `prefers-contrast: more`, removing translucency entirely (materials become solid) since vibrancy is a contrast hazard. OLED mode already satisfies most of this, but is not a substitute — it optimises for panel power, high-contrast mode optimises for legibility, and they disagree about text luminance.
- **Screen reader flows** for the four core tasks — triage, read, reply, accept an invitation — are tested with Orca as part of the release checklist.

## 16. Internationalisation

- Strings in Fluent (`.ftl`) with plural and gender support; no string concatenation in code.
- RTL: full logical-property layout (`margin-inline-start`, not `margin-left`); the sidebar mirrors, the message list mirrors, and the calendar week mirrors direction while preserving chronological left-to-right within an RTL locale per user preference.
- Dates, times, numbers, and collation via ICU, driven by the system locale with a per-app override. **Implemented for collation** as of 2026-08-12 — `lib/collate.ts` uses `Intl.Collator` against the bundled ICU, follows the resolved session locale, and refuses `C`/`POSIX` because its ordering is wrong in every language. The per-app override exists as a seam; Settings does not write it yet. In the webview this is WebKit's ICU rather than `icu4x` — see [11 §2.1](11-packaging-appimage.md#21-bundled-vs-system).
- Message content direction detected per-message from the first strong directional character, applied to the render frame independently of UI direction.
