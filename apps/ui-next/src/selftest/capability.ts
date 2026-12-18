import type { CheckResult } from "./types";

const supports = (prop: string, value: string): boolean =>
  typeof CSS !== "undefined" && CSS.supports(prop, value);

/**
 * The single-argument form, which takes a full condition rather than a
 * property/value pair. `CSS.supports("selector(&)", "")` is the two-argument
 * form and is always false — porting it that way turned a supported feature
 * into a reported gap, which is a check lying rather than an engine limitation.
 */
const supportsCondition = (condition: string): boolean => {
  try { return typeof CSS !== "undefined" && CSS.supports(condition); }
  catch { return false; }
};

const ok = (name: string, required: boolean, passed: boolean): CheckResult => ({
  name, required, passed, detail: "",
});

/**
 * Does text actually occupy space?
 *
 * ⚠⚠ **ADDED 2026-08-28, AFTER EIGHT OF THE NINE MATRIX IMAGES SPENT THEIR
 * ENTIRE EXISTENCE WITH NO FONTS INSTALLED.** `test-matrix.sh` provisioned an X
 * server, a session bus and the graphics libraries and never a font package, so
 * `system-ui` resolved to nothing and EVERY GLYPH RENDERED AT ZERO ADVANCE
 * WIDTH. A span containing "Favourites" measured 0x12 — correct height, no
 * width.
 *
 * ❗ **NOTHING CAUGHT IT BECAUSE NOTHING HAD EVER MEASURED TEXT.** The two
 * font-related checks above ask whether an API exists (`FontFace`) or whether a
 * property parses (`font-feature-settings`) — both answer yes on a machine with
 * no fonts at all. Every colour, class and semantic check was unaffected, which
 * is why the estate looked healthy. When a check finally did measure a width,
 * it read as a defect in that check for two rounds and cost two nine-image runs
 * before a CONTROL — measure a second, unrelated text node — settled it.
 *
 * ⚠ So this is deliberately the crudest possible probe: put known text on the
 * page and ask whether it is wider than nothing. It is `required`, because an
 * environment where text has no width can still pass every other check here
 * while making every layout claim in the suite meaningless.
 * ⚠ It reports the resolved family on failure. "No fonts" and "the font I asked
 * for is missing and the fallback is empty" look identical from a zero, and the
 * fix is different for each.
 */
function textOccupiesSpace(): CheckResult {
  const probe = document.createElement("span");
  // ⚠ Latin capitals with obvious advance width, and `white-space: nowrap` so a
  // narrow container cannot collapse the measurement into a wrap.
  probe.textContent = "MMMMMMMMMM";
  probe.style.cssText =
    "position:absolute;left:-9999px;top:0;white-space:nowrap;font:16px system-ui";
  document.body.appendChild(probe);
  const width = probe.getBoundingClientRect().width;
  const family = getComputedStyle(probe).fontFamily;
  probe.remove();
  return {
    name: "text occupies space (a font is actually installed)",
    required: true,
    passed: width > 0,
    detail:
      width > 0
        ? ""
        : `10 capitals at 16px measured ${width}px wide; resolved family '${family}'.` +
          " No usable font — every layout assertion in this suite is meaningless here.",
  };
}

/**
 * Engine capability checks — the original purpose of the spike's self-test.
 *
 * These ask what WebKitGTK can do, not what this app does with it. They are
 * synchronous and touch no application state, which is why they can run before
 * anything is interacted with.
 */
export function capabilityChecks(): CheckResult[] {
  const es2022 =
    typeof [].at === "function" &&
    typeof Object.hasOwn === "function" &&
    typeof structuredClone === "function";

  return [
    ok("backdrop-filter (sidebar vibrancy)", true,
       supports("backdrop-filter", "blur(30px)") ||
       supports("-webkit-backdrop-filter", "blur(30px)")),
    ok("CSS custom properties (design tokens)", true, supports("--x", "0")),
    ok("CSS grid", true, supports("display", "grid")),
    ok("flexbox gap", true, supports("gap", "10px")),
    ok("logical properties (RTL layout)", true, supports("padding-inline-start", "8px")),
    ok("position: sticky", true, supports("position", "sticky")),
    ok("transform + transition (motion)", true,
       supports("transform", "rotate(90deg)") && supports("transition", "all 120ms")),
    ok("prefers-color-scheme", true, matchMedia("(prefers-color-scheme: dark)").media !== "not all"),
    ok("prefers-reduced-motion", true,
       matchMedia("(prefers-reduced-motion: reduce)").media !== "not all"),
    ok("font-feature-settings (Inter variants)", true,
       supports("font-feature-settings", '"cv05" 1')),
    ok("WOFF2", true, typeof FontFace === "function"),
    ok("IntersectionObserver (list virtualisation)", true,
       typeof IntersectionObserver === "function"),
    ok("ResizeObserver (pane resizing)", true, typeof ResizeObserver === "function"),
    ok("CSS contain (list perf)", true, supports("contain", "strict")),
    ok("ES2022 (at/hasOwn/structuredClone)", true, es2022),
    ok("custom scheme fetch (message body frame)", true,
       typeof fetch === "function" && typeof URL === "function"),
    // ⚠ Not an `ok(...)` line: it MEASURES rather than asking an API, and it
    // carries a detail. See the function's own note for what it cost to learn.
    textOccupiesSpace(),

    // Optional: recorded as findings rather than gates.
    ok(":has() selector", false, supportsCondition("selector(:has(*))")),
    ok("container queries", false, supports("container-type", "inline-size")),
    ok("color-mix()", false, supports("color", "color-mix(in srgb, red, blue)")),
    ok("CSS nesting", false, supportsCondition("selector(&)")),
    ok("content-visibility", false, supports("content-visibility", "auto")),
    ok("scrollbar-gutter", false, supports("scrollbar-gutter", "stable")),
    ok("text-wrap: balance", false, supports("text-wrap", "balance")),
    ok("View Transitions API", false, typeof document.startViewTransition === "function"),
    ok("backdrop-filter: saturate", false, supports("backdrop-filter", "saturate(180%)")),
  ];
}
