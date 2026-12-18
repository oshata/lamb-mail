import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { App } from "./App";
import { Compose } from "./components/Compose";
import { applyAppearancePrefs } from "./lib/prefs";
import { setPageSize } from "./lib/window";
import "./tokens.css";
import "./components.css";

/**
 * §7: the same document is either the main window or the compose window,
 * chosen by the query string the Rust side opens it with.
 *
 * Decided before anything renders, because it governs what mounts and — the
 * part that matters for the harness — whether the self-test runs. Two windows
 * both reporting would give the matrix two verdicts for one launch.
 *
 * `#compose` is accepted as well: some hosts drop the query, and a mode that
 * can only be reached one way is a mode that cannot be checked.
 */
const isCompose =
  /[?&]compose=1/.test(location.search) || location.hash === "#compose";

/**
 * ⚠⚠ **`LM_MAIL_THEME` HAD BEEN DEAD SINCE THE REACT PORT.** Found on the
 * viewport rig 2026-08-19 while trying to use it.
 *
 * `main.rs` evaluates `window.__setTheme('<mode>')` from `on_page_load`, and
 * carries a comment explaining why it does so there rather than in `setup()`.
 * The function it calls **did not exist anywhere in this application** — a
 * whole-tree search across every commit finds `__setTheme` only in `main.rs`
 * itself. It was defined by the shell the React port replaced, and the
 * committed `docs/spike/mode-*.png` were captured against that shell, which is
 * why they are genuinely light, dark and OLED and why nothing looked wrong.
 *
 * `window.eval` on a missing function throws inside the page and Tauri's
 * `let _ =` discards the Result, so the failure had no output anywhere.
 *
 * This is the stub half of the fix, and it is here rather than in `App` for the
 * reason `main.rs`'s own comment worries about: `on_page_load` can fire before
 * React has mounted, and a function only installed by a component would still
 * be missing. This records the request; `App` applies it on mount and then
 * replaces this with the real setter.
 */
declare global {
  interface Window {
    __setTheme?: (mode: "light" | "dark" | "oled") => void;
    __pendingTheme?: "light" | "dark" | "oled";
    /** ⚠ Evaluated by `main.rs` under `LM_MAIL_SHOW_ADDRESSES`. Undeclared and
     *  undefined until 2026-08-31, so that variable did nothing for as long as
     *  it has existed. */
    __setAddresses?: (on: boolean) => void;
    /** ⚠ Evaluated by `main.rs` under `LM_MAIL_OPEN_SETTINGS`, which
     *  `packaging/screenshot.sh` passes to photograph the Settings sheet. Same
     *  story: the eval threw and the screenshot showed the main window. */
    __openSettings?: () => void;
    /** 03 §5's list is virtualised only when flat; Group by Thread is on by
     *  default, so NFR-2 needs a way to turn it off without a menu click. */
    __setGrouped?: (on: boolean) => void;
    /** NFR-2's frame probe — evaluated by `main.rs` under
     *  `LM_MAIL_FRAME_PROBE`. Off by default; see `lib/frames.ts`. */
    __frameProbe?: (on: boolean) => void;
    /** Rows per fetch, for the PAGE-size experiment — `LM_MAIL_PAGE_SIZE`. */
    __setPageSize?: (n: number) => void;
    __loadComposeSeed?: (mode: "reply" | "reply_all" | "forward", messageId: number) => void;
    __pendingAddresses?: boolean;
    __pendingFrameProbe?: boolean;
    __pendingSettings?: boolean;
    __pendingGrouped?: boolean;
  }
}
// ⚠⚠ THE STUBS, AND THE SECOND HALF OF THE SAME LESSON. Defining these three
// in `App`'s mount effect was measured NOT TO WORK on 2026-08-31: `on_page_load`
// fires before React mounts, so the eval still found nothing and the Settings
// sheet still did not open. The paragraph above says exactly that about
// `__setTheme` — and the fix for the other three was written without reading
// it, then corrected by taking the after-screenshot instead of assuming.
// ❗ A stub that RECORDS is what makes the timing irrelevant.
window.__setAddresses = (on) => {
  window.__pendingAddresses = on;
};
window.__openSettings = () => {
  window.__pendingSettings = true;
};
window.__setGrouped = (on) => {
  window.__pendingGrouped = on;
};
// ⚠ Records rather than acts, like the three above. `on_page_load` beats
// React's mount, so the real setter does not exist yet when this is evaluated.
window.__frameProbe = (on) => {
  window.__pendingFrameProbe = on;
};
// ⚠⚠ APPLIED IMMEDIATELY, not recorded as pending like the others — and that is
// the difference that matters. `setPageSize` LATCHES once the first fetch is
// issued, so a value applied on React's mount could arrive after the bootstrap
// page and be silently refused. Calling straight through means it lands during
// `on_page_load`, before anything has fetched.
// ⚠ The refusal is not silent either way: the size actually in force is
// reported with every frame summary, so a run can never be of a page nobody
// chose.
window.__setPageSize = (n) => {
  void setPageSize(n);
};
window.__setTheme = (mode) => {
  window.__pendingTheme = mode;
};

const el = document.getElementById("root");
if (!el) throw new Error("#root missing from index.html");

applyAppearancePrefs();
document.body.dataset["window"] = isCompose ? "compose" : "main";

createRoot(el).render(
  <StrictMode>{isCompose ? <Compose /> : <App />}</StrictMode>,
);

// ⚠⚠ The readiness signal MOVED INTO `<Compose/>` on 2026-08-19 and this note
// is why. It used to fire from here, right after `render()`, and it now has to
// report what the component DREW — which from here is unknowable: React 19
// commits asynchronously, so a `requestAnimationFrame` callback runs before the
// DOM exists. Measured, not reasoned: the first version reported `controls=0`
// against a window whose controls were plainly on screen in a screenshot. A
// check that reports zero for a correct UI would have failed all nine matrix
// images for no reason. The component reports from an effect instead, which
// runs after commit by definition.
