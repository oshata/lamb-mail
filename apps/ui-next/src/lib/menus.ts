import type { LayoutMode, SortKey } from "./types";

export type Theme = "light" | "dark" | "oled";
export type AppMode = "mail" | "calendar" | "contacts";

export type MenuItem =
  | {
      kind: "item";
      label: string;
      accel?: string;
      /** Present ⇒ the row draws a check gutter. `true` ⇒ the check is shown. */
      checked?: boolean;
      /** Why it is unavailable. Shown as a title; never left unexplained. */
      unavailable?: string;
      run?: () => void;
    }
  | { kind: "separator" };

export interface Menu {
  readonly title: string;
  readonly items: readonly MenuItem[];
}

export interface MenuState {
  readonly mode: AppMode;
  readonly layout: LayoutMode;
  readonly sidebar: boolean;
  readonly menubar: boolean;
  readonly sortbar: boolean;
  readonly addresses: boolean;
  readonly theme: Theme;
  readonly sort: SortKey;
  readonly grouped: boolean;
  readonly modifier: "ctrl" | "super";
}

export interface MenuActions {
  readonly setMode: (m: AppMode) => void;
  readonly setLayout: (m: LayoutMode) => void;
  readonly setSidebar: (on: boolean) => void;
  readonly setMenubar: (on: boolean) => void;
  readonly setSortbar: (on: boolean) => void;
  readonly setAddresses: (on: boolean) => void;
  readonly setTheme: (t: Theme) => void;
  readonly setSort: (k: SortKey) => void;
  readonly setGrouped: (on: boolean) => void;
  readonly openSettings: () => void;
  readonly openOnboarding: () => void;
  readonly openAbout: () => void;
  readonly openCompose: () => void;
  readonly syncNow?: () => void;
  readonly markAllRead?: () => void;
  readonly windowCommand: (a: "minimise" | "maximise" | "close") => void;
  readonly archiveSelected?: () => void;
  readonly deleteSelected?: () => void;
  readonly toggleReadSelected?: () => void;
  readonly toggleFlagSelected?: () => void;
  readonly markJunkSelected?: () => void;
  readonly markNotJunkSelected?: () => void;
  readonly applyRulesSelected?: () => void;
  readonly replySelected?: () => void;
  readonly replyAllSelected?: () => void;
  readonly forwardSelected?: () => void;
}

/** `⌘` is `Ctrl` on KDE and `Super` elsewhere — 03 §12. Rendered, not guessed. */
export const modLabel = (m: "ctrl" | "super"): string => (m === "ctrl" ? "Ctrl" : "Super");

/**
 * The menu tree, rebuilt from state on every render.
 *
 * **This is a function and must stay one.** As a module-level `const` array it
 * captured whatever the state happened to be at module evaluation, so every
 * checkmark in the app froze at its boot value — View ▸ Dark stayed ticked
 * after switching to Light, and the menus quietly became decoration. That bug
 * shipped in the spike and was found by hand, not by a check; there is now a
 * self-test case (`menu checkmarks track live state`) that fails if the
 * checkmarks stop tracking.
 *
 * Items that are not implemented carry `unavailable` with the reason rather
 * than being silently omitted or, worse, rendered as working. A menu that
 * offers Reply and does nothing is a lie; one that shows Reply greyed out with
 * "no mail backend yet" is a roadmap.
 */
