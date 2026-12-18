import { useCallback, useEffect, useReducer, useRef, useState } from "react";
import { recordFetch } from "./frames";
import { loadMessages } from "./store";
import type { Sort } from "../ipc/Sort";
import type { Message } from "./types";

/**
 * A sparse window over a mailbox the store orders — 03 §5's virtualised list.
 *
 * ⚠⚠ WHY THIS EXISTS. Until 2026-08-31 the list asked for 200 rows once and
 * never asked again, so a 200,000-message mailbox showed 200 messages and
 * scrolling ended at the 200th. NFR-2 is "60 fps at 200k rows" and there were
 * no 200k rows to scroll; the roadmap called the list virtualised anyway.
 *
 * ⚠ PAGES, not rows. `list::page` is `LIMIT`/`OFFSET` and its own doc explains
 * why: fixed row heights make the scrollbar proportional, so the UI needs to
 * jump to an arbitrary offset, which keyset pagination cannot serve. A deep
 * page was measured at 1.7–3.2 ms.
 *
 * ⚠ The cache only ever GROWS within one (mailbox, sort). It is cleared when
 * either changes, because a page index means nothing under a different
 * ordering — the same offset holds different mail.
 */
/**
 * Rows per fetch.
 *
 * ✅ **200 WAS UNDER SUSPICION AND HAS BEEN CLEARED.** It stays.
 *
 * ⚠⚠ The suspicion, kept because the reasoning was reasonable and wrong: a
 * single `list_messages` round trip carrying 200 rows was measured at
 * **66–117 ms** against **0–4 ms** for the same query through `sqlite3`, and the
 * virtualiser shows about eleven rows with an overscan of eight — so a page
 * carries roughly six times what any frame can use. The inference was that the
 * excess must be costing something.
 *
 * ❗❗ **IT COSTS NOTHING MEASURABLE. `LM_PAGE_SIZES="25 50 100 200"` on a 200k
 * store, on a machine at load 1.93, gives p95 = 66–67 ms AT EVERY SIZE** —
 * identical, with within-budget between 36% and 41% and no ordering at all.
 * Total IPC across a burst differs by nearly a factor of NINE (378 ms at 25
 * rows, 44 ms at 200) and **none of it reaches frame time**.
 * `docs/spike/nfr2-page-sweep-2026-09-03-confirm.log`.
 *
 * ⚠ And the direction is the OPPOSITE of the guess: fewer, bigger fetches cost
 * LESS in total, because per-fetch cost grows sub-linearly with rows. Shrinking
 * this number makes the boundary cost worse, not better.
 *
 * ⚠⚠ **ONE EARLIER RUN SAID 100 WON AND IT DID NOT REPLICATE.** On 2026-09-02
 * page=200 measured 106 ms total / 106 ms worst; on the clean run it measured
 * 44 / 44 — a factor of 2.4 on the same quantity. The 2.4× is the noise floor of
 * this measurement, which is worth more than either number: a page-size
 * conclusion drawn from a single run is not a conclusion.
 *
 * ⚠ **Still NOT the NFR-2 remedy, which is the one part of the old note that
 * survives.** The paired control — the same list scrolled over already-cached
 * pages — showed bursts with `fetches=0` are just as slow. The sweep above says
 * the same thing four more ways.
 * ❗ Both were taken under a SOFTWARE rasteriser, so they establish that page
 * size is not the variable; they do not establish what is.
 *
 * ❗ Changed only through [`setPageSize`], and the value actually used is
 * REPORTED with every frame summary, so a measurement cannot silently be of a
 * size nobody chose.
 */
const DEFAULT_PAGE = 200;

let page = DEFAULT_PAGE;
/**
 * ⚠⚠ Latched once the first fetch is issued. The page index is `floor(row /
 * page)` and the cache is keyed by it, so changing the size with pages already
 * held would make every cached index mean something different — rows from one
 * page would be served under another's index and the list would show the wrong
 * mail without erroring. Refusing after the first fetch is cheaper than
 * invalidating, and the effective value is reported either way.
 */
let latched = false;

export function setPageSize(n: number): boolean {
  if (latched) return false;
  if (!Number.isInteger(n) || n < 1 || n > 500) return false;
  page = n;
  return true;
}

/** What the run is ACTUALLY using — reported alongside the frame summary. */
export function pageSize(): number {
  return page;
}

/** @deprecated Read [`pageSize`]; kept so the name still resolves. */
export const PAGE = DEFAULT_PAGE;

