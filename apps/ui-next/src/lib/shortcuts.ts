/**
 * 03 §12's keyboard map, for the commands this shell actually has.
 *
 * The modifier is `Ctrl` on KDE and `Super` elsewhere, decided by the host
 * (`modifier_default`). `Super` maps to `event.metaKey` in the browser, which
 * is the same physical key macOS calls Command — so the muscle memory §12 is
 * built around survives.
 *
 * ⚠️ **On Plasma, many `Super` combinations never arrive at all.** KWin grabs
 * them at the compositor and on Wayland the app cannot observe, override, or
 * even detect the loss — the handler simply never fires. That is measured, not
 * assumed (spike real-desktop §8), and it is why the default differs by
 * desktop rather than being one value with a preference bolted on.
 *
 * `Ctrl+,` is bound **in addition**, always, per §3.2: it is the cross-desktop
 * convention for preferences, and Settings is the one thing that must never
 * become unreachable.
 */
export type Command =
  | "settings"
  | "compose"
  | "toggleSidebar"
  | "closeWindow"
  | "find"
  | "saveSearch"
  | "archive"
  | "delete"
  | "toggleRead"
  | "toggleFlag"
  | "reply"
  | "replyAll"
  | "forward"
  | "send"
  | "syncNow"
  | "modeMail"
  | "modeCalendar"
  | "modeContacts";

export interface Shortcut {
  readonly command: Command;
  /** For display and for tests; not parsed at runtime. */
  readonly label: string;
}

const isModifier = (e: KeyboardEvent, mod: "ctrl" | "super"): boolean =>
  mod === "ctrl" ? e.ctrlKey && !e.metaKey : e.metaKey && !e.ctrlKey;

/**
 * Returns the command a keystroke maps to, or `null`.
 *
 * Kept as a pure function of (event, modifier) so it can be tested without a
 * DOM and without synthesising trusted key events — the self-test asserts the
 * *mapping*, and separately asserts that the wired handler fires.
 */
export function matchShortcut(
  e: Pick<KeyboardEvent, "key" | "ctrlKey" | "metaKey" | "shiftKey" | "altKey">,
  mod: "ctrl" | "super",
): Command | null {
  const ev = e as KeyboardEvent;
  const primary = isModifier(ev, mod);

  // Always available, whatever the modifier preference says. A Settings
  // shortcut that moves when the preference moves is a Settings shortcut the
  // user cannot rely on to get back.
  if (e.key === "," && (primary || ev.ctrlKey)) return "settings";

  // 03 §12: `⌃⌘A` for Archive when `⌘` is Super (`Ctrl+Meta+A`).
  if (
    mod === "super" &&
    ev.ctrlKey &&
    ev.metaKey &&
    !e.altKey &&
    !e.shiftKey &&
    (e.key === "a" || e.key === "A")
  ) {
    return "archive";
  }

  if (!primary) return null;
  if (e.altKey && (e.key === "s" || e.key === "S")) return "toggleSidebar";
  if (mod === "ctrl" && e.altKey && !e.shiftKey && (e.key === "a" || e.key === "A")) {
    return "archive";
  }
  if (e.altKey) return null;

  switch (e.key) {
    case "n":
    case "N":
      return e.shiftKey ? "syncNow" : "compose";
    case "w":
    case "W":
      return "closeWindow";
    case "f":
    case "F":
      return e.shiftKey ? "forward" : "find";
    case "r":
    case "R":
      return e.shiftKey ? "replyAll" : "reply";
    case "d":
    case "D":
      return e.shiftKey ? "send" : null;
    case "Backspace":
      return e.shiftKey ? null : "delete";
    case "u":
    case "U":
      return e.shiftKey ? "toggleRead" : null;
    case "l":
    case "L":
      return e.shiftKey ? "toggleFlag" : null;
    // 03 §12's `⌘⇧S` — save the current search as a smart mailbox (§9 point 5).
    //
    // ⚠⚠ SHIFT IS REQUIRED, and the `⌥` branch above has already returned, so
    // this cannot swallow `⌥⌘S`. The two are one keycap apart and mean opposite
    // things — one hides the sidebar, the other writes a row into it — so a
    // mapping that confused them would be found by the user, not by a test.
    // ⚠ Both cases, because a shifted `s` arrives as `"S"`. Matching only the
    // lowercase form is a shortcut that never fires, and `matchShortcut` is
    // pure precisely so the self-test can assert this rather than assume it.
    case "1":
      return e.shiftKey ? null : "modeMail";
    case "2":
      return e.shiftKey ? null : "modeCalendar";
    case "3":
      return e.shiftKey ? null : "modeContacts";
    case "s":
    case "S":
      return e.shiftKey ? "saveSearch" : null;
    default:
      return null;
  }
}
