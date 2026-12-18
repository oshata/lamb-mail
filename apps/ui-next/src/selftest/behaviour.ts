import {
  chooseLocale,
  collationLocale,
  collationOverride,
  comparerFor,
  compareText,
  setCollationLocale,
} from "../lib/collate";
import { callHost, completeOrder } from "../lib/host";
import { matchShortcut } from "../lib/shortcuts";
import { formatListDate, partyLabel } from "../lib/format";
import { MESSAGES } from "../lib/messages";
import type { Controls } from "./types";

const q = (s: string) => document.querySelector(s);
const qa = (s: string) => [...document.querySelectorAll(s)];
const rect = (s: string) => q(s)?.getBoundingClientRect();

/** Geometry cannot be measured in a window that has no layout viewport — an
 *  undisplayed browser tab reports 0x0. These checks still FAIL rather than
 *  skip, because one that quietly passes when it cannot measure is worthless,
 *  but they say why: an empty failure reason cost real diagnosis time. */
function requireViewport(): void {
  if (innerWidth < 320 || innerHeight < 240) {
    throw new Error(`no layout viewport (${innerWidth}x${innerHeight}) — geometry cannot be measured`);
  }
}

export type Case = { name: string; required: boolean; run: (c: Controls) => Promise<boolean> | boolean };

