import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { useVirtualizer } from "@tanstack/react-virtual";
import { compareText } from "../lib/collate";
import type { MessageWindow } from "../lib/window";
import type { Message, SortKey } from "../lib/types";
import { formatListDate } from "../lib/format";
import { describe, isEmpty, matches, type Query } from "../lib/query";
import { Icon } from "./Icon";
import { recordListWork } from "../lib/frames";

export type ContextMessageAction =
  | "reply"
  | "replyAll"
  | "forward"
  | "toggleRead"
  | "toggleFlag"
  | "archive"
  | "junk"
  | "delete";

interface Props {
  readonly messages: readonly Message[];
  readonly selection: ReadonlySet<number>;
  readonly openThreads: ReadonlySet<number>;
  readonly grouped: boolean;
  readonly sortbar: boolean;
  readonly sort: SortKey;
  readonly query: Query;
  /** Whether the last store-backed search went through `messages_fts`.
   *  `undefined` on the fixture path and when no search is active. */
  readonly searchUsedIndex?: boolean;
  readonly onSelect: (id: number, mods: { range: boolean; toggle: boolean }) => void;
  readonly onToggleThread: (id: number) => void;
  readonly onSort: (k: SortKey) => void;
  readonly onToggleGrouped: () => void;
  readonly onContextAction?: (action: ContextMessageAction) => void;
  readonly moveTargets?: readonly { readonly id: number; readonly name: string }[];
  readonly onMoveTo?: (destMailboxId: number) => void;
  /**
   * 03 §5's virtualised path — the store's row count and a sparse accessor.
   *
   * ⚠⚠ USED ONLY WHEN THE STORE CAN ORDER THE WHOLE MAILBOX, i.e. flat and
   * unsearched. The three cases it is NOT used for, each because the row set
   * the user sees is not the row set the store can page:
   *   · **grouped** — 03 §5 says a threaded row shows the LATEST message with a
   *     count chevron, which is one row per THREAD. `list::page` pages
   *     messages, so collapsing threads client-side changes how many rows exist
   *     and breaks the index the virtualiser scrolls by. That needs a
   *     thread-collapsed page from the store; `threads` already carries
   *     `last_date`, `message_count` and an index on the first, so the query
   *     exists to be written. It is NOT written, and grouping is ON BY DEFAULT.
   *   · **searching** — results are their own ordered set, already server-side
   *     and already one page.
   *   · **sort = subject** — `Sort` is `dateReceived | sender`. There is no
   *     subject ordering in the store, and sorting one loaded page by subject
   *     while claiming to show a 200k list would be a lie the user cannot see.
   */
  readonly window?: MessageWindow;
}

/** 03 §5: fixed row heights per density, so scroll position math is exact. */
const ROW_H = 72;

const SORTS: Record<SortKey, (a: Message, b: Message) => number> = {
  date: (a, b) => b.ts - a.ts,
  from: (a, b) => compareText(a.from.name, b.from.name),
  subject: (a, b) => compareText(a.subject, b.subject),
};

