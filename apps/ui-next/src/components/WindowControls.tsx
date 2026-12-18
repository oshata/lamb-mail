import { Icon } from "./Icon";

export type WinAction = "minimise" | "maximise" | "close";

/**
 * §3.1: `decorations: false`, so **these are the only mouse affordance for
 * moving or closing the window**. A control the app does not draw does not
 * exist — there is no titlebar to fall back to.
 *
 * ⚠ Placement follows the desktop rather than being chosen. GNOME defaults to
 * `appmenu:close` — one button — and an app that draws three on the left by
 * fiat is a familiarity trap rather than a familiar app. The Rust side computes
 * this from the desktop; the UI's only job is to complete the *capability*
 * (§3.1 requires close to exist even where the desktop asks for no buttons).
 *
 * ⚠⚠ EXTRACTED FROM `App.tsx` 2026-08-19, because the compose window did not
 * have it. Compose runs `decorations: false` too, drew no controls, and mounts
 * `<Compose/>` rather than `<App/>` — so its `⌘W` handler never existed either.
 * It could not be closed by any means the app provided. Shared rather than
 * copied: two implementations of "the only way to close a window" is one more
 * than can be kept correct.
 */
export function WindowControls({
  side,
  order,
  onAction,
}: {
  side: string;
  order: readonly string[];
  onAction: (a: WinAction) => void;
}) {
  return (
    <div id="wincontrols" data-side={side}>
      {order.map((k) => (
        <div
          key={k}
          className={`wc wc-${k}`}
          role="button"
          tabIndex={0}
          aria-label={k === "maximise" ? "Zoom" : k[0]!.toUpperCase() + k.slice(1)}
          onClick={() => onAction(k as WinAction)}
          onKeyDown={(e) => {
            if (e.key === "Enter" || e.key === " ") {
              e.preventDefault();
              onAction(k as WinAction);
            }
          }}
        >
          <Icon name={k as WinAction} size={14} />
        </div>
      ))}
    </div>
  );
}