export interface MessageWindow {
  /** Rows in the mailbox, as the STORE counts them — not as many as are loaded. */
  readonly total: number;
  /** The row at an absolute index, or `undefined` while its page is in flight. */
  readonly at: (index: number) => Message | undefined;
  /** Ask for every page covering `[start, end]`. Idempotent and cheap to spam. */
  readonly ensure: (start: number, end: number) => void;
  /** True once the first page has answered, so an empty list can be told from a pending one. */
  readonly ready: boolean;
  /** Drop cached pages and re-fetch from the store without collapsing the scrollbar. */
  readonly refresh: () => void;
  /** Look up a cached message by id across fetched pages. */
  readonly findById: (id: number) => Message | undefined;
}

export function useMessageWindow(
  mailboxId: number,
  sort: Sort,
  enabled: boolean,
  /**
   * 03 §5's default view — one row per thread, from `list_threads`.
   *
   * ⚠⚠ Part of the CACHE'S IDENTITY, not just a fetch argument: grouped and
   * flat are different row sets at the same indices, so switching must clear
   * the pages exactly as switching mailbox does. It is in the reset effect's
   * dependencies for that reason.
   */
  grouped = false,
): MessageWindow {
  const [total, setTotal] = useState(0);
  const [ready, setReady] = useState(false);
  // ⚠ A counter, not the map itself, in state. The pages live in a ref because
  // a page arriving must not replace an object every row then re-renders
  // against; the counter is what tells React something changed.
  const [, bump] = useReducer((n: number) => n + 1, 0);
  const pages = useRef(new Map<number, readonly Message[]>());
  const inflight = useRef(new Set<number>());
  // ⚠⚠ Guards against a page from the PREVIOUS mailbox landing after the
  // switch. Without it a slow first page overwrites the new mailbox's rows and
  // the user sees another mailbox's mail under this mailbox's name.
  const epoch = useRef(0);

  useEffect(() => {
    epoch.current += 1;
    pages.current.clear();
    inflight.current.clear();
    setTotal(0);
    setReady(false);
    bump();
  }, [mailboxId, sort, grouped]);

  const ensure = useCallback(
    (start: number, end: number) => {
      if (!enabled) return;
      const mine = epoch.current;
      const size = pageSize();
      const first = Math.max(0, Math.floor(start / size));
      const last = Math.floor(Math.max(start, end) / size);
      for (let p = first; p <= last; p++) {
        if (pages.current.has(p) || inflight.current.has(p)) continue;
        inflight.current.add(p);
        // ⚠ Timed in three phases — see `recordFetch`. The stopwatch starts
        // before the invoke rather than inside `loadMessages`, so the IPC
        // figure includes what the boundary itself costs and not only the
        // query.
        const t0 = performance.now();
        latched = true;
        void loadMessages(mailboxId, sort, p * size, size, grouped).then((res) => {
          const t1 = performance.now();
          if (epoch.current !== mine) return;
          inflight.current.delete(p);
          if (!res) return;
          pages.current.set(p, res.messages);
          // ⚠ The store's count, every time rather than once: a mailbox that is
          // syncing grows under the list, and a total captured on the first
          // page would leave the scrollbar describing a mailbox that no longer
          // exists.
          setTotal(res.total);
          setReady(true);
          bump();
          const t2 = performance.now();
          // ⚠ `t1 - t0` is the round trip INCLUDING `rowToMessage` over 200
          // rows, which happens inside `loadMessages` before it resolves; the
          // map figure is reported as part of it rather than pretended to be
          // separable from here. `t2 - t1` is the synchronous state update, and
          // the React COMMIT it schedules is measured separately — see
          // `recordCommit`, which runs after the render it caused.
          recordFetch(t1 - t0, t2 - t1);
        });
      }
    },
    [mailboxId, sort, enabled, grouped],
  );

  // ⚠⚠ THE BOOTSTRAP, AND WITHOUT IT THIS DEADLOCKS. The virtualiser asks for
  // pages covering the rows it is rendering; it renders rows only if `count`
  // is non-zero; and `count` is the total, which arrives with the first page.
  // Nothing ever asks for it, so the list stays empty at "0 messages" over a
  // 200,000-message mailbox. Measured on the rig 2026-08-31 — the screenshot
  // showed an empty list beside a sidebar reading INBOX 200000.
  useEffect(() => {
    if (enabled) ensure(0, 0);
  }, [enabled, ensure]);

  const at = useCallback((index: number): Message | undefined => {
    const size = pageSize();
    const held = pages.current.get(Math.floor(index / size));
    return held?.[index % size];
  }, []);

  const refresh = useCallback(() => {
    epoch.current += 1;
    pages.current.clear();
    inflight.current.clear();
    bump();
    if (enabled) ensure(0, 0);
  }, [enabled, ensure]);

  const findById = useCallback((id: number): Message | undefined => {
    for (const p of pages.current.values()) {
      const hit = p.find((m) => m.id === id);
      if (hit) return hit;
    }
    return undefined;
  }, []);

  return { total, at, ensure, ready, refresh, findById };
}
