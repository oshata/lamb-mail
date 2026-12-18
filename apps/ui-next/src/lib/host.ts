import type { ButtonLayout } from "../ipc/ButtonLayout";

/**
 * The Rust side of the boundary, typed by the generated `src/ipc/*` types.
 *
 * `withGlobalTauri` is on, so commands arrive as `window.__TAURI__.core.invoke`
 * rather than through `@tauri-apps/api`. That is the pattern the spike used and
 * it needs no dependency, which matters for a bundle that has to stay inside
 * NFR-9's budget.
 *
 * Every call has to survive **not** running under Tauri. The self-test runs in
 * a plain browser tab during development, and a UI that throws there is a UI
 * that cannot be iterated on. Absence is a normal state, not an error state —
 * so each accessor returns a documented fallback and says where it came from.
 */
type Invoke = (cmd: string, args?: unknown) => Promise<unknown>;

function invoker(): Invoke | undefined {
  return (window as unknown as {
    __TAURI__?: { core?: { invoke: Invoke } };
  }).__TAURI__?.core?.invoke;
}

export const underTauri = (): boolean => invoker() !== undefined;

/**
 * Calls a Rust command, or returns `undefined` when not running under Tauri.
 *
 * Deliberately NOT throwing on absence: the self-test runs in a plain browser
 * tab during development, where there is no backend, and a check that throws
 * there is a check nobody can iterate on. The caller decides whether absence is
 * a skip or a failure — and in the matrix it is neither, because the matrix
 * always runs the packaged binary.
 */
export async function callHost<T>(cmd: string, args?: unknown): Promise<T | undefined> {
  const invoke = invoker();
  if (!invoke) return undefined;
  return (await invoke(cmd, args)) as T;
}

const ALL = ["minimise", "maximise", "close"] as const;

/**
 * Keeps the desktop's side and order, but never ships fewer than three controls.
 *
 * **Modern GNOME defaults to `appmenu:close`** — close only, no minimise, no
 * maximise. Honouring that literally is correct for an app with a
 * server-side-decorated titlebar, and wrong for this one: `decorations: false`
 * (03 §3.1) means the window manager draws *nothing*, so a missing minimise
 * button is not a minimise button somewhere else — it is no way to minimise at
 * all. That is the exact fault that made the first build unusable.
 *
 * So the desktop decides **placement**, which is what varies between desktops
 * and what a user has an opinion about, and the app guarantees **capability**,
 * which it must because it owns the whole window. Missing controls are appended
 * in the conventional order rather than inserted, so a desktop that asked for
 * `close` first still gets `close` first.
 *
 * Measured, not assumed: linuxmintd/mint22-amd64 carries the GNOME schema and
 * returns `appmenu:close`, which rendered a single button until this existed.
 */
export function completeOrder(order: readonly string[]): string[] {
  const kept = order.filter((o): o is (typeof ALL)[number] => (ALL as readonly string[]).includes(o));
  return [...kept, ...ALL.filter((a) => !kept.includes(a))];
}

/**
 * Where the window manager puts its button cluster.
 *
 * The fallback deliberately matches `wm_button_layout`'s own fallback in
 * `main.rs` — right side, minimise/maximise/close — so a browser session and a
 * defaulted desktop session look the same, and `source` says "unavailable"
 * rather than claiming the desktop was asked.
 */
export async function buttonLayout(): Promise<ButtonLayout> {
  const invoke = invoker();
  if (!invoke) {
    return { side: "right", order: ["minimise", "maximise", "close"], source: "unavailable" };
  }
  try {
    const l = (await invoke("wm_button_layout")) as ButtonLayout;
    return { ...l, order: completeOrder(l.order) };
  } catch {
    return { side: "right", order: ["minimise", "maximise", "close"], source: "error" };
  }
}

/**
 * `ctrl` on KDE, `super` elsewhere — decided in Rust, not here.
 *
 * 03 §12 splits this because on a default Plasma session 11 of the 30 specified
 * bindings are compositor grabs: KWin takes them before the app sees them, and
 * on Wayland the app can neither override nor observe that. Duplicating the
 * decision in TypeScript would let the two answers drift, and the one the user
 * feels is whichever the key handler used.
 */
export async function modifierDefault(): Promise<"ctrl" | "super"> {
  const invoke = invoker();
  if (!invoke) return "ctrl";
  try {
    const m = await invoke("modifier_default");
    return m === "super" ? "super" : "ctrl";
  } catch {
    return "ctrl";
  }
}

/**
 * Whether this launch asked to be verified.
 *
 * The self-test drives the real UI — theme, layout, sidebar, menu bar, root
 * font size, RTL — which is exactly why it catches things that inspection
 * cannot. It used to run on EVERY mount, so an ordinary launch repainted the
 * whole window 13 times in 1.58 s, including single-frame flashes of the light
 * palette between dark ones. Measured, not inferred.
 *
 * Two ways to ask, and both are needed:
 *
 * - `--selftest` on the binary, which the matrix always passes. Read back
 *   through the Rust command.
 * - `?selftest=1` in the URL, for a browser session, where there is no Rust to
 *   ask. Without this the browser could no longer reproduce what the AppImage
 *   does, and that equivalence is the reason the suite lives in the frontend at
 *   all rather than in a separate harness.
 *
 * ⚠ The query string is checked FIRST and synchronously, so a browser run never
 * depends on a failed `invoke` round trip to decide. Absence is a normal state
 * here, as everywhere else in this file: not under Tauri and no parameter means
 * "nobody asked", which is the quiet, correct answer for a user's launch.
 */
export async function selftestRequested(): Promise<boolean> {
  if (/[?&]selftest=1\b/.test(location.search)) return true;
  const invoke = invoker();
  if (!invoke) return false;
  try {
    return (await invoke("selftest_requested")) === true;
  } catch {
    return false;
  }
}

/** Window commands, granted individually in `capabilities/window-controls.json`. */
export async function windowCommand(action: "minimise" | "maximise" | "close"): Promise<boolean> {
  const invoke = invoker();
  if (!invoke) return false;
  const cmd =
    action === "minimise"
      ? "plugin:window|minimize"
      : action === "maximise"
        ? "plugin:window|toggle_maximize"
        : "plugin:window|close";
  try {
    await invoke(cmd, {});
    return true;
  } catch {
    return false;
  }
}
