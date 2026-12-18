import { capabilityChecks } from "./capability";
import { collationLocale } from "../lib/collate";
import { behaviourCases } from "./behaviour";
import { A11Y_I18N_CASES } from "./a11y";
import { INTERACTION_CASES } from "./interaction";
import type { CheckResult, Controls } from "./types";

/**
 * Generous on purpose. The slowest legitimate cases drive five or six sequential
 * React renders, and in a BACKGROUNDED browser tab every one of those waits is
 * throttled: `requestAnimationFrame` stops firing and `setTimeout` is clamped to
 * roughly a second. Five steps then costs five seconds, and a 4s budget failed
 * two perfectly good checks with "timed out" — a harness artefact reported as a
 * product defect.
 *
 * The shipped app never hits this: its window is mapped, under Xvfb in the
 * matrix and on a real desktop otherwise. The bound exists so a genuinely hung
 * check still yields a verdict, not to police speed.
 */
const CASE_TIMEOUT_MS = 15_000;

export interface SelfTestReport {
  readonly user_agent: string;
  readonly webkit_version: string;
  readonly device_pixel_ratio: number;
  readonly viewport: string;
  readonly collation: { readonly environment: string; readonly effective: string };
  readonly checks: readonly CheckResult[];
}

/**
 * Runs every check and reports once.
 *
 * Asynchronous, unlike the spike's harness, because driving React state and
 * reading the DOM in the same tick sees the previous render. Each case is
 * individually caught: one throwing check must not deny the run a verdict for
 * the other sixty.
 */
export async function runSelfTest(controls: Controls): Promise<SelfTestReport> {
  const checks: CheckResult[] = [...capabilityChecks()];

  for (const c of [...behaviourCases(), ...INTERACTION_CASES, ...A11Y_I18N_CASES]) {
    let passed = false;
    let detail = "";
    try {
      // Bounded. A check that never settles must not deny the run a verdict for
      // the other sixty-two — the same reason the Rust side watchdogs the
      // compose window rather than waiting on it forever. A hang is reported as
      // a failure with a reason, which is diagnosable; a hang with no verdict
      // leaves the status bar on "checking…" and says nothing at all.
      passed = await Promise.race([
        Promise.resolve(c.run(controls)).then(Boolean),
        new Promise<boolean>((_, reject) =>
          setTimeout(() => reject(new Error(`timed out after ${CASE_TIMEOUT_MS}ms`)),
            CASE_TIMEOUT_MS)),
      ]);
    } catch (e) {
      detail = e instanceof Error ? e.message : String(e);
    }
    checks.push({ name: c.name, required: c.required, passed, detail });
  }

  const ua = navigator.userAgent;
  return {
    user_agent: ua,
    webkit_version: /AppleWebKit\/([\d.]+)/.exec(ua)?.[1] ?? "?",
    device_pixel_ratio: devicePixelRatio,
    viewport: `${innerWidth}x${innerHeight}`,
    // Read from `Intl` directly, NOT from `collate.ts`, so the report says what
    // the session resolved even when the policy overrode it. Reading both from
    // the same side would make the two fields agree by construction and the
    // record worthless.
    collation: {
      environment: new Intl.Collator().resolvedOptions().locale,
      effective: collationLocale(),
    },
    checks,
  };
}

/** Hands the report to the Rust side, which prints it and sets the exit code. */
export async function reportSelfTest(report: SelfTestReport): Promise<void> {
  const tauri = (window as unknown as {
    __TAURI__?: { core?: { invoke: (c: string, a?: unknown) => Promise<unknown> } };
  }).__TAURI__;
  const invoke = tauri?.core?.invoke;
  if (!invoke) {
    console.info("[selftest] Tauri IPC unavailable — running outside the app shell");
    return;
  }
  await invoke("report_selftest", { report });
}