const CASES: Case[] = [
  // --- pure logic ----------------------------------------------------------
  {
    name: "shortcut modifier follows the desktop, and Ctrl+, always reaches Settings",
    required: true,
    run: () => {
      const k = (key: string, m: Partial<KeyboardEvent> = {}) =>
        ({ key, ctrlKey: false, metaKey: false, shiftKey: false, altKey: false, ...m }) as KeyboardEvent;

      // Super maps to metaKey — the physical key macOS calls Command, which is
      // the whole point of §12's mapping.
      if (matchShortcut(k("n", { metaKey: true }), "super") !== "compose") {
        throw new Error("Super+N did not reach compose under the super modifier");
      }
      if (matchShortcut(k("n", { ctrlKey: true }), "super") !== null) {
        throw new Error("Ctrl+N fired while the modifier was Super — both modifiers are live");
      }
      if (matchShortcut(k("n", { ctrlKey: true }), "ctrl") !== "compose") {
        throw new Error("Ctrl+N did not reach compose under the ctrl modifier");
      }

      // §3.2: bound regardless of preference. A Settings shortcut that moves
      // when the preference moves is one the user cannot rely on to get back —
      // which matters precisely because Settings is how you unhide the menu bar.
      if (matchShortcut(k(",", { ctrlKey: true }), "super") !== "settings") {
        throw new Error("Ctrl+, did not reach Settings while the modifier was Super");
      }
      if (matchShortcut(k(",", { metaKey: true }), "super") !== "settings") {
        throw new Error("Super+, did not reach Settings");
      }

      // Alt is part of the combination, not ignored.
      if (matchShortcut(k("s", { ctrlKey: true, altKey: true }), "ctrl") !== "toggleSidebar") {
        throw new Error("Ctrl+Alt+S did not toggle the sidebar");
      }
      if (matchShortcut(k("s", { ctrlKey: true }), "ctrl") !== null) {
        throw new Error("Ctrl+S matched a binding that requires Alt");
      }
      if (matchShortcut(k("n"), "ctrl") !== null) throw new Error("bare N fired a shortcut");
      return true;
    },
  },
  {
    // 03 §12's `⌘⇧S` / §9 point 5.
    //
    // ⚠⚠ THIS COVERS THE MAPPING ONLY, AND THE MAPPING IS WHERE THE COLLISION
    // IS. `⌥⌘S` hides the sidebar and `⌘⇧S` writes a row into it — one keycap
    // apart, opposite effects — so the pair is asserted together rather than
    // the new binding alone.
    // ⚠ The rest of §9 point 5 — the section rendering, the naming row, the
    // save round-trip — is STORE-BACKED and this suite runs on the fixture, so
    // none of it is matrix-covered. Said here rather than left to be assumed:
    // that half is covered by `perturb-app`'s smart rows and by the rig, and
    // by nothing on the nine images.
    name: "Cmd+Shift+S saves the search and does not collide with the sidebar toggle",
    required: true,
    run: () => {
      const k = (key: string, m: Partial<KeyboardEvent> = {}) =>
        ({ key, ctrlKey: false, metaKey: false, shiftKey: false, altKey: false, ...m }) as KeyboardEvent;

      // ⚠⚠ A SHIFTED `s` ARRIVES AS `"S"`. A mapping that only matched the
      // lowercase form would be a shortcut that never fires in the app while
      // passing any test that synthesises `key: "s"` by hand — so BOTH forms
      // are asserted, and the uppercase one is the realistic one.
      if (matchShortcut(k("S", { metaKey: true, shiftKey: true }), "super") !== "saveSearch") {
        throw new Error("Super+Shift+S (key 'S') did not reach saveSearch");
      }
      if (matchShortcut(k("s", { metaKey: true, shiftKey: true }), "super") !== "saveSearch") {
        throw new Error("Super+Shift+S (key 's') did not reach saveSearch");
      }
      if (matchShortcut(k("S", { ctrlKey: true, shiftKey: true }), "ctrl") !== "saveSearch") {
        throw new Error("Ctrl+Shift+S did not reach saveSearch under the ctrl modifier");
      }

      // The collision, from both sides.
      if (matchShortcut(k("s", { metaKey: true, altKey: true }), "super") !== "toggleSidebar") {
        throw new Error("Super+Alt+S stopped toggling the sidebar once Shift+S was bound");
      }
      if (matchShortcut(k("S", { metaKey: true, shiftKey: true, altKey: true }), "super") !== "toggleSidebar") {
        throw new Error("Alt+Shift+S must not reach saveSearch — Alt selects the sidebar toggle");
      }

      // Shift is REQUIRED. `⌘S` is Save in every application ever written and
      // must not silently mean something else here.
      if (matchShortcut(k("s", { metaKey: true }), "super") !== null) {
        throw new Error("Super+S without Shift matched saveSearch");
      }
      // And the modifier preference is still respected.
      if (matchShortcut(k("S", { ctrlKey: true, shiftKey: true }), "super") !== null) {
        throw new Error("Ctrl+Shift+S fired while the modifier was Super");
      }
      return true;
    },
  },
  {
    name: "message action shortcuts (archive, delete, toggleRead, toggleFlag)",
    required: true,
    run: () => {
      const k = (key: string, m: Partial<KeyboardEvent> = {}) =>
        ({ key, ctrlKey: false, metaKey: false, shiftKey: false, altKey: false, ...m }) as KeyboardEvent;

      if (matchShortcut(k("a", { ctrlKey: true, metaKey: true }), "super") !== "archive") {
        throw new Error("Ctrl+Super+A did not reach archive under super modifier");
      }
      if (matchShortcut(k("a", { ctrlKey: true, altKey: true }), "ctrl") !== "archive") {
        throw new Error("Ctrl+Alt+A did not reach archive under ctrl modifier");
      }
      if (matchShortcut(k("Backspace", { metaKey: true }), "super") !== "delete") {
        throw new Error("Super+Backspace did not reach delete");
      }
      if (matchShortcut(k("U", { ctrlKey: true, shiftKey: true }), "ctrl") !== "toggleRead") {
        throw new Error("Ctrl+Shift+U did not reach toggleRead");
      }
      if (matchShortcut(k("L", { metaKey: true, shiftKey: true }), "super") !== "toggleFlag") {
        throw new Error("Super+Shift+L did not reach toggleFlag");
      }
      if (matchShortcut(k("u", { metaKey: true }), "super") !== null) {
        throw new Error("Super+U without Shift matched toggleRead");
      }
      if (matchShortcut(k("r", { metaKey: true }), "super") !== "reply") {
        throw new Error("Super+R did not reach reply");
      }
      if (matchShortcut(k("R", { ctrlKey: true, shiftKey: true }), "ctrl") !== "replyAll") {
        throw new Error("Ctrl+Shift+R did not reach replyAll");
      }
      if (matchShortcut(k("F", { metaKey: true, shiftKey: true }), "super") !== "forward") {
        throw new Error("Super+Shift+F did not reach forward");
      }
      if (matchShortcut(k("f", { metaKey: true }), "super") !== "find") {
        throw new Error("Super+F without Shift did not reach find");
      }
      if (matchShortcut(k("D", { ctrlKey: true, shiftKey: true }), "ctrl") !== "send") {
        throw new Error("Ctrl+Shift+D did not reach send");
      }
      return true;
    },
  },
  {
    // A direct regression guard for the collation bug, deliberately pure
    // logic: it needs no DOM, no ordering, and no ambient state, so it names
    // the defect on the image that has it instead of surfacing three steps
    // later as "the list did not reorder".
    name: "sender ordering is by letter rather than by case, and is total",
    required: true,
    run: () => {
      // Fails under codepoint comparison, where "S" (0x53) precedes "b" (0x62).
      if (compareText("billing@example.com", "Łukasz Śmigiel") >= 0) {
        throw new Error("uppercase sorted before lowercase — collation degraded to codepoints");
      }
      if (compareText("alex", "Alex") === 0) throw new Error("comparator is not total for case-only differences");
      // Totality where the COLLATOR genuinely returns 0, which case alone does
      // not reach: ICU distinguishes case at the tertiary level, so "alex" vs
      // "Alex" never needs the tiebreak and an assertion on that pair leaves
      // the tiebreak untested. These two are the same string in NFC and NFD —
      // canonically equivalent, equal at every strength — so the ONLY thing
      // that can order them is the codepoint fallback. Without it two senders
      // whose names differ only in normalisation would swap places between
      // renders, which is the bug class this whole module exists to prevent.
      if (compareText("\u00e9lise", "e\u0301lise") === 0) {
        throw new Error("comparator is not total for canonically equivalent strings");
      }
      const names = ["Łukasz Śmigiel", "billing@example.com", "Alex Rivera", "zoe", "Alex Rivera"];
      const once = [...names].sort(compareText).join("|");
      const twice = [...names].reverse().sort(compareText).join("|");
      if (once !== twice) throw new Error(`order depends on input order: [${once}] vs [${twice}]`);
      return true;
    },
  },
  {
    // The half of the collation bug that survived the first fix: case folding
    // made ASCII agree across the matrix and did nothing for letters outside
    // Latin-1. `Ł` sorted LAST on archlinux:latest (after "Zoe") and between
    // "Ivan" and "Ökonom" on ubuntu:24.04 and fedora:42, from one binary.
    //
    // ⚠️ The cause is the session locale, NOT missing ICU data. `LANG=C.UTF-8`
    // is set in the Arch base image and unset in the others; ICU maps C/POSIX
    // to `en-US-u-va-posix`, whose collation is codepoint-ish. The 29 MB
    // `libicudata.so.70` is bundled and carries all 170 CLDR tailorings.
    //
    // So this check asserts the two things that actually have to hold: an
    // explicit locale produces the CLDR order on every image, and a resolved
    // POSIX variant is refused rather than followed. Both go through
    // `comparerFor` and the pure policy function rather than through the live
    // comparator, so neither depends on the harness `LANG`.
    //
    // The literal expected order is the point. Asserting some weaker property
    // — "sorting is stable", "the list reordered" — is what let this through
    // the first time: every one of those held on Arch while the order was
    // still wrong. It is MEASURED against the bundled ICU 70, not reasoned
    // about (`packaging/probe-collate.c`); the previous draft of this check
    // guessed and was wrong, and so was my guess at the case order this time.
    name: "an explicit locale gives the CLDR order, and C/POSIX is refused",
    required: true,
    run: () => {
      const en = comparerFor("en");
      const names = ["Ökonom", "Zoe", "Ana", "Ærik", "Émile", "Ivan", "zoe", "Łukasz"];
      // Æ expands to "ae" at the primary level, so `Ærik` leads: "aer" < "ana".
      // `zoe` before `Zoe` is ICU root's tertiary rule — lower case first — and
      // it is the OPPOSITE of what the deleted ASCII fold produced. Not a
      // regression: it is what CLDR says, and Danish (caseFirst=upper) would
      // say the reverse, which is exactly why this is pinned per locale.
      const want = "Ærik,Ana,Émile,Ivan,Łukasz,Ökonom,zoe,Zoe";
      const got = [...names].sort(en).join(",");
      if (got !== want) throw new Error(`root collation wrong: got [${got}] want [${want}]`);
      // The exact pair that diverged, named so a failure points at the cause
      // rather than at the whole list.
      if (!(en("Łukasz", "Zoe") < 0)) {
        throw new Error("Ł sorted after Z — the POSIX collation is in use");
      }
      // ß is a letter, not an accented s. Root sorts it after "ss" at the
      // tertiary level; it must not collapse to equality, or two senders would
      // order by whatever the engine does with ties.
      if (!(en("strasse", "Straße") < 0)) throw new Error("ß did not sort after ss");

      // `C`/`POSIX` is not a locale. Following the user's environment must not
      // mean following it into an ordering that is wrong in every language, so
      // an environment that resolves to the POSIX variant is refused.
      //
      // Asserted through the pure policy function, on the ENVIRONMENT argument.
      // The first draft asserted it by requesting `en-US-u-va-posix` as an
      // override and went red on all nine images, for a reason worth keeping:
      // `Intl` silently drops `-u-` keys it does not recognise, so that request
      // never arrives as POSIX and the assertion tested canonicalisation rather
      // than policy. The environment path has no such filter — Finding 14
      // measured `en-US-u-va-posix` coming straight back from the default
      // collator on `archlinux:latest`.
      for (const [requested, environment, want] of [
        // The Arch case, which is the whole reason this module exists.
        [null, "en-US-u-va-posix", "en"],
        [null, "en-US", "en-US"],
        [null, "pl-PL", "pl-PL"],
        // An explicit choice outranks the environment, POSIX or not.
        ["pl", "en-US-u-va-posix", "pl"],
        ["sv", "en-US", "sv"],
        // …but nobody gets to pick POSIX on purpose.
        ["en-US-u-va-posix", "sv-SE", "sv-SE"],
      ] as const) {
        const got = chooseLocale(requested, environment);
        if (got !== want) {
          throw new Error(`chooseLocale(${requested}, ${environment}) = ${got}, want ${want}`);
        }
      }

      // And the live path really does reach the shipped comparator. Under the
      // harness `LANG` pin this is the en-US case; `LM_MATRIX_LANG=C.UTF-8`
      // makes it the POSIX case on a real image, which is the only way to
      // exercise the fallback end to end.
      if (/va-posix/i.test(collationLocale())) {
        throw new Error(`session locale was followed into POSIX: ${collationLocale()}`);
      }
      if (compareText("Łukasz", "Zoe") >= 0) {
        throw new Error(`Ł sorted after Z under the session locale ${collationLocale()}`);
      }

      // The 11 §8 override seam, exercised rather than merely present. Settings
      // has no UI for it yet, so without this it would be machinery no code
      // path reaches — and this project has been bitten by checks that could
      // not fail. Restores the OVERRIDE, not the resolved tag: they differ
      // whenever the app is following the environment, and an earlier draft
      // restored the latter, which would have left a real override set on the
      // running app.
      const restore = collationOverride();
      try {
        setCollationLocale("pl");
        if (collationLocale() !== "pl") throw new Error(`override ignored: ${collationLocale()}`);
        if (compareText("Lysy", "Łaski") >= 0) throw new Error("override did not change the order");
      } finally {
        setCollationLocale(restore);
      }
      if (collationOverride() !== restore) throw new Error("override was not restored");
      return true;
    },
  },
  {
    // The check the deleted fold could not have had. The fold sorted Cyrillic,
    // Greek, CJK, Arabic and Hebrew by codepoint and every Latin locale by
    // English rules, so "correct for this user's alphabet" was not a property
    // it could express — the old check here asserted consistency INSTEAD of
    // correctness and said so.
    //
    // What this proves is that the tailorings are really reachable, not merely
    // present in the bundle: each pair below is chosen so root and the tailored
    // locale DISAGREE, so a silent fallback to root goes red. Measured against
    // the bundled ICU 70. The first sample tried for Polish (Lis/Lubin/Łukasz/
    // Mazur) gave the same answer under both and would have passed while
    // proving nothing.
    name: "CLDR tailorings are reachable, not just bundled",
    required: true,
    run: () => {
      for (const [locale, names, want] of [
        // Polish: Ł is its own letter, after all of L. Root treats it as
        // primary-equal to l and orders by the second letter instead.
        ["en", ["Lysy", "Łaski", "Mazur", "Lis"], "Łaski,Lis,Lysy,Mazur"],
        ["pl", ["Lysy", "Łaski", "Mazur", "Lis"], "Lis,Lysy,Łaski,Mazur"],
        // Swedish: Ä and Ö are letters after Z, not decorated A and O.
        ["en", ["Ökonom", "Zoe", "Ana", "Ärik"], "Ana,Ärik,Ökonom,Zoe"],
        ["sv", ["Ökonom", "Zoe", "Ana", "Ärik"], "Ana,Zoe,Ärik,Ökonom"],
        // Japanese: CJK ahead of Cyrillic, which root orders by block.
        ["en", ["Дмитрий", "Ана", "Zoe", "田中", "Ürgen"], "Ürgen,Zoe,Ана,Дмитрий,田中"],
        ["ja", ["Дмитрий", "Ана", "Zoe", "田中", "Ürgen"], "Ürgen,Zoe,田中,Ана,Дмитрий"],
      ] as const) {
        const cmp = comparerFor(locale);
        const got = [...names].sort(cmp).join(",");
        if (got !== want) throw new Error(`${locale}: got [${got}] want [${want}]`);
        // Sorting must not depend on where the input started.
        const twice = [...names].reverse().sort(cmp).join(",");
        if (twice !== want) throw new Error(`${locale}: order depends on input order [${twice}]`);
      }
      return true;
    },
  },
  {
    // ⚠️ THE CHECK THE WHOLE SENDER-ORDERING DESIGN RESTS ON, and until this
    // existed it had been measured exactly ONCE, by hand, on one machine
    // (docs/spike/sender-sort-key-2026-08-13.md).
    //
    // 03 §5 virtualises the list to ~30 DOM rows over 200k, so ordering happens
    // in the QUERY — SQLite walking an index of ICU sort key bytes written by
    // `lm-ingest`. The UI never sorts that list; it displays whatever order the
    // query returned. So the design is only correct if the bytes Rust wrote and
    // the comparator this file uses agree, and the argument for why they do is
    // that they are the same library and the same CLDR data.
    //
    // On nine distributions that is a claim. This is what turns it into a fact:
    // both sides sort the same list, under the locale the UI actually resolved,
    // and the orders must be identical.
    //
    // ⚠ It compares an ORDER, not the key bytes. Sort keys are an ICU internal
    // and are not stable across versions; the order is the thing the user sees
    // and the only thing that has to hold.
    name: "the store's sort keys order the way this webview does",
    required: true,
    run: async () => {
      // Deliberately mixed: case-only pairs, a tailored letter, a combining
      // mark, and an address (the sender_display fallback when a header has no
      // display name). All BMP — the codepoint tiebreak compares UTF-16 code
      // units in JS and UTF-8 bytes in Rust, which agree below U+10000 and can
      // differ above it.
      const names = [
        "Zoe", "zoe", "Ärger", "Anna", "anna", "Émile", "Ökonom",
        "billing@example.com", "Łukasz", "de Vries", "De Vries", "\u00e9lise",
      ];
      const locale = collationLocale();
      const here = [...names].sort(comparerFor(locale));

      const there = await callHost<string[]>("sort_by_ingest_key", { locale, names });
      if (there === undefined) {
        // A plain browser tab has no backend. Absence of the host is not a
        // passing result for a check about the host, so it fails and says so —
        // the matrix always runs the packaged binary, where this cannot happen.
        throw new Error("no Tauri host: the store's ordering could not be compared");
      }
      if (there.length !== here.length) {
        throw new Error(`host returned ${there.length} names for ${here.length}`);
      }
      for (let i = 0; i < here.length; i++) {
        if (here[i] !== there[i]) {
          throw new Error(
            `order diverges at ${i} under ${locale}: webview [${here.join(",")}] ` +
            `vs store [${there.join(",")}]`,
          );
        }
      }
      return true;
    },
  },
  {
    name: "message-list date tiers (time / weekday / d MMM / d MMM yyyy)",
    required: true,
    run: () => {
      const now = new Date(2026, 2, 15, 12, 0).getTime();
      const d = (y: number, mo: number, day: number, h = 0, mi = 0) =>
        new Date(y, mo, day, h, mi).getTime();
      const today = formatListDate(d(2026, 2, 15, 14, 14), now);
      const weekday = formatListDate(d(2026, 2, 12, 9, 30), now);
      const thisYear = formatListDate(d(2026, 0, 4, 9, 30), now);
      const older = formatListDate(d(2024, 2, 3, 9, 30), now);
      return /\d/.test(today) && /:/.test(today)
        && /^[A-Za-z]{3,}$/.test(weekday)
        && /4/.test(thisYear) && !/2026/.test(thisYear)
        && /2024/.test(older);
    },
  },
  {
    name: "date rule switches from weekday to date at 7 days",
    required: true,
    run: () => {
      const now = new Date(2026, 2, 15, 12, 0).getTime();
      const inside = formatListDate(new Date(2026, 2, 10, 9, 0).getTime(), now);
      const outside = formatListDate(new Date(2026, 2, 1, 9, 0).getTime(), now);
      return /^[A-Za-z]{3,}$/.test(inside) && /\d/.test(outside);
    },
  },
  {
    name: "address is omitted when it repeats the display name",
    required: true,
    run: () =>
      partyLabel({ name: "billing@example.com", addr: "billing@example.com" }, true)
        === "billing@example.com",
  },
  {
    // React escapes by construction. The spike needed hand-rolled escaping
    // precisely because it concatenated innerHTML; this asserts the guarantee
    // still holds rather than assuming the framework is doing it.
    name: "sender fields are escaped before rendering",
    required: true,
    run: async (c) => {
      await c.setAddresses(true);
      const html = q(".reading .who")?.innerHTML ?? "";
      await c.setAddresses(false);
      return !/<img|<script/i.test(html);
    },
  },

  // --- structure -----------------------------------------------------------
  {
    name: "inline SVG (icons without a glyph font)",
    required: true,
    run: () => q(".toolbar .tb svg") instanceof SVGElement,
  },
  {
    name: "message-list indicators stay inside the row",
    required: true,
    run: () => {
      requireViewport();
      const lb = rect(".list");
      const inds = qa(".msg .ind");
      if (!lb || inds.length === 0) return false;
      return inds.every((el) => {
        const b = el.getBoundingClientRect();
        return b.width > 0 && b.right <= lb.right + 0.5 && b.left >= lb.left - 0.5;
      });
    },
  },
  {
    name: "VIP-unread mailbox count takes the accent colour",
    required: true,
    run: () => {
      const accent = getComputedStyle(document.documentElement)
        .getPropertyValue("--fill-selected").trim();
      const toRgb = (h: string) => {
        const m = h.replace("#", "");
        return `rgb(${[0, 2, 4].map((i) => parseInt(m.slice(i, i + 2), 16)).join(", ")})`;
      };
      const rows = qa(".sidebar .row").filter((r) => r.getAttribute("aria-selected") !== "true");
      const vip = rows.find((r) => r.querySelector(".count.vip"));
      const plain = rows.find((r) => {
        const c = r.querySelector(".count");
        return c && c.textContent && !c.classList.contains("vip");
      });
      if (!vip || !plain) return false;
      const a = getComputedStyle(vip.querySelector(".count")!).color;
      const b = getComputedStyle(plain.querySelector(".count")!).color;
      return a === toRgb(accent) && a !== b;
    },
  },
  {
    name: "account status dots are distinguishable",
    required: true,
    run: () => {
      const dots = qa(".sec [class*='status-']");
      if (dots.length < 2) return false;
      const look = (el: Element) => {
        const c = getComputedStyle(el);
        return `${c.backgroundColor}|${c.borderTopWidth}|${c.borderTopColor}`;
      };
      return new Set(dots.map(look)).size === new Set(dots.map((d) => d.className)).size;
    },
  },
  {
    // ⚠⚠ 04 §2.5's "live updates are gone but the account is fine" indicator.
    // The point of the check is that it is NOT the dot: the account it sits on
    // is `syncing`, so anything that collapsed the two — reusing DotState,
    // reusing `detail`, or styling this as a fourth dot — would show up here as
    // the mark landing on the wrong row or looking identical to a dot.
    name: "a broken push indicator is separate from the account dot",
    required: true,
    run: () => {
      const mark = q(".sec .acct-push-broken");
      if (!mark) return false;
      const sec = mark.closest(".sec");
      // It must sit on an account whose DOT says healthy — that is the whole
      // claim. A mark on an `error` row would prove nothing.
      const dot = sec?.querySelector("[class*='status-']");
      if (!dot || !dot.className.includes("status-syncing")) return false;
      // ⚠ Distinguishable from a dot by SHAPE, not only by colour: both are
      // small and hollow in the tertiary colour, and a reader who cannot tell
      // two similar hues apart would otherwise see two dots.
      const m = getComputedStyle(mark);
      const d = getComputedStyle(dot);
      if (m.borderRadius === d.borderRadius) return false;
      // ⚠ And it must SAY what it means. Colour and shape alone are not a
      // message; this is the only thing a screen reader gets.
      const label = mark.getAttribute("aria-label") ?? "";
      return /live updates/i.test(label) && !!mark.getAttribute("title");
    },
  },
  {
    // ⚠⚠ Item 3's "a transient failure surfaces nowhere". The data reached the
    // UI from the day `sync:progress` landed — `Phase::Failed`'s detail was
    // carried on every failure — and NOTHING read it, so a failed pass rendered
    // exactly like a healthy one. This check is about the surface existing at
    // all.
    name: "a local fault is surfaced, and not as the account dot",
    required: true,
    // ⚠⚠ **THROWS ITS REASON — IT MUST NOT RETURN ONE.** `run.ts` computes
    // `passed` as `Promise.resolve(c.run(...)).then(Boolean)`, so a returned
    // string is TRUTHY and every failure would report as a PASS. The draft of
    // this check did exactly that and would have turned 8 red images green.
    // ⚠ A thrown Error is the framework's idiom: `passed` stays false and the
    // `catch` puts the message in `detail`.
    // ❗ The reason this needed a reason at all: it first went red on 8 of 9
    // images with `"detail": ""`, which said one of six conditions had failed
    // and gave no way to tell which without re-running the whole matrix.
    run: () => {
      const chip = q(".sec .acct-local-fault");
      if (!chip) throw new Error("no .acct-local-fault rendered at all");
      const sec = chip.closest(".sec");
      // The same claim `pushBroken` makes: this account's DOT says healthy. A
      // chip on an `error` row would prove nothing, because 03 §223 already
      // spends red on "the user must act" and we do not know that yet.
      const dot = sec?.querySelector("[class*='status-']");
      if (!dot) throw new Error("the chip's section has no status dot");
      if (!dot.className.includes("status-syncing")) {
        throw new Error(`the chip sits on a '${dot.className}' account, not a healthy one`);
      }
      // ⚠ It must not BE a dot. Both are tertiary-coloured and small; shape and
      // text are what separate them.
      if (!(chip.textContent ?? "").trim()) throw new Error("the chip has no text");
      const mark = sec?.querySelector(".acct-push-broken");
      if (!mark) throw new Error("no push mark on the same account to compare against");
      // ⚠⚠ A TRUE 2-D INTERSECTION, AND THE FIRST VERSION TESTED ONLY THE
      // HORIZONTAL AXIS. That is not "these do not collide" — it is "these are
      // side by side", which is a different claim and a false one: `.sec-notes`
      // is `flex-wrap: wrap`, so on an image whose fonts render the text wider
      // the chip wraps BELOW the mark. Wrapped elements overlap horizontally
      // and are perfectly fine. ❗ 8 of 9 images failed on exactly that, while
      // mint — which has different fonts — passed. The product was correct on
      // all nine; the check was measuring the wrong thing.
      const a = chip.getBoundingClientRect();
      const b = mark.getBoundingClientRect();
      if (a.width === 0 || b.width === 0) {
        // ⚠ NUMBERS, not a verdict. The previous message said only "not laid
        // out", and the first theory drawn from it (flex-wrap pushing the chip
        // onto a second line) was WRONG — a whole matrix run spent on a guess.
        const notes = chip.parentElement;
        const nr = notes?.getBoundingClientRect();
        const sb = q(".sidebar")?.getBoundingClientRect();
        // ⚠⚠ THE CONTROL IS `.lbl`. If the account LABEL also measures zero,
        // no text in this sidebar has width and the problem is the image's
        // fonts; if the label measures and this does not, it is something about
        // this element. Two wrong theories have already been proposed from
        // numbers that did not separate those cases.
        const lbl = q(".sec .lbl");
        const lr = lbl?.getBoundingClientRect();
        const cs = getComputedStyle(chip);
        const el = chip as HTMLElement;
        throw new Error(
          `zero width: chip ${a.width}x${a.height} mark ${b.width}x${b.height}` +
            ` notes ${nr?.width}x${nr?.height} sidebar ${sb?.width}x${sb?.height}` +
            ` | LABEL ${lr?.width}x${lr?.height} text=${JSON.stringify(lbl?.textContent)}` +
            ` | chipText=${JSON.stringify(chip.textContent)}` +
            ` offset=${el.offsetWidth} scroll=${el.scrollWidth}` +
            ` font='${cs.font}' family='${cs.fontFamily}' size=${cs.fontSize}` +
            ` ws=${cs.whiteSpace} flex=${cs.flex} overflow=${cs.overflow}`,
        );
      }
      const hits = a.left < b.right && b.left < a.right && a.top < b.bottom && b.top < a.bottom;
      if (hits) throw new Error("the chip and the push mark overlap");
      // ⚠ And it must SAY what it means — the only thing a screen reader gets.
      const label = chip.getAttribute("aria-label") ?? "";
      if (!/sign in/i.test(label)) throw new Error(`aria-label does not name the problem: '${label}'`);
      if (!chip.getAttribute("title")) throw new Error("no title, so a pointer user gets no detail");
      return true;
    },
  },
  {
    name: "message list exposes grid semantics",
    required: true,
    run: () => {
      const list = q(".list");
      const rows = qa(".msg");
      return list?.getAttribute("role") === "grid"
        && Number(list?.getAttribute("aria-rowcount")) === MESSAGES.length
        && rows.length > 0
        && rows.every((r) => Number(r.getAttribute("aria-rowindex")) >= 1);
    },
  },
  {
    name: "attachments render as a chip strip",
    required: true,
    run: async (c) => {
      const withFiles = MESSAGES.find((m) => m.files?.length);
      if (!withFiles) return false;
      // Restored: leaving this selected left every later check looking at a
      // sender whose display name IS its address, which broke the address
      // check for a reason that had nothing to do with addresses.
      const before = c.snapshot().selection;
      try {
        await c.setSelection([withFiles.id]);
        const chips = qa(".reading .chip");
        return chips.length === withFiles.files!.length
          && chips.every((x) => x.querySelector(".chip-n") && x.querySelector(".chip-s"));
      } finally { await c.setSelection(before); }
    },
  },
  {
    // §5's sort/group bar. It used to reveal itself on `.list:hover`, going
    // from `display: none` to `display: flex` — which put it INTO THE LAYOUT
    // and pushed every row down ~26px whenever the pointer crossed the list,
    // then back on the way out. A row that moves under the cursor turns a click
    // into a click on a different message, so this was a correctness bug
    // wearing a cosmetic one's clothes. Reported by the owner, not by a check:
    // the matrix runs headless and never moves a pointer.
    //
    // ⚠ The third assertion is the load-bearing one. The first two would both
    // hold if someone re-added a hover rule, because JS cannot simulate `:hover`
    // — CSS drives it from the real pointer, so no synthetic event reaches it.
    // Reading the stylesheets is the only way to pin its ABSENCE from inside
    // the page, and "tidying up" that rule back in is exactly the kind of
    // change that would look harmless in review.
    name: "the sort bar appears only when asked, never on hover",
    required: true,
    run: async (c) => {
      const h = q(".lhead");
      if (!h) throw new Error("no .lhead in the document at all");

      // Default: out of the way, and taking no space.
      if (getComputedStyle(h).display !== "none" || h.getBoundingClientRect().height !== 0) {
        throw new Error("the sort bar is showing without being asked for");
      }

      // Asked for: visible, and it is the same element rather than a new one.
      await c.setSortbar(true);
      const shown = q(".lhead")!;
      if (getComputedStyle(shown).display === "none" || shown.getBoundingClientRect().height === 0) {
        throw new Error("View → Show Sort Bar did not show it");
      }
      await c.setSortbar(false);
      if (getComputedStyle(q(".lhead")!).display !== "none") {
        throw new Error("the sort bar did not go away again");
      }

      // No rule may bring it back on hover. Cross-origin sheets throw on
      // `cssRules` access; this page has none, and swallowing that would turn a
      // real failure into a silent pass, so it is allowed to throw.
      // ⚠ `.lhead` and NOT `.lhead-o`. The first draft matched `/\blhead\b/`,
      // which flagged `.lhead-o:hover` — the highlight on the sort buttons
      // INSIDE the bar, which is an ordinary and wanted hover style on a child.
      // `\b` treats `-` as a word boundary, so the loose pattern condemned a
      // rule that has nothing to do with revealing anything. The bar itself is
      // `.lhead` followed by end-of-selector, `.`, `:` or whitespace — never by
      // `-` or another word character.
      const offenders: string[] = [];
      for (const sheet of [...document.styleSheets]) {
        for (const rule of [...sheet.cssRules]) {
          const sel = (rule as CSSStyleRule).selectorText;
          if (sel && /:hover/.test(sel) && /\.lhead(?![\w-])/.test(sel)) offenders.push(sel);
        }
      }
      if (offenders.length) {
        throw new Error(`a hover rule reveals the sort bar again: ${offenders.join(", ")}`);
      }
      return true;
    },
  },
  {
    name: "window drag region present (decorations are off)",
    required: true,
    run: () => !!q(".toolbar[data-tauri-drag-region]"),
  },
  {
    name: "app-drawn window controls (close/minimise/maximise)",
    required: true,
    run: () => {
      const n = qa("#wincontrols .wc").length;
      if (n !== 3) {
        throw new Error(
          `${n} control(s) rendered, expected 3 — with decorations off the window manager ` +
          `draws no titlebar, so a missing control is no way to perform that action at all`,
        );
      }
      return q("#wincontrols .wc svg") instanceof SVGElement;
    },
  },
  {
    // GNOME's modern default is `appmenu:close`, which asks for exactly one
    // button. Placement is the desktop's call; capability is not, because this
    // window has no titlebar to fall back to.
    name: "a desktop asking for fewer controls still yields all three",
    required: true,
    run: () => {
      const one = completeOrder(["close"]);
      if (one.length !== 3) throw new Error(`completeOrder(["close"]) gave ${one.length}`);
      if (one[0] !== "close") throw new Error(`lost the desktop's ordering: ${one.join()}`);
      const left = completeOrder(["close", "minimise", "maximise"]);
      if (left.join() !== "close,minimise,maximise") throw new Error(`reordered a full set: ${left.join()}`);
      if (completeOrder([]).join() !== "minimise,maximise,close") {
        throw new Error("empty layout did not fall back to the conventional order");
      }
      if (completeOrder(["spacer", "close"]).includes("spacer")) {
        throw new Error("an unknown control name was passed through to the UI");
      }
      return true;
    },
  },

  // --- accessibility -------------------------------------------------------
  {
    name: "every role=button is reachable and operable by keyboard",
    required: true,
    run: () => {
      const btns = qa('[role="button"]');
      if (!btns.length) return false;
      const native = (el: Element) => /^(a|button|input|select|textarea)$/i.test(el.tagName);
      return btns.every((b) => native(b) || b.getAttribute("tabindex") === "0");
    },
  },
  {
    name: "custom controls have accessible names",
    required: true,
    run: () => qa('[role="button"]').every((b) =>
      ((b.getAttribute("aria-label") ?? b.textContent) ?? "").trim().length > 2),
  },
  {
    name: "focus ring is defined and not suppressed",
    required: true,
    run: () => {
      for (const sh of [...document.styleSheets]) {
        let rules: CSSRuleList;
        try { rules = sh.cssRules; } catch { continue; }
        for (const r of [...rules] as CSSStyleRule[]) {
          if (!r.selectorText) continue;
          if (/:focus-visible/.test(r.selectorText)
              && /outline/.test(r.style.cssText)
              && !/outline:\s*none/.test(r.style.cssText)) return true;
        }
      }
      return false;
    },
  },
  {
    name: "text scales to 200% without clipping",
    required: true,
    run: () => {
      requireViewport();
      const root = document.documentElement;
      const before = root.style.fontSize;
      const boxes = [".menubar", ".toolbar", ".status", ".row", ".sec", ".msg",
                     ".chip", ".bulk-btn", ".wc"];
      const clipped = () => boxes.some((sel) =>
        qa(sel).some((e) => e.scrollHeight > e.clientHeight + 1));
      try {
        root.style.fontSize = "16px";
        const base = parseFloat(getComputedStyle(document.body).fontSize);
        root.style.fontSize = "32px";
        const doubled = parseFloat(getComputedStyle(document.body).fontSize);
        return doubled > base * 1.9 && !clipped();
      } finally {
        if (before) root.style.fontSize = before; else root.style.removeProperty("font-size");
      }
    },
  },
  {
    name: "layout mirrors under RTL",
    required: true,
    run: () => {
      requireViewport();
      const root = document.documentElement;
      const had = root.getAttribute("dir");
      try {
        root.setAttribute("dir", "ltr");
        const sbL = rect(".sidebar")!.left, readL = rect(".reading")!.left;
        root.setAttribute("dir", "rtl");
        const sbR = rect(".sidebar")!.left, readR = rect(".reading")!.left;
        const swapped = sbL < readL && sbR > readR;
        const overflow = [".sidebar", ".list", ".reading", ".toolbar", ".status"]
          .some((sel) => { const e = q(sel); return !!e && e.scrollWidth > e.clientWidth + 1; });
        return swapped && !overflow;
      } finally {
        if (had) root.setAttribute("dir", had); else root.removeAttribute("dir");
      }
    },
  },
];

export function behaviourCases(): readonly Case[] { return CASES; }