export function MessageList(p: Props) {
  // NFR-2's second budget: "a hard ceiling of 8 ms for list rendering work".
  //
  // ⚠⚠ Timed from the START of this render body to AFTER the commit's layout
  // effects, which is as close as a component can get to "what this list cost
  // this frame" without a profiling build of React.
  // ❗ `useLayoutEffect`, NOT `useEffect`: layout effects run BEFORE the browser
  // paints, so the span ends where the frame's work ends. A passive effect runs
  // after paint and would fold idle time into the number — which is exactly how
  // the `commit` phase this replaces reported 786 ms beside a 45 ms frame.
  // ⚠ `recordListWork` returns immediately unless a scroll burst is being
  // measured, so this costs one `performance.now()` in an ordinary run.
  const renderStart = performance.now();
  useLayoutEffect(() => {
    recordListWork(performance.now() - renderStart);
  });

  const searching = !isEmpty(p.query);

  // A child appears only under an expanded parent — but while a search is
  // active it appears on its own merits. Search that silently skips replies
  // inside collapsed threads is search that cannot be trusted.
  const visible = p.messages.filter(
    (m) =>
      matches(m, p.query) &&
      (searching || m.parent === undefined || p.openThreads.has(m.parent)),
  );

  const sorted = [...visible].sort(SORTS[p.sort]);

  // Display order is computed, not assumed: children are placed under their
  // parent here rather than requiring the fixture array to be hand-sorted,
  // which would break the moment a message arrived out of order.
  const rows: Message[] = [];
  if (p.grouped && !searching) {
    const present = new Set(sorted.map((m) => m.id));
    for (const m of sorted) {
      if (m.parent !== undefined && present.has(m.parent)) continue;
      rows.push(m);
      for (const c of sorted) if (c.parent === m.id) rows.push(c);
    }
  } else {
    rows.push(...sorted);
  }

  const now = Date.now();

  // ⚠⚠ THE VIRTUALISED PATH ENGAGES ONLY WHEN THE STORE CAN ORDER THE WHOLE
  // MAILBOX — see `Props.window` for the three cases it cannot, and note that
  // one of them (grouping) is ON BY DEFAULT. The caller decides; this is a
  // second guard so the component cannot be handed a window it must not use.
  // ⚠ `!p.grouped` removed with migration 0010 — the store pages threads now,
  // so grouped is a virtualisable view like the flat one. Searching still is
  // not: results are their own ordered set.
  const virtual = p.window !== undefined && !searching;
  const scroller = useRef<HTMLDivElement>(null);
  const [ctxMenu, setCtxMenu] = useState<{
    x: number;
    y: number;
    unread: boolean;
    flagged: boolean;
  } | null>(null);

  useEffect(() => {
    if (!ctxMenu) return;
    const close = () => setCtxMenu(null);
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") close();
    };
    window.addEventListener("pointerdown", close);
    window.addEventListener("keydown", onKey);
    return () => {
      window.removeEventListener("pointerdown", close);
      window.removeEventListener("keydown", onKey);
    };
  }, [ctxMenu]);

  const onRowContextMenu = (e: React.MouseEvent, m: Message) => {
    if (!p.onContextAction) return;
    e.preventDefault();
    if (!p.selection.has(m.id)) {
      p.onSelect(m.id, { range: false, toggle: false });
    }
    setCtxMenu({
      x: Math.min(e.clientX, window.innerWidth - 210),
      y: Math.min(e.clientY, window.innerHeight - 280),
      unread: Boolean(m.unread),
      flagged: Boolean(m.flagged),
    });
  };
  // ⚠ Hooks run on every render, so the virtualiser is constructed either way
  // and simply counts zero rows when it is not driving the list.
  const rowWindow = useVirtualizer({
    count: virtual ? p.window!.total : 0,
    getScrollElement: () => scroller.current,
    estimateSize: () => ROW_H,
    // ⚠ Eight rows either side. Enough that a fast wheel does not expose a
    // placeholder on this machine, small enough that the ~30 DOM rows 03 §5
    // promises stays true.
    overscan: 8,
  });
  const items = rowWindow.getVirtualItems();
  // ⚠ Asking during render, not in an effect: the pages are wanted for the
  // frame being built, and `ensure` is idempotent and returns immediately for
  // pages already held or already in flight.
  if (virtual && items.length > 0) {
    p.window!.ensure(items[0]!.index, items[items.length - 1]!.index);
  }

  return (
    <div
      className="list"
      ref={scroller}
      role="grid"
      aria-label="Messages"
      // ⚠⚠ THE TRUE SET, NOT THE RENDERED WINDOW — 03 §5 §534 says so in
      // words, and this was `p.messages.length` while the store held 200,000
      // and the list held 200. A screen reader announced "row 3 of 200".
      aria-rowcount={virtual ? p.window!.total : p.messages.length}
    >
      {/* §5 said this header "appears on hover". It did, by switching from
          `display: none` to `display: flex` — so it ENTERED THE LAYOUT and
          shoved every row down ~26px the moment the pointer crossed the list,
          then back on the way out. Rows moved under the cursor, which is how a
          click lands on a message the user was not pointing at.

          It is now shown only when asked. Nothing is lost by that: every
          control in here — the three sorts and Group by Thread — is already in
          the View menu, so this bar was always a second way to reach them
          rather than the only one. */}
      <div className={`lhead${p.sortbar ? " on" : ""}`}>
        <span className="lhead-l">Sort</span>
        {(["date", "from", "subject"] as const).map((k) => (
          <span
            key={k}
            className={`lhead-o${p.sort === k ? " on" : ""}`}
            role="button"
            tabIndex={0}
            onClick={() => p.onSort(k)}
          >
            {k[0]!.toUpperCase() + k.slice(1)}
          </span>
        ))}
        <span
          className={`lhead-o${p.grouped ? " on" : ""}`}
          role="button"
          tabIndex={0}
          style={{ marginInlineStart: "auto" }}
          onClick={p.onToggleGrouped}
        >
          Group by thread
        </span>
      </div>

      {virtual ? (
        // 03 §5: "A 200k-row mailbox renders ~30 DOM rows."
        <div className="vrows" style={{ height: `${rowWindow.getTotalSize()}px` }}>
          {items.map((item) => {
            const m = p.window!.at(item.index);
            return (
              <div
                key={item.key}
                className="vrow"
                style={{ transform: `translateY(${item.start}px)`, height: `${ROW_H}px` }}
              >
                {m ? (
                  <Row m={m} index={item.index} now={now} p={p} onContextMenu={onRowContextMenu} />
                ) : (
                  // ⚠ A placeholder of the SAME HEIGHT, and it says what it is.
                  // A row that renders nothing would let the scrollbar lie
                  // about where the mail is while a page is in flight.
                  <div
                    className="msg msg-pending"
                    role="row"
                    aria-rowindex={item.index + 1}
                    aria-busy="true"
                  />
                )}
              </div>
            );
          })}
        </div>
      ) : rows.length === 0 ? (
        // §5: empty states are specific. "No messages" and "nothing matched a
        // search" are different situations and one string hides which.
        //
        // ⚠⚠ THE COMMENT ABOVE WAS TRUE AND THE CODE BELOW IT WAS NOT, until
        // 2026-08-19. Both cases rendered "No results / Nothing matches …",
        // which told a user with an empty mailbox that their SEARCH had failed
        // — and named a search they had not typed. It was invisible because
        // nothing could produce an empty list: the fixture always had five
        // messages, and the only way to empty it was to filter, which is the
        // other case. It appeared the moment the list started reading a real,
        // empty store.
        isEmpty(p.query) ? (
          <div className="empty">
            <div className="empty-title">No messages</div>
            <div className="empty-sub">This mailbox is empty</div>
          </div>
        ) : (
          <div className="empty">
            <div className="empty-title">No results</div>
            <div className="empty-sub">Nothing matches {describe(p.query)}</div>
            {/* ⚠⚠ A THIRD SITUATION, AND THE HONEST WORDING IS DELIBERATE.
                Migration 0005 could not rebuild `messages_fts` without
                emptying it, so a store created before 2026-08-21 holds its
                mail and no index for it. ⚠ 0006 emptied it a second time, to
                split `to:` from `cc:` — which is why the wording names no
                version: "before this store was upgraded" stays true however
                many times the index has had to be rebuilt, and a string that
                named 0005 would have needed editing today. Zero rows from a text query therefore
                means EITHER nothing matched OR that mail was never indexed —
                and this component cannot tell which, so it says so rather than
                picking one. Claiming "your index is empty" would be wrong for
                every new store; saying only "nothing matches" is what sends a
                user hunting for mail they can see in the list. 06 §4 records
                the backfill as the named prerequisite that removes this. */}
            {p.searchUsedIndex === true && (
              <div className="empty-sub">
                Mail received before this store was upgraded is not indexed and
                cannot be found by text.
              </div>
            )}
          </div>
        )
      ) : (
        rows.map((m, i) => (
          <Row key={m.id} m={m} index={i} now={now} p={p} onContextMenu={onRowContextMenu} />
        ))
      )}

      {ctxMenu && p.onContextAction && (
        <div
          className="dropdown ctx-menu"
          role="menu"
          style={{ left: ctxMenu.x, top: ctxMenu.y }}
          onPointerDown={(e) => e.stopPropagation()}
        >
          {(
            [
              ["reply", "Reply"],
              ["replyAll", "Reply All"],
              ["forward", "Forward"],
            ] as const
          ).map(([act, label]) => (
            <button
              key={act}
              type="button"
              role="menuitem"
              className="mi ctx-item"
              onClick={() => {
                p.onContextAction!(act);
                setCtxMenu(null);
              }}
            >
              <span className="mcheck" />
              <span>{label}</span>
              <span className="maccel" />
            </button>
          ))}
          <div className="msep" />
          <button
            type="button"
            role="menuitem"
            className="mi ctx-item"
            onClick={() => {
              p.onContextAction!("toggleRead");
              setCtxMenu(null);
            }}
          >
            <span className="mcheck" />
            <span>{ctxMenu.unread ? "Mark as Read" : "Mark as Unread"}</span>
            <span className="maccel" />
          </button>
          <button
            type="button"
            role="menuitem"
            className="mi ctx-item"
            onClick={() => {
              p.onContextAction!("toggleFlag");
              setCtxMenu(null);
            }}
          >
            <span className="mcheck" />
            <span>{ctxMenu.flagged ? "Remove Flag" : "Flag"}</span>
            <span className="maccel" />
          </button>
          <div className="msep" />
          <button
            type="button"
            role="menuitem"
            className="mi ctx-item"
            onClick={() => {
              p.onContextAction!("archive");
              setCtxMenu(null);
            }}
          >
            <span className="mcheck" />
            <span>Archive</span>
            <span className="maccel" />
          </button>
          <button
            type="button"
            role="menuitem"
            className="mi ctx-item"
            onClick={() => {
              p.onContextAction!("junk");
              setCtxMenu(null);
            }}
          >
            <span className="mcheck" />
            <span>Mark as Junk</span>
            <span className="maccel" />
          </button>
          <button
            type="button"
            role="menuitem"
            className="mi ctx-item"
            onClick={() => {
              p.onContextAction!("delete");
              setCtxMenu(null);
            }}
          >
            <span className="mcheck" />
            <span>Delete</span>
            <span className="maccel" />
          </button>
          {p.moveTargets && p.moveTargets.length > 0 && p.onMoveTo && (
            <>
              <div className="msep" />
              <div className="ctx-subhead">Move to</div>
              {p.moveTargets.slice(0, 6).map((t) => (
                <button
                  key={t.id}
                  type="button"
                  role="menuitem"
                  className="mi ctx-item"
                  onClick={() => {
                    p.onMoveTo!(t.id);
                    setCtxMenu(null);
                  }}
                >
                  <span className="mcheck" />
                  <span>{t.name}</span>
                  <span className="maccel" />
                </button>
              ))}
            </>
          )}
        </div>
      )}
    </div>
  );
}

