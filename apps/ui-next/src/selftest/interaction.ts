import { MESSAGES } from "../lib/messages";
import type { Case } from "./behaviour";

const q = (s: string) => document.querySelector(s);
const qa = (s: string) => [...document.querySelectorAll(s)];
const ids = () => qa(".msg").map((r) => Number((r as HTMLElement).dataset["i"]));
const selected = () =>
  qa('.msg[aria-selected="true"]').map((r) => Number((r as HTMLElement).dataset["i"]));

const frame = (w: Window) =>
  new Promise<void>((resolve) => {
    let done = false;
    const finish = () => { if (!done) { done = true; resolve(); } };
    w.requestAnimationFrame(() => w.requestAnimationFrame(finish));
    w.setTimeout(finish, 50);
  });

/**
 * Loads the compose document in an iframe.
 *
 * NOT `window.open`. With popups blocked — which is a real environment, and the
 * one this was developed against — `window.open` does not return null, it
 * NAVIGATES THE CURRENT TAB. The app under test disappeared mid-run and the
 * harness went with it, leaving the status bar on "checking…" with no verdict
 * and no error.
 *
 * An iframe exercises the same thing the check cares about: real compose-mode
 * detection from the query string, and the real component. Whether Tauri can
 * open a second WINDOW is a different claim, and the matrix asserts that
 * separately by requiring COMPOSE_WINDOW_READY from a genuine second webview.
 */
async function openComposeProbe(): Promise<Window | null> {
  const frameEl = document.createElement("iframe");
  frameEl.style.cssText = "position:fixed;left:-9999px;width:720px;height:560px;border:0";
  frameEl.src = `${location.pathname}?compose=1`;
  document.body.appendChild(frameEl);

  for (let i = 0; i < 40; i++) {
    const w = frameEl.contentWindow;
    if (w?.document?.querySelector("#compose")) {
      await frame(w);
      (w as unknown as { __probeFrame?: HTMLIFrameElement }).__probeFrame = frameEl;
      return w;
    }
    await new Promise((r) => setTimeout(r, 50));
  }
  frameEl.remove();
  return null;
}

function closeComposeProbe(w: Window): void {
  (w as unknown as { __probeFrame?: HTMLIFrameElement }).__probeFrame?.remove();
}

/**
 * Waits for a condition instead of for a duration.
 *
 * The fixed-interval version of this is what made the matrix flaky: it resolved
 * on whichever of two rAFs or a 50 ms timer came first, so a loaded container
 * read the DOM before React had committed. Polling a predicate is both more
 * reliable and faster in the common case — it returns on the first frame the
 * condition holds. The deadline is generous because a backgrounded tab clamps
 * `setTimeout` to roughly one second, which allows only a few polls.
 */
async function until(pred: () => boolean, ms = 5000): Promise<boolean> {
  const deadline = Date.now() + ms;
  while (Date.now() < deadline) {
    if (pred()) return true;
    await new Promise((r) => setTimeout(r, 16));
  }
  return pred();
}

const click = (el: Element | null | undefined): void => {
  (el as HTMLElement | null)?.dispatchEvent(
    new MouseEvent("click", { bubbles: true, cancelable: true }),
  );
};

const menuTitles = () => qa(".menubar .menu > .title") as HTMLElement[];

/**
 * Opens a menu, or throws saying which of the two failures happened.
 *
 * These are different faults and the distinction is the whole diagnostic value:
 * a missing title means the bar did not render, a title that will not open
 * means the handler is not wired. Returning `null` for both produced
 * `no View menu among [Lm-mail, File, Edit, View, …]` — an error that listed
 * the very item it claimed was absent, and sent me looking in the wrong place.
 */
const openMenu = async (name: string): Promise<HTMLElement> => {
  const title = menuTitles().find((t) => t.textContent?.trim() === name);
  if (!title) {
    throw new Error(
      `no "${name}" title in the menu bar — found [${menuTitles().map((t) => t.textContent?.trim()).join(", ")}]`,
    );
  }
  click(title);
  await until(() => q(".menu.open .dropdown") !== null);
  const drop = q(".menu.open .dropdown") as HTMLElement | null;
  if (!drop) {
    // Naming the likely cause, because it is nearly always this one outside
    // the AppImage: a hidden or backgrounded document clamps timers and stops
    // compositing, so the click lands but nothing settles inside the deadline.
    throw new Error(
      `"${name}" is present but did not open` +
        (document.visibilityState !== "visible"
          ? ` — document is ${document.visibilityState}, so this measures the tab, not the app`
          : " — the title is rendered but its handler did not fire"),
    );
  }
  return drop;
};
const closeMenus = async (): Promise<void> => {
  document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
  await until(() => q(".menu.open .dropdown") === null);
};
const itemNamed = (drop: HTMLElement, label: string): HTMLElement | undefined =>
  ([...drop.querySelectorAll(".mi")] as HTMLElement[]).find(
    (r) => r.querySelector(".mlabel")?.textContent?.trim() === label,
  );

