/**
 * NFR-2's instrument — frame times while the list is scrolling.
 *
 * # ⚠⚠ THE REQUIREMENT IS "60 fps AT 200k ROWS" AND NOTHING MEASURED IT
 *
 * Until 2026-08-31 the list held 200 rows of a 200,000-message mailbox, so the
 * bar was blocked on a feature the roadmap called built. Virtualisation landed;
 * the app still emitted no frame times, so the bar moved from *unmeasurable* to
 * *unmeasured* and stayed there. This is the emitter.
 *
 * # ⚠ WHAT IS COUNTED, AND WHY IT IS NOT AN AVERAGE
 *
 * A mean frame time hides exactly the failure a user notices. Thirty smooth
 * frames and one 200 ms stall average out to 22 ms and read as "close enough",
 * while what the person saw was a jolt. So the summary carries the
 * DISTRIBUTION — p50, p95, p99, the worst single frame — and the share of
 * frames inside 60 fps's 16.67 ms budget. `withinBudgetPct` is the number the
 * requirement is actually about.
 *
 * # ⚠⚠ IT RUNS ONLY WHILE SCROLLING, AND ONLY WHEN ASKED
 *
 * A permanent `requestAnimationFrame` loop pins a core and stops the compositor
 * idling — it would degrade the very thing it claims to measure, and on a
 * laptop it is a battery cost for a diagnostic nobody asked for. So: the probe
 * is off unless `LM_MAIL_FRAME_PROBE` turned it on, and even then the loop runs
 * only between the first scroll event and `IDLE_MS` after the last one.
 *
 * ⚠ The FIRST delta of each burst is dropped. It spans the gap from whenever
 * the previous frame happened to the scroll starting, which is idle time rather
 * than work, and including it puts a fictional stall at the head of every run.
 */

/** 60 fps. A frame longer than this missed the budget. */
const BUDGET_MS = 1000 / 60;

/** Quiet time that ends a scroll burst. */
const IDLE_MS = 500;

/**
 * Page-fetch phases recorded during the same burst — the DIAGNOSIS half.
 *
 * ⚠⚠ NFR-2's first measurement said the virtualised list misses the budget and
 * could not say WHY. The shape of the miss was the clue: p50 was only 12 ms
 * worse than the 200-row control while p95 was 97 ms worse, which is a TAIL —
 * a few very expensive frames, not uniformly slower rendering. Discrete
 * expensive events during a scroll are page fetches, so they are what this
 * times.
 *
 * ⚠ Three phases, separately, because "the fetch is slow" would not say which
 * part to fix: `ipc` is the round trip to the store, `map` is turning 200 rows
 * into `Message`s on the main thread, and `commit` is React re-rendering after
 * the page lands. Session 29 measured NFR-1 in four phases for the same reason
 * and found 59% of it somewhere nobody was looking.
 */
interface Phase {
  ipc: number[];
  map: number[];
  commit: number[];
  /** NFR-2's SECOND budget — see [`recordListWork`]. */
  list: number[];
}

const phases: Phase = { ipc: [], map: [], commit: [], list: [] };

/**
 * ⚠⚠ Whether a burst is in progress. Module-level because [`recordListWork`] is
 * called from a component render and must be nearly free when nothing is being
 * measured — the probe is off in every ordinary run.
 */
let recording = false;

/** Called by `window.ts` for each page that lands during a scroll. */
export function recordFetch(ipc: number, map: number): void {
  phases.ipc.push(ipc);
  phases.map.push(map);
}

/**
 * NFR-2's OTHER budget: *"a hard ceiling of 8 ms for list rendering work"*.
 *
 * ⚠⚠ **FRAME TIME IS NOT LIST-RENDERING TIME**, and the requirement names both
 * separately. A frame can miss 16.6 ms because of compositing, an unrelated
 * component, or the machine — none of which is this list's fault, and none of
 * which the frame number can distinguish.
 *
 * ❗ Called from `MessageList`, timing its render body through to the layout
 * effect that follows the commit. **It fires ONLY on a commit**, which is the
 * whole design constraint: the `commit` phase this file used to carry measured
 * the gap to the next `requestAnimationFrame` and so reported its largest
 * number when the app was doing the LEAST — `commit_worst=786ms` beside a worst
 * frame of 45 ms. See the note above `resetPhases`.
 *
 * ⚠ **What it over-counts, stated rather than hidden:** the span ends after the
 * whole commit's layout effects, so work by SIBLING components in the same
 * commit is inside it. During a scroll burst the list is what re-renders, so
 * the two are close — but this is an upper bound on list work, not an exact
 * measure, and a number near the ceiling should be read that way.
 */
export function recordListWork(ms: number): void {
  if (!recording) return;
  phases.list.push(ms);
}

/**
 * ⚠⚠ REMOVED, AND THE REASON IS KEPT. This took the gap to the next
 * `requestAnimationFrame` after a page landed and called it "the React commit".
 * It is not: when nothing is scrolling, that gap is IDLE TIME. The first run
 * reported `commit_worst=786ms` beside a worst FRAME of 45 ms — two numbers
 * that cannot both describe the same moment, which is what gave it away.
 * ❗ A phase timer that is idle-sensitive reports its largest number when the
 * app is doing the least. Left as a comment rather than deleted because the
 * shape is worth recognising again.
 */