/**
 * One row, shared by the paged and the virtualised paths.
 *
 * ⚠⚠ `index` is the row's POSITION, and `aria-rowindex` is 1-based. It used to
 * be `m.id + 1` — a message id, which is not a position and is not even
 * monotonic in display order. 03 §5 §534 wants a screen reader to announce
 * where you are in the list; a database key announces where the row was
 * inserted.
 */
function Row(props: {
  m: Message;
  index: number;
  now: number;
  p: Props;
  onContextMenu: (e: React.MouseEvent, m: Message) => void;
}) {
  const { m, index, now, p, onContextMenu } = props;
  return (
    <div
      className={`msg${p.grouped && m.parent !== undefined ? " child" : ""}`}
      role="row"
      aria-rowindex={index + 1}
      aria-selected={p.selection.has(m.id)}
      data-i={m.id}
      draggable
      onDragStart={(e) => {
        const ids = p.selection.has(m.id) ? [...p.selection] : [m.id];
        e.dataTransfer.setData("application/x-lm-message-ids", JSON.stringify(ids));
        e.dataTransfer.effectAllowed = "move";
      }}
      onClick={(e) =>
        p.onSelect(m.id, { range: e.shiftKey, toggle: e.ctrlKey || e.metaKey })
      }
      onContextMenu={(e) => onContextMenu(e, m)}
    >
      {m.unread && <div className="dot" />}
      <div className="from">
        {m.from.name}
        <span className="when">{formatListDate(m.ts, now)}</span>
      </div>
      <div className="subject">
        <span className="txt">{m.subject}</span>
        {/* 03 §5's count chevron. ⚠ Shown only when the STORE collapsed this
            row — `threadCount` is absent on a flat row, and `> 1` because a
            thread of one is not a conversation and a badge saying "1" on every
            message is noise the user has to learn to ignore. */}
        {m.threadCount !== undefined && m.threadCount > 1 ? (
          <span
            className="ind ind-thread"
            title={`${m.threadCount} messages in this conversation`}
            aria-label={`${m.threadCount} messages in this conversation`}
          >
            {m.threadCount}
          </span>
        ) : null}
        {m.files?.length ? (
          <span className="ind ind-attach" title="Has attachment">
            <Icon name="paperclip" size={12} />
          </span>
        ) : null}
      </div>
      <div className="prev">
        <span className="txt">{m.preview}</span>
        {m.flagged && (
          <span className="ind ind-flag" title="Flagged">
            <Icon name="flag" size={12} />
          </span>
        )}
        {m.thread && m.thread > 1 ? (
          <span
            className={`ind ind-thread${p.openThreads.has(m.id) ? " open" : ""}`}
            role="button"
            tabIndex={0}
            aria-expanded={p.openThreads.has(m.id)}
            aria-label={`${m.thread} messages in thread`}
            onClick={(e) => {
              // Expanding a thread is not selecting it.
              e.stopPropagation();
              p.onToggleThread(m.id);
            }}
          >
            {m.thread}
            <Icon name="chevron" size={11} />
          </span>
        ) : null}
      </div>
    </div>
  );
}