export const INTERACTION_CASES: readonly Case[] = [
  {
    // The menu bar shipped as nine inert labels in the React build while the
    // self-test read 64/64, because nothing checked that the menus opened.
    // Parity by check count is not parity.
    name: "menu bar opens a dropdown and closes on Escape",
    required: true,
    run: async () => {
      const drop = await openMenu("View");
      try {
        const rows = drop.querySelectorAll(".mi").length;
        if (rows === 0) throw new Error("View menu opened but is empty");
        const title = menuTitles().find((t) => t.textContent?.trim() === "View");
        if (title?.getAttribute("aria-expanded") !== "true") {
          throw new Error("open menu does not report aria-expanded=true");
        }
        await closeMenus();
        if (q(".menu.open .dropdown")) throw new Error("Escape did not close the menu");
        return true;
      } finally { await closeMenus(); }
    },
  },
  {
    // The spike froze every checkmark at boot by building the menu tree as a
    // module-level const. It looked right until you changed something.
    name: "menu checkmarks track live state, not boot state",
    required: true,
    run: async (c) => {
      const before = c.snapshot().theme;
      try {
        await c.setTheme("dark");
        let drop = await openMenu("View");
        const darkTicked = itemNamed(drop, "Dark")?.getAttribute("aria-checked");
        const lightTicked = itemNamed(drop, "Light")?.getAttribute("aria-checked");
        await closeMenus();

        await c.setTheme("light");
        drop = await openMenu("View");
        const darkAfter = itemNamed(drop, "Dark")?.getAttribute("aria-checked");
        const lightAfter = itemNamed(drop, "Light")?.getAttribute("aria-checked");
        await closeMenus();

        if (darkTicked !== "true" || lightTicked !== "false") {
          throw new Error(`with theme=dark: Dark=${darkTicked} Light=${lightTicked}`);
        }
        if (darkAfter !== "false" || lightAfter !== "true") {
          throw new Error(`after switching to light: Dark=${darkAfter} Light=${lightAfter} — checkmarks are frozen`);
        }
        return true;
      } finally { await closeMenus(); await c.setTheme(before); }
    },
  },
  {
    name: "a menu item actually changes application state",
    required: true,
    run: async (c) => {
      const before = c.snapshot().layout;
      try {
        const drop = await openMenu("View");
        const row = itemNamed(drop, "Wide Layout");
        if (!row) throw new Error("no 'Wide Layout' row in View");
        click(row);
        const ok = await until(
          () => document.querySelector(".shell")?.getAttribute("data-layout") === "wide",
        );
        if (!ok) {
          throw new Error(
            `layout is ${document.querySelector(".shell")?.getAttribute("data-layout")} after choosing Wide`,
          );
        }
        if (q(".menu.open .dropdown")) throw new Error("menu stayed open after choosing an item");
        return true;
      } finally { await closeMenus(); await c.setLayout(before); }
    },
  },
  {
    // 03 §3.2 rule 1. `View ▸ Show Menu Bar` can hide the surface Settings
    // lives on, so a build where Settings is only in the menus has a
    // preference that hides its own undo.
    name: "Settings is reachable with the menu bar hidden (§3.2 rule 1)",
    required: true,
    run: async (c) => {
      const before = c.snapshot().menubar;
      try {
        await c.setMenubar(false);
        if (q(".menubar")) throw new Error("menu bar still rendered after being switched off");
        const gear = qa('.toolbar [aria-label="Settings"]')[0];
        if (!gear) throw new Error("no Settings control in the toolbar");
        click(gear);
        if (!(await until(() => q("#settings") !== null))) {
          throw new Error("the toolbar gear did not open Settings — hiding the bar strands the user");
        }
        const sheet = q("#settings")!;
        if (sheet.getAttribute("role") !== "dialog" || sheet.getAttribute("aria-modal") !== "true") {
          throw new Error("Settings is not exposed as a modal dialog");
        }
        document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
        if (!(await until(() => q("#settings") === null))) throw new Error("Escape did not close Settings");
        return true;
      } finally {
        document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
        await c.setMenubar(before);
      }
    },
  },
  {
    // A greyed row with no explanation reads as a bug. With one, it reads as a
    // roadmap — and this shell has a lot of them.
    name: "unavailable menu items explain why",
    required: false,
    run: async () => {
      try {
        let checked = 0;
        for (const name of ["Message", "Mailbox", "Help"]) {
          const drop = await openMenu(name);
          for (const row of [...drop.querySelectorAll(".mi.off")] as HTMLElement[]) {
            checked++;
            if (!row.getAttribute("title")) {
              throw new Error(`"${row.textContent?.trim()}" is disabled with no reason given`);
            }
            if (row.getAttribute("aria-disabled") !== "true") {
              throw new Error(`"${row.textContent?.trim()}" looks disabled but is not marked so`);
            }
          }
          await closeMenus();
        }
        if (checked === 0) throw new Error("no disabled rows found — check is not measuring anything");
        return true;
      } finally { await closeMenus(); }
    },
  },

  {
    name: "three layout modes (classic / wide / list-only)",
    required: true,
    run: async (c) => {
      const before = c.snapshot().layout;
      try {
        const cols = async (m: "classic" | "wide" | "list") => {
          await c.setLayout(m);
          return getComputedStyle(q(".panes")!).gridTemplateColumns.split(" ").length;
        };
        const classic = await cols("classic");
        const wide = await cols("wide");
        const list = await cols("list");
        const hidden = getComputedStyle(q(".reading")!).display === "none";
        await c.setLayout("classic");
        const shown = getComputedStyle(q(".reading")!).display !== "none";
        return classic === 3 && wide === 2 && list === 2 && hidden && shown;
      } finally { await c.setLayout(before); }
    },
  },
  {
    name: "sidebar collapses to zero width and restores",
    required: true,
    run: async (c) => {
      const before = c.snapshot().sidebar;
      try {
        await c.setSidebar(true);
        const openW = q(".sidebar")!.getBoundingClientRect().width;
        const openLeft = q(".list")!.getBoundingClientRect().left;
        await c.setSidebar(false);
        const shutW = q(".sidebar")!.getBoundingClientRect().width;
        const shutLeft = q(".list")!.getBoundingClientRect().left;
        return openW > 100 && shutW === 0 && shutLeft < openLeft;
      } finally { await c.setSidebar(before); }
    },
  },
  {
    name: "reading pane can show addresses beside names",
    required: true,
    run: async (c) => {
      const before = c.snapshot().addresses;
      try {
        await c.setAddresses(false);
        const off = q(".reading .who")!.textContent ?? "";
        await c.setAddresses(true);
        const on = q(".reading .who")!.textContent ?? "";
        const to = q(".reading .to")!.textContent ?? "";
        return !/\(.+@.+\)/.test(off) && /\(.+@.+\)/.test(on) && /\(.+@.+\)/.test(to);
      } finally { await c.setAddresses(before); }
    },
  },
  {
    name: "reading-pane header expands to To/Cc/Date/Security",
    required: true,
    run: async (c) => {
      const before = c.snapshot().headerOpen;
      try {
        await c.setHeaderOpen(false);
        const shut = qa(".reading .dlabel").length;
        const shutTop = q(".reading .body")!.getBoundingClientRect().top;
        await c.setHeaderOpen(true);
        const labels = qa(".reading .dlabel").map((e) => e.textContent);
        const openTop = q(".reading .body")!.getBoundingClientRect().top;
        return shut === 0 && labels.includes("To") && labels.includes("Date")
          && openTop > shutTop;
      } finally { await c.setHeaderOpen(before); }
    },
  },
  {
    name: "message list supports shift-range and ctrl-toggle selection",
    required: true,
    run: async (c) => {
      const before = c.snapshot().selection;
      try {
        const visible = ids();
        if (visible.length < 3) return false;
        await c.setSelection([visible[2]!]);
        const one = selected().length;
        await c.setSelection([visible[0]!, visible[1]!, visible[2]!]);
        const three = selected().length;
        await c.setSelection([visible[0]!, visible[1]!]);
        const two = selected().length;
        return one === 1 && three === 3 && two === 2;
      } finally { await c.setSelection(before); }
    },
  },
  {
    name: "multi-selection replaces the reading pane with a bulk panel",
    required: true,
    run: async (c) => {
      const before = c.snapshot().selection;
      try {
        const visible = ids();
        await c.setSelection([visible[0]!]);
        const singleHasBody = !!q(".reading .body");
        await c.setSelection(visible.slice(0, 3));
        const bulk = q(".reading .bulk-count");
        return singleHasBody && !q(".reading .body")
          && qa(".reading .bulk-btn").length >= 3
          && !!bulk && /3/.test(bulk.textContent ?? "");
      } finally { await c.setSelection(before); }
    },
  },
  {
    name: "search filters the list without renumbering messages",
    required: true,
    run: async (c) => {
      const before = c.snapshot().query;
      const beforeSel = c.snapshot().selection;
      try {
        await c.setQuery("invoice");
        const rows = qa(".msg");
        if (rows.length !== 1) return false;
        const idx = Number((rows[0] as HTMLElement).dataset["i"]);
        await c.setSelection([idx]);
        const shown = q(".reading h1")?.textContent;
        return idx !== 0 && shown === MESSAGES.find((m) => m.id === idx)!.subject;
      } finally { await c.setQuery(before); await c.setSelection(beforeSel); }
    },
  },
  {
    name: "empty search state names the query",
    required: true,
    run: async (c) => {
      const before = c.snapshot().query;
      try {
        await c.setQuery("zzzznomatch");
        const sub = q(".empty-sub");
        const title = q(".empty-title");
        // ⚠ The TITLE is asserted too, and that is the half that was missing.
        // §5 requires an empty mailbox and a search that matched nothing to
        // read differently; until 2026-08-19 both rendered "No results", and
        // this check passed anyway because it only looked at the subtitle.
        // The defect surfaced the moment the list read a real, empty store and
        // told the user their SEARCH had failed — naming a search they had not
        // typed.
        return (
          !!sub &&
          (sub.textContent ?? "").includes("zzzznomatch") &&
          (title?.textContent ?? "") === "No results"
        );
      } finally { await c.setQuery(before); }
    },
  },
  {
    name: "threads expand inline beneath their parent",
    required: true,
    run: async (c) => {
      const parent = MESSAGES.find((m) => (m.thread ?? 0) > 1);
      if (!parent) return false;
      const beforeSel = c.snapshot().selection;
      try {
        const shut = ids();
        await c.toggleThread(parent.id);
        const open = ids();
        const kids = open.filter((i) => MESSAGES.find((m) => m.id === i)?.parent === parent.id);
        const at = open.indexOf(parent.id);
        const contiguous = kids.every((k, n) => open[at + 1 + n] === k);
        const indented = kids.every((k) =>
          q(`.msg[data-i="${k}"]`)?.classList.contains("child"));
        const selUnchanged = selected().join() === beforeSel.join();
        await c.toggleThread(parent.id);
        return kids.length > 0 && shut.length < open.length
          && contiguous && indented && selUnchanged;
      } finally { await c.setSelection(beforeSel); }
    },
  },
  {
    name: "list sort and grouping reorder the list",
    required: true,
    run: async (c) => {
      const s = c.snapshot();
      try {
        // This check controls its own preconditions. It previously inherited
        // them, and that hid a real bug for eight of nine images: a leftover
        // search query makes thread children visible (search deliberately
        // bypasses collapse), so the list under test had five rows by accident.
        // With the query genuinely empty it has three, and on three rows two
        // sort keys coincided on one image — reported as "sorting is broken"
        // when the actual defect was collation. See lib/collate.ts.
        await c.setQuery({ tokens: [], text: "" });

        // Sorting is exercised with every message participating, rather than
        // on thread roots alone — a three-row sample is too small for "the
        // order changed" to mean much. Note that `grouped` controls nesting,
        // NOT visibility: a reply stays hidden until its thread is expanded,
        // so ungrouping alone does not reveal one.
        await c.setGrouped(false);
        let openedThread = false;
        if (ids().length < MESSAGES.length) {
          await c.toggleThread(0);
          openedThread = true;
        }
        const flat = ids().length;
        await c.setSort("date");
        const byDate = ids().join();
        await c.setSort("from");
        const byFrom = ids().join();
        await c.setSort("subject");
        const bySubject = ids().join();
        const indentedWhenFlat = qa(".msg.child").length;

        // The orders are the evidence, so they go in the failure. An empty
        // `detail` on this check cost a full rebuild-and-rerun to diagnose.
        if (flat !== MESSAGES.length) {
          throw new Error(`${flat} row(s) visible ungrouped, expected all ${MESSAGES.length}`);
        }
        if (byDate === byFrom || byFrom === bySubject) {
          throw new Error(`sort did not reorder: date=[${byDate}] from=[${byFrom}] subject=[${bySubject}]`);
        }
        if (indentedWhenFlat !== 0) {
          throw new Error(`${indentedWhenFlat} row(s) still indented after ungrouping`);
        }

        // Grouping must actually place replies under their parent, indented.
        await c.setGrouped(true);
        const indentedWhenGrouped = qa(".msg.child").length;
        if (indentedWhenGrouped === 0) {
          throw new Error(`grouping indented no rows out of ${ids().length} visible`);
        }
        if (openedThread) await c.toggleThread(0);
        return true;
      } finally {
        await c.setSort(s.sort);
        await c.setGrouped(s.grouped);
        await c.setQuery(s.query);
      }
    },
  },
  {
    name: "unified mailboxes disclose per-account children",
    required: true,
    run: async (c) => {
      try {
        const shut = qa(".sidebar .row.kid").length;
        await c.toggleDisclosure("All Inboxes");
        const open = qa(".sidebar .row.kid").length;
        return shut === 0 && open > 0;
      } finally { await c.toggleDisclosure("All Inboxes"); }
    },
  },
  {
    name: "collapsed account sections show an aggregate count",
    required: true,
    run: async (c) => {
      const shownWhenCollapsed = !!q('[data-sec="Personal"] .sec-count');
      await c.toggleSection("Personal");
      const hiddenWhenOpen = !q('[data-sec="Personal"] .sec-count');
      await c.toggleSection("Personal");
      return shownWhenCollapsed && hiddenWhenOpen;
    },
  },
  {
    name: "three viewing modes swap tokens (light/dark/OLED)",
    required: true,
    run: async (c) => {
      const before = c.snapshot().theme;
      try {
        const bg = async (m: "light" | "dark" | "oled") => {
          await c.setTheme(m);
          return getComputedStyle(document.body).backgroundColor;
        };
        const l = await bg("light"), d = await bg("dark"), o = await bg("oled");
        return l !== d && d !== o;
      } finally { await c.setTheme(before); }
    },
  },
  {
    name: "OLED drops translucency and avoids pure white (§2.1)",
    required: true,
    run: async (c) => {
      const before = c.snapshot().theme;
      try {
        await c.setTheme("oled");
        const cs = getComputedStyle(document.documentElement);
        const blur = cs.getPropertyValue("--sidebar-blur").trim();
        const text = cs.getPropertyValue("--text-primary").trim().toUpperCase();
        const win = cs.getPropertyValue("--bg-window").trim().toUpperCase();
        return blur === "none" && win === "#000000" && text !== "#FFFFFF";
      } finally { await c.setTheme(before); }
    },
  },
  {
    // §9 point 3: field:value becomes a removable token, applied alongside free
    // text rather than instead of it.
    name: "search tokens render as removable pills and filter",
    required: true,
    run: async (c) => {
      const before = c.snapshot().query;
      try {
        // Non-ASCII on purpose: this also exercises `toLowerCase` on `Ł` in the
        // matcher, on images whose Unicode data is the thing in question.
        await c.setQuery({ tokens: [{ field: "from", value: "Łukasz" }], text: "" });
        const rows = qa(".msg");
        const pill = q("#search-pills .pill");
        return rows.length === 1 && !!pill
          && !!q("#search-pills .pill-x")
          && /Łukasz/.test(pill.textContent ?? "");
      } finally { await c.setQuery(before); }
    },
  },
  {
    // §7. Validity is a WARNING, not a gate: an unresolvable address renders
    // differently AND stays sendable, because the user may well mean it and
    // losing a draft to a regex is worse than a typo.
    name: "compose recipients show validity without blocking",
    required: true,
    run: async () => {
      const w = await openComposeProbe();
      if (!w) return false;
      try {
        const input = w.document.querySelector("#c-to") as HTMLInputElement | null;
        if (!input) return false;
        const g = w as unknown as typeof globalThis;
        const setter = Object.getOwnPropertyDescriptor(
          g.HTMLInputElement.prototype, "value")!.set!;
        const type = (v: string) => {
          setter.call(input, v);
          input.dispatchEvent(new g.Event("input", { bubbles: true }));
          input.dispatchEvent(new g.KeyboardEvent("keydown", { key: "Enter", bubbles: true }));
        };
        type("lukasz.s@me.com");
        type("definitely-not-an-address");
        await frame(w);
        const pills = [...w.document.querySelectorAll(".rcpt")];
        const bad = pills.filter((x) => x.classList.contains("unresolved"));
        const send = w.document.querySelector(".btn-send");
        return pills.length >= 2 && bad.length === 1 && !!send
          && !send.hasAttribute("disabled")
          && w.getComputedStyle(pills[0]!).backgroundColor
             !== w.getComputedStyle(bad[0]!).backgroundColor;
      } finally { closeComposeProbe(w); }
    },
  },
  {
    name: "compose: one filled button, formatting hidden in plain text",
    required: true,
    run: async () => {
      const w = await openComposeProbe();
      if (!w) return false;
      try {
        const filled = w.document.querySelectorAll("#compose .btn-send").length;
        const fmt = w.document.querySelector("#c-fmt") as HTMLElement | null;
        const toggle = w.document.querySelector("#c-plain") as HTMLElement | null;
        if (!fmt || !toggle) return false;
        const shown = w.getComputedStyle(fmt).display !== "none";
        toggle.click();
        await frame(w);
        const hidden = w.getComputedStyle(fmt).display === "none";
        return filled === 1 && shown && hidden;
      } finally { closeComposeProbe(w); }
    },
  },
  {
    // NFR-7 / FR-12.4. Measured from live computed styles rather than asserted
    // from the token table, so the claim is enforced rather than restated.
    name: "WCAG AA body contrast in all three modes (NFR-7)",
    required: true,
    run: async (c) => {
      const before = c.snapshot().theme;
      const lum = (rgb: string): number => {
        const [r, g, b] = (rgb.match(/\d+(\.\d+)?/g) ?? ["0", "0", "0"])
          .slice(0, 3).map((v) => Number(v) / 255) as [number, number, number];
        const f = (v: number) => (v <= 0.03928 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4);
        return 0.2126 * f(r) + 0.7152 * f(g) + 0.0722 * f(b);
      };
      const ratio = (a: string, b: string) => {
        const [hi, lo] = [lum(a), lum(b)].sort((x, y) => y - x) as [number, number];
        return (hi + 0.05) / (lo + 0.05);
      };
      try {
        const results: number[] = [];
        for (const mode of ["light", "dark", "oled"] as const) {
          await c.setTheme(mode);
          const body = q(".reading .body") ?? document.body;
          const cs = getComputedStyle(body);
          const bg = getComputedStyle(document.body).backgroundColor;
          results.push(ratio(cs.color, bg));
        }
        return results.every((r) => r >= 4.5);
      } finally { await c.setTheme(before); }
    },
  },
  {
    name: "high-contrast token set drops translucency",
    required: false,
    run: () => {
      for (const sh of [...document.styleSheets]) {
        let rules: CSSRuleList;
        try { rules = sh.cssRules; } catch { continue; }
        for (const r of [...rules]) {
          const media = (r as CSSMediaRule).media;
          if (media && /prefers-contrast/.test(media.mediaText)
              && /--sidebar-blur:\s*none/.test(r.cssText)) return true;
        }
      }
      return false;
    },
  },
  {
    name: "window controls survive hiding the menu bar",
    required: true,
    run: async (c) => {
      const before = c.snapshot().menubar;
      try {
        await c.setMenubar(false);
        const el = q("#wincontrols") as HTMLElement | null;
        return !!el && el.offsetParent !== null && qa("#wincontrols .wc").length === 3;
      } finally { await c.setMenubar(before); }
    },
  },
  {
    name: "calendar mode switches from toolbar and spans full viewport width",
    required: true,
    run: async () => {
      const segs = () => qa(".mode-switch .mode-seg");
      const mailBtn = segs().find(
        (el) => el.getAttribute("aria-label") === "Mail" || el.textContent?.includes("Mail"),
      );
      const calBtn = segs().find(
        (el) => el.getAttribute("aria-label") === "Calendar" || el.textContent?.includes("Calendar"),
      );
      const contactsBtn = segs().find(
        (el) => el.getAttribute("aria-label") === "Contacts" || el.textContent?.includes("Contacts"),
      );
      if (!mailBtn || !calBtn || !contactsBtn) return false;
      try {
        click(calBtn);
        if (!(await until(() => !!q(".cal-shell")))) return false;
        const panes = q(".panes")?.getBoundingClientRect();
        const shell = q(".cal-shell")?.getBoundingClientRect();
        const main = q(".cal-main")?.getBoundingClientRect();
        if (!panes || !shell || !main) return false;
        const fullWidth = Math.abs(shell.width - panes.width) < 2 && main.width > 300 && shell.height > 200;

        click(contactsBtn);
        const contactsFullWidth = await until(() => {
          const cs = q(".contacts-shell")?.getBoundingClientRect();
          const cm = q(".contacts-main")?.getBoundingClientRect();
          return !!cs && !!cm && Math.abs(cs.width - panes.width) < 2 && cm.width > 300 && cs.height > 200;
        });
        return fullWidth && contactsFullWidth;
      } finally {
        click(mailBtn);
        await until(() => !q(".cal-shell") && !q(".contacts-shell") && !!q(".sidebar") && !!q('.toolbar [aria-label="Get New Mail"]'));
      }
    },
  },
  {
    name: "settings dialog switches sections cleanly without horizontal overflow",
    required: true,
    run: async () => {
      const reading = q(".reading");
      if (!reading || getComputedStyle(reading).backgroundColor === "rgba(0, 0, 0, 0)") return false;
      const prevBackdrop = document.documentElement.dataset["backdrop"] ?? "neutral";
      const gear = q('.toolbar [aria-label="Settings"]');
      if (!gear) return false;
      try {
        click(gear);
        if (!(await until(() => !!q("#settings.settings-dialog")))) return false;
        const h0 = q("#settings")!.getBoundingClientRect().height;
        const navs = () => qa("#settings .settings-nav-item");
        if (navs().length < 7) return false;

        const sel = q("#settings select") as HTMLElement | null;
        if (!sel) return false;
        const rootPx = parseFloat(getComputedStyle(document.documentElement).fontSize) || 16;
        const selStyle = getComputedStyle(sel);
        if (selStyle.appearance !== "none") return false;
        if (sel.getBoundingClientRect().height > Math.round(rootPx * 2.1)) return false;
        if (
          document.documentElement.dataset["theme"] === "dark" &&
          selStyle.backgroundColor === "rgb(255, 255, 255)"
        ) {
          return false;
        }

        const backdropSel = q("#pref-backdrop") as HTMLSelectElement | null;
        if (!backdropSel || backdropSel.options.length < 5) return false;
        backdropSel.value = "ocean";
        backdropSel.dispatchEvent(new Event("change", { bubbles: true }));
        if (!(await until(() => document.documentElement.dataset["backdrop"] === "ocean"))) {
          return false;
        }

        const rulesBtn = navs().find((el) => el.textContent?.includes("Rules"));
        const aiBtn = navs().find((el) => el.textContent?.includes("AI & MCP"));
        const updBtn = navs().find((el) => el.textContent?.includes("Updates"));
        if (!rulesBtn || !aiBtn || !updBtn) return false;

        click(rulesBtn);
        if (
          !(await until(() => q("#settings .settings-heading")?.textContent?.trim() === "Rules"))
        ) {
          return false;
        }
        if (Math.abs(q("#settings")!.getBoundingClientRect().height - h0) >= 2) return false;

        click(aiBtn);
        if (
          !(await until(() => q("#settings .settings-heading")?.textContent?.trim() === "AI & MCP"))
        ) {
          return false;
        }
        if (Math.abs(q("#settings")!.getBoundingClientRect().height - h0) >= 2) return false;

        click(updBtn);
        if (
          !(await until(() => q("#settings .settings-heading")?.textContent?.trim() === "Updates"))
        ) {
          return false;
        }
        if (Math.abs(q("#settings")!.getBoundingClientRect().height - h0) >= 2) return false;

        const text = q("#settings")?.textContent ?? "";
        if (text.includes("\\$")) return false;

        const scroll = q("#settings .settings-scroll") as HTMLElement | null;
        return !!scroll && scroll.scrollWidth <= scroll.clientWidth + 2;
      } finally {
        document.documentElement.dataset["backdrop"] = prevBackdrop;
        document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
        await until(() => q("#settings") === null);
      }
    },
  },
];