/** Start of a scroll burst — every sample below belongs to ONE burst. */
function resetPhases(): void {
  phases.ipc.length = 0;
  phases.map.length = 0;
  phases.commit.length = 0;
  phases.list.length = 0;
}

export interface FrameSummary {
  /** Frames observed across every burst. */
  readonly frames: number;
  readonly p50: number;
  readonly p95: number;
  readonly p99: number;
  readonly worst: number;
  /** Frames within 16.67 ms, as a percentage. The requirement's own question. */
  readonly withinBudgetPct: number;
  /** Scroll bursts the frames came from. */
  readonly bursts: number;
  /** Pages fetched during those bursts. */
  readonly fetches: number;
  /** Total ms in the store round trip and in the synchronous state update. */
  readonly ipcMs: number;
  readonly mapMs: number;
  /** The worst single fetch of each phase — the tail is what p95 is made of. */
  readonly ipcWorst: number;
  readonly mapWorst: number;
  /** Commits of the list during the bursts, and what they cost. */
  readonly listCommits: number;
  readonly listP95: number;
  readonly listWorst: number;
}

/** ⚠ Nearest-rank on a sorted copy. No interpolation: with ~60 samples an
 *  interpolated p99 invents a number between two real frames. */
function percentile(sorted: readonly number[], p: number): number {
  if (sorted.length === 0) return 0;
  const rank = Math.ceil((p / 100) * sorted.length) - 1;
  return sorted[Math.min(Math.max(rank, 0), sorted.length - 1)]!;
}

export function summarise(deltas: readonly number[], bursts: number): FrameSummary {
  const sorted = [...deltas].sort((a, b) => a - b);
  const within = deltas.filter((d) => d <= BUDGET_MS).length;
  const round = (n: number) => Math.round(n * 100) / 100;
  return {
    frames: deltas.length,
    p50: round(percentile(sorted, 50)),
    p95: round(percentile(sorted, 95)),
    p99: round(percentile(sorted, 99)),
    worst: round(sorted.length ? sorted[sorted.length - 1]! : 0),
    withinBudgetPct: deltas.length ? round((within / deltas.length) * 100) : 0,
    bursts,
    fetches: phases.ipc.length,
    ipcMs: round(sum(phases.ipc)),
    mapMs: round(sum(phases.map)),
    ipcWorst: round(worstOf(phases.ipc)),
    mapWorst: round(worstOf(phases.map)),
    listCommits: phases.list.length,
    listP95: round(percentile([...phases.list].sort((a, b) => a - b), 95)),
    listWorst: round(worstOf(phases.list)),
  };
}

const sum = (xs: readonly number[]) => xs.reduce((a, b) => a + b, 0);
const worstOf = (xs: readonly number[]) => (xs.length ? Math.max(...xs) : 0);

/**
 * Watch scrolling and report each burst's frame times.
 *
 * ⚠ The listener is on `document` in the CAPTURE phase because `scroll` does
 * not bubble — a bubble listener on `document` never sees a scroll inside the
 * list, and would report zero frames forever while looking correct.
 *
 * Returns a teardown.
 */
export function startFrameProbe(report: (s: FrameSummary) => void): () => void {
  let deltas: number[] = [];
  let bursts = 0;
  let running = false;
  let last = 0;
  let first = true;
  let raf = 0;
  let idle: ReturnType<typeof setTimeout> | undefined;

  const tick = (t: number) => {
    if (!running) return;
    if (first) {
      // ⚠ See the header: this delta is idle time, not work.
      first = false;
    } else {
      deltas.push(t - last);
    }
    last = t;
    raf = requestAnimationFrame(tick);
  };

  const stop = () => {
    if (!running) return;
    running = false;
    recording = false;
    cancelAnimationFrame(raf);
    if (deltas.length > 0) report(summarise(deltas, bursts));
  };

  const onScroll = () => {
    if (!running) {
      running = true;
      bursts += 1;
      first = true;
      // ⚠⚠ EACH BURST IS ITS OWN SAMPLE. These accumulated across bursts in the
      // first version, so a second scroll reported the first one's frames again
      // and every later burst was contaminated by every earlier one. With
      // run-to-run spread as wide as this environment's, independent samples
      // are the whole point of scrolling more than once.
      deltas = [];
      resetPhases();
      recording = true;
      raf = requestAnimationFrame(tick);
    }
    if (idle !== undefined) clearTimeout(idle);
    idle = setTimeout(stop, IDLE_MS);
  };

  document.addEventListener("scroll", onScroll, true);
  return () => {
    document.removeEventListener("scroll", onScroll, true);
    if (idle !== undefined) clearTimeout(idle);
    running = false;
    recording = false;
    cancelAnimationFrame(raf);
    deltas = [];
  };
}