export function buildMenus(s: MenuState, a: MenuActions): Menu[] {
  const mod = modLabel(s.modifier);
  const soon = "not implemented yet";
  const noMailbox = "select a mailbox first";

  return [
    {
      title: "Lamb Mail",
      items: [
        { kind: "item", label: "About Lamb Mail", run: a.openAbout },
        { kind: "separator" },
        { kind: "item", label: "Settings…", accel: `${mod}+,`, run: a.openSettings },
        { kind: "separator" },
        {
          kind: "item",
          label: "Quit Lamb Mail",
          accel: `${mod}+Q`,
          run: () => a.windowCommand("close"),
        },
      ],
    },
    {
      title: "File",
      items: [
        { kind: "item", label: "New Message", accel: `${mod}+N`, run: a.openCompose },
        { kind: "item", label: "Add Account…", run: a.openOnboarding },
        { kind: "separator" },
        {
          kind: "item",
          label: "Close Window",
          accel: `${mod}+W`,
          run: () => a.windowCommand("close"),
        },
      ],
    },
    {
      title: "Edit",
      items: [
        { kind: "item", label: "Undo", accel: `${mod}+Z`, unavailable: soon },
        { kind: "item", label: "Redo", accel: `${mod}+Shift+Z`, unavailable: soon },
        { kind: "separator" },
        { kind: "item", label: "Cut", accel: `${mod}+X`, unavailable: soon },
        { kind: "item", label: "Copy", accel: `${mod}+C`, unavailable: soon },
        { kind: "item", label: "Paste", accel: `${mod}+V`, unavailable: soon },
      ],
    },
    {
      title: "View",
      items: [
        {
          kind: "item",
          label: "Mail",
          accel: `${mod}+1`,
          checked: s.mode === "mail",
          run: () => a.setMode("mail"),
        },
        {
          kind: "item",
          label: "Calendar",
          accel: `${mod}+2`,
          checked: s.mode === "calendar",
          run: () => a.setMode("calendar"),
        },
        {
          kind: "item",
          label: "Contacts",
          accel: `${mod}+3`,
          checked: s.mode === "contacts",
          run: () => a.setMode("contacts"),
        },
        { kind: "separator" },
        {
          kind: "item",
          label: "Classic Layout",
          checked: s.layout === "classic",
          run: () => a.setLayout("classic"),
        },
        {
          kind: "item",
          label: "Wide Layout",
          checked: s.layout === "wide",
          run: () => a.setLayout("wide"),
        },
        {
          kind: "item",
          label: "List Only",
          checked: s.layout === "list",
          run: () => a.setLayout("list"),
        },
        { kind: "separator" },
        {
          kind: "item",
          label: "Show Sidebar",
          accel: `${mod}+Alt+S`,
          checked: s.sidebar,
          run: () => a.setSidebar(!s.sidebar),
        },
        {
          // 03 §3.2 rule 1: this can hide itself, so its undo lives elsewhere
          // too — the toolbar gear and the shortcut both reach Settings.
          kind: "item",
          label: "Show Menu Bar",
          checked: s.menubar,
          run: () => a.setMenubar(!s.menubar),
        },
        {
          // §5's sort/group bar. Off by default and reachable only from here:
          // it used to reveal itself on hover, which shifted every row in the
          // list by 26px as the pointer crossed it. Everything in the bar is
          // also in this menu, below — it is a shortcut, never the only route.
          kind: "item",
          label: "Show Sort Bar",
          checked: s.sortbar,
          run: () => a.setSortbar(!s.sortbar),
        },
        {
          kind: "item",
          label: "Show Email Addresses",
          checked: s.addresses,
          run: () => a.setAddresses(!s.addresses),
        },
        { kind: "separator" },
        { kind: "item", label: "Light", checked: s.theme === "light", run: () => a.setTheme("light") },
        { kind: "item", label: "Dark", checked: s.theme === "dark", run: () => a.setTheme("dark") },
        { kind: "item", label: "OLED", checked: s.theme === "oled", run: () => a.setTheme("oled") },
        { kind: "separator" },
        { kind: "item", label: "Sort by Date", checked: s.sort === "date", run: () => a.setSort("date") },
        { kind: "item", label: "Sort by Sender", checked: s.sort === "from", run: () => a.setSort("from") },
        {
          kind: "item",
          label: "Sort by Subject",
          checked: s.sort === "subject",
          run: () => a.setSort("subject"),
        },
        {
          kind: "item",
          label: "Group by Thread",
          checked: s.grouped,
          run: () => a.setGrouped(!s.grouped),
        },
      ],
    },
    {
      title: "Mailbox",
      items: [
        {
          kind: "item",
          label: "Get New Mail",
          accel: `${mod}+Shift+N`,
          ...(a.syncNow ? { run: a.syncNow } : { unavailable: "add a mail account first" }),
        },
        { kind: "separator" },
        {
          kind: "item",
          label: "Mark All as Read",
          ...(a.markAllRead ? { run: a.markAllRead } : { unavailable: noMailbox }),
        },
      ],
    },
    {
      title: "Message",
      items: [
        {
          kind: "item",
          label: "Reply",
          accel: `${mod}+R`,
          ...(a.replySelected ? { run: a.replySelected } : { unavailable: "select a single message" }),
        },
        {
          kind: "item",
          label: "Reply All",
          accel: `${mod}+Shift+R`,
          ...(a.replyAllSelected ? { run: a.replyAllSelected } : { unavailable: "select a single message" }),
        },
        {
          kind: "item",
          label: "Forward",
          accel: `${mod}+Shift+F`,
          ...(a.forwardSelected ? { run: a.forwardSelected } : { unavailable: "select a single message" }),
        },
        { kind: "separator" },
        {
          kind: "item",
          label: "Mark as Read / Unread",
          accel: `${mod}+Shift+U`,
          ...(a.toggleReadSelected ? { run: a.toggleReadSelected } : { unavailable: "select a message" }),
        },
        {
          kind: "item",
          label: "Flag / Unflag",
          accel: `${mod}+Shift+L`,
          ...(a.toggleFlagSelected ? { run: a.toggleFlagSelected } : { unavailable: "select a message" }),
        },
        { kind: "separator" },
        {
          kind: "item",
          label: "Archive",
          accel: s.modifier === "ctrl" ? "Ctrl+Alt+A" : "Ctrl+Super+A",
          ...(a.archiveSelected ? { run: a.archiveSelected } : { unavailable: "select a message" }),
        },
        {
          kind: "item",
          label: "Delete",
          accel: `${mod}+Backspace`,
          ...(a.deleteSelected ? { run: a.deleteSelected } : { unavailable: "select a message" }),
        },
        { kind: "separator" },
        {
          kind: "item",
          label: "Mark as Junk",
          ...(a.markJunkSelected ? { run: a.markJunkSelected } : { unavailable: "select a message" }),
        },
        {
          kind: "item",
          label: "Mark as Not Junk",
          ...(a.markNotJunkSelected
            ? { run: a.markNotJunkSelected }
            : { unavailable: "select a message" }),
        },
        {
          kind: "item",
          label: "Apply Rules",
          ...(a.applyRulesSelected
            ? { run: a.applyRulesSelected }
            : { unavailable: "select a message" }),
        },
      ],
    },
    {
      title: "Format",
      items: [{ kind: "item", label: "Bold", accel: `${mod}+B`, unavailable: "compose window only" }],
    },
    {
      title: "Window",
      items: [
        { kind: "item", label: "Minimise", accel: `${mod}+M`, run: () => a.windowCommand("minimise") },
        { kind: "item", label: "Zoom", run: () => a.windowCommand("maximise") },
      ],
    },
    {
      title: "Help",
      items: [{ kind: "item", label: "Lamb Mail Help", unavailable: soon }],
    },
  ];
}
