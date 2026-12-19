import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { flushSync } from "react-dom";
import { MESSAGES } from "./lib/messages";
import type { MessageBody } from "./ipc/MessageBody";
import type { ImipInvite } from "./ipc/ImipInvite";
import type { LinkClick } from "./ipc/LinkClick";
import { allowRemoteFrom, archiveMessages, cancelSubmission, createMailbox, deleteMailbox, deleteMessages, discardSubmission, exportMessageEml, loadAccountStatus, loadAiSettings, loadBody, loadMailboxes, loadMessageImip, loadMessages, loadOutbox, loadSmartMailboxes, loadUnifiedMessages, markAllRead, markMessagesJunk, moveMessages, notifyDesktop, openAttachment, reconsentAccount, removeSmartMailbox, renameMailbox, reportReady, rescheduleSubmission, respondToImip, retrySubmission, runRulesOnMessages, saveAttachment, saveSmartMailbox, searchMessages, sendSubmissionNow, setMessagesFlags, syncNow, type Loaded, type UnifiedKind } from "./lib/store";
import { formatHoldDuration, getAiEnabledPref, getMarkReadDelayMs, getMinimizeOnClosePref, getNotificationsPref, hasAiEnabledPref, setAiEnabledPref } from "./lib/prefs";
import type { OutboxEntry } from "./ipc/OutboxEntry";
import { AssistantPanel } from "./components/AssistantPanel";
import { CalendarView, type CalendarSpan } from "./components/CalendarView";
import { ContactsView } from "./components/ContactsView";
import { OutboxView } from "./components/OutboxView";
import { pageSize, useMessageWindow } from "./lib/window";
import type { Sort } from "./ipc/Sort";
import type { AccountStatus } from "./ipc/AccountStatus";
import { startFrameProbe } from "./lib/frames";
import type { SyncProgress } from "./ipc/SyncProgress";
import type { StoreBox } from "./components/Sidebar";
import type { LayoutMode, SortKey } from "./lib/types";
import { Icon } from "./components/Icon";
import { AccountError } from "./components/AccountError";
import { Sidebar } from "./components/Sidebar";
import { MessageList, type ContextMessageAction } from "./components/MessageList";
import { ReadingPane } from "./components/ReadingPane";
import { SearchField } from "./components/SearchField";
import { describe as describeQuery, EMPTY_QUERY, isEmpty as queryIsEmpty, scopeTerm, toQueryString, type Query, type Scope } from "./lib/query";
import { Menus } from "./components/Menus";
import { Settings, type SettingsTab } from "./components/Settings";
import { Onboarding } from "./components/Onboarding";
import type { SetupState } from "./ipc/SetupState";
import { callHost } from "./lib/host";
import type { SearchSuggestionGroup } from "./ipc/SearchSuggestionGroup";
import type { SmartMailbox } from "./ipc/SmartMailbox";

/** 03 §9 point 2's suggestions, from the store.
 *
 * ⚠⚠ MODULE LEVEL, NOT AN INLINE ARROW. `SearchField` fetches inside a
 * `useEffect` keyed on this function, so a new closure every render would
 * re-run the effect every render — a request per keystroke per render, and a
 * list that never settles. The bug shows up as flicker, not as an error.
 * ⚠ Absent host (browser preview) yields an empty list rather than throwing:
 * `callHost` returns undefined off-Tauri, and the fixture path has no store to
 * suggest from anyway. */
async function fetchSuggestions(prefix: string): Promise<SearchSuggestionGroup[]> {
  return (await callHost<SearchSuggestionGroup[]>("search_suggestions", { prefix })) ?? [];
}
import { buildMenus, type AppMode, type MenuState, type Theme } from "./lib/menus";
import { buttonLayout, modifierDefault, selftestRequested, windowCommand } from "./lib/host";
import { matchShortcut } from "./lib/shortcuts";
import { runSelfTest, reportSelfTest } from "./selftest/run";
import { WindowControls } from "./components/WindowControls";
import type { AppSnapshot, Controls } from "./selftest/types";

type WinAction = "minimise" | "maximise" | "close";


export function App() {
  const [selection, setSelection] = useState<ReadonlySet<number>>(new Set([0]));
  const [anchor, setAnchor] = useState(0);
  const [openThreads, setOpenThreads] = useState<ReadonlySet<string | number>>(new Set());
  const [expanded, setExpanded] = useState<ReadonlySet<string>>(new Set());
  const [collapsedSections, setCollapsedSections] = useState<ReadonlySet<string>>(
    new Set(["Personal", "Work"]),
  );
  const [layout, setLayout] = useState<LayoutMode>("classic");
  const [sidebar, setSidebar] = useState(true);
  const [sort, setSort] = useState<SortKey>("date");
  const [grouped, setGrouped] = useState(true);
  // NFR-2's instrument. ⚠ Off unless `LM_MAIL_FRAME_PROBE` turned it on — see
  // `lib/frames.ts` on why a permanent rAF loop would degrade what it measures.
  const [frameProbe, setFrameProbe] = useState(false);
  const [query, setQuery] = useState<Query>(EMPTY_QUERY);
  const [addresses, setAddresses] = useState(false);
  const [menubar, setMenubar] = useState(true);
  /** §5's sort/group bar. Off by default: a list is for reading, and this
   *  used to reveal itself on hover and shift every row while doing it. */
  const [sortbar, setSortbar] = useState(false);
  const [theme, setTheme] = useState<"light" | "dark" | "oled">("dark");
  const [headerOpen, setHeaderOpen] = useState(false);
  const [selfTest, setSelfTest] = useState<{ total: number; failed: number } | null>(null);
  /** Distinct from `selfTest === null`, which now also means "nobody asked". */
  const [selfTestRunning, setSelfTestRunning] = useState(false);
  const [settingsOpen, setSettingsOpen] = useState(false);
  const [settingsInitialTab, setSettingsInitialTab] = useState<SettingsTab>("general");
  const [unifiedView, setUnifiedView] = useState<UnifiedKind | null>(null);
  const [aboutOpen, setAboutOpen] = useState(false);
  const [syncingNow, setSyncingNow] = useState(false);
  const [modifier, setModifier] = useState<"ctrl" | "super">("ctrl");
  const [wm, setWm] = useState<{ side: string; order: readonly string[] }>({
    side: "right",
    order: ["minimise", "maximise", "close"],
  });

  // ⚠⚠ THE STORE IS THE SOURCE; THE FIXTURE IS ONLY FOR THE SELF-TEST.
  //
  // The self-test asserts on the fixture's exact contents — attachment
  // presence, thread parent/child shape, row counts — and two of those the
  // store cannot yet produce: 06 §3.2 stores a flat `thread_id` so there is no
  // parent-child shape, and nothing maps `message_parts` into a list row.
  // Pointing the self-test at real data would mean weakening 74 matrix checks
  // to accommodate data that does not exist, which is paying in evidence for a
  // cosmetic win.
  //
  // ⚠ Consequence, stated rather than left implicit: the render path for REAL
  // rows is not matrix-covered. The query behind it is — `IngestHealth
  // .list_order` and `.list_slot` are asserted on all nine images — but this
  // mapping is not.
  // ⚠ Three states, not two. "We have not decided yet" is distinct from "the
  // fixture" — resolving the self-test flag needs an `invoke`, and rendering
  // the fixture while that is in flight would flash INVENTED MAIL on every
  // normal launch before swapping it for the real thing.
  const [source, setSource] = useState<"deciding" | "fixture" | "store">("deciding");
  const [loaded, setLoaded] = useState<Loaded | undefined>(undefined);
  const [boxes, setBoxes] = useState<readonly StoreBox[] | undefined>(undefined);
  // 03 §223's status dot, and the error detail it opens.
  const [statuses, setStatuses] = useState<readonly AccountStatus[] | undefined>(undefined);
  // 03 §9 point 5. ⚠ `undefined` until asked, like `boxes`: an empty array
  // would render the section's absence as a fact before anything has looked.
  const [smart, setSmart] = useState<readonly SmartMailbox[] | undefined>(undefined);
  /** The id of the smart mailbox currently open, if the list is showing one.
   *  ⚠ Cleared whenever the query changes by any other route — otherwise a row
   *  stays highlighted while the list shows something else. */
  const [openSmart, setOpenSmart] = useState<number | undefined>(undefined);
  /** `⌘⇧S`'s inline naming row: `undefined` means no save in progress. */
  const [naming, setNaming] = useState<{ value: string; error?: string } | undefined>(undefined);
  const [errorFor, setErrorFor] = useState<AccountStatus | undefined>(undefined);
  const [reconsentBusy, setReconsentBusy] = useState(false);
  const [reconsentResult, setReconsentResult] = useState<string | undefined>(undefined);
  const [actionError, setActionError] = useState<string | null>(null);
  const [savedAttachment, setSavedAttachment] = useState<{
    messageId: number;
    partId: number;
    filename: string;
    path: string;
  } | null>(null);
  const [outboxEntries, setOutboxEntries] = useState<readonly OutboxEntry[]>([]);
  const [outboxNotice, setOutboxNotice] = useState<string | null>(null);
  const [scheduledOpen, setScheduledOpen] = useState(false);
  const [dismissedRecallIds, setDismissedRecallIds] = useState<ReadonlySet<number>>(
    () => new Set(),
  );
  const [nowSec, setNowSec] = useState(() => Math.floor(Date.now() / 1000));
  const failedOutbox = useMemo(
    () => outboxEntries.filter((o) => o.state === "Failed"),
    [outboxEntries],
  );
  const pendingOutbox = useMemo(
    () => outboxEntries.filter((o) => o.state === "Pending" || o.state === "InFlight"),
    [outboxEntries],
  );
  const activeRecall = useMemo(() => {
    for (const o of outboxEntries) {
      if (o.state !== "Pending" || o.notBefore === null) continue;
      const nb = Number(o.notBefore);
      const created = Number(o.createdAt);
      const id = Number(o.id);
      if (nb > nowSec && nb - created <= 3600 && !dismissedRecallIds.has(id)) {
        return o;
      }
    }
    return undefined;
  }, [outboxEntries, nowSec, dismissedRecallIds]);
  // ⚠ The mailbox the list queries. It was a hardcoded `1` until the sidebar
  // could select one, which meant the `mailbox_id` parameter existed and could
  // not be exercised.
  const [mailbox, setMailbox] = useState<{ id: number; label: string }>({
    id: 1,
    label: "INBOX",
  });
  const [syncRefreshTick, setSyncRefreshTick] = useState(0);

  // ⚠ The self-test effect below OWNS the decision for a self-test run and
  // sets `source` itself, before it touches anything. Two effects racing to
  // answer the same question would leave the suite inspecting whichever list
  // happened to render first.
  const reloadStore = useCallback(async (isInitial = false) => {
    if (isInitial && (await selftestRequested())) return;
    const st = await loadAccountStatus();
    if (st) setStatuses(st);
    const ob = await loadOutbox();
    if (ob) setOutboxEntries(ob);
    // 03 §9 point 5's saved searches, for §215's own sidebar section.
    const sm = await loadSmartMailboxes();
    if (sm) setSmart(sm);
    const mbs = await loadMailboxes();
    if (mbs && mbs.length > 0) {
      setBoxes(
        mbs.map((m) => ({
          id: Number(m.id),
          name: m.name,
          role: m.role,
          unread: Number(m.unread),
          accountName: m.accountName,
        })),
      );
      // ⚠ Open on the INBOX if there is one, rather than on whatever sorted
      // first. 04 §2.2's `role` is the server's own SPECIAL-USE answer.
      const inbox = mbs.find((m) => m.role === "inbox") ?? mbs[0]!;
      setMailbox({ id: Number(inbox.id), label: inbox.name });
    } else if (mbs) {
      setBoxes([]);
    }
    // ⚠ Timed on the document's own clock so NFR-1's interval can be split.
    // The core cannot see this: it hands the webview a request and gets one
    // back, with JS load, parse, mount and render invisible in between.
    const t0 = performance.now();
    const page = await loadMessages(
      mbs && mbs.length > 0
        ? Number((mbs.find((m) => m.role === "inbox") ?? mbs[0]!).id)
        : 1,
      "dateReceived",
      0,
      200,
    );
    const queryMs = performance.now() - t0;
    if (!page) {
      // No Tauri: the browser preview has no store to read, so the fixture
      // is what there is to show. Not a fallback for a FAILED read — see
      // `Loaded.error` for that.
      setSource("fixture");
      return;
    }
    setLoaded(page);
    setSource("store");
    if (isInitial) {
      // ⚠⚠ NFR-1'S STOPWATCH IS STOPPED HERE, and this is the only place that
      // can stop it. "Cold start to interactive" is not process start, not the
      // window appearing, and not the first paint of the shell — it is the
      // first page of the list being on screen, which is the state this line
      // has just produced.
      // ⚠ `.catch()` on the invoke, ALWAYS: a rejected promise in a webview is
      // reported by nothing — not by tsc, not by a test, not by the matrix —
      // and that is exactly how `lm://link-clicked` sat dead for weeks.
      void reportReady(page.messages.length, performance.now(), queryMs);
    }
  }, []);

  useEffect(() => {
    void reloadStore(true);
  }, [reloadStore]);

  useEffect(() => {
    if (source !== "store" || hasAiEnabledPref()) return;
    let live = true;
    void loadAiSettings()
      .then((s) => {
        if (live && s?.enabled) setAiEnabled(true);
      })
      .catch(() => undefined);
    return () => {
      live = false;
    };
  }, [source]);

  // The other half of the `LM_MAIL_THEME` fix — see main.tsx. ⚠ It applies any
  // mode requested before mount AND replaces the stub, so a request arriving
  // either side of the mount lands.
  useEffect(() => {
    const pending = window.__pendingTheme;
    if (pending) {
      setTheme(pending);
      window.__pendingTheme = undefined;
    }
    window.__setTheme = (m) => setTheme(m);
    // ⚠⚠ THE OTHER THREE HOOKS `main.rs` EVALUATES, AND TWO OF THEM HAD NEVER
    // EXISTED. `main.rs` has evaluated `window.__setAddresses(true)` and
    // `window.__openSettings()` since the screenshot harness was written — each
    // with a comment explaining that the harness "has to be able to reach this
    // state without driving the Settings sheet" — and neither function was ever
    // defined here. `let _ = window.eval(..)` discards the error, so every
    // `LM_MAIL_SHOW_ADDRESSES=1` and `LM_MAIL_OPEN_SETTINGS=1` run photographed
    // the default state and said nothing. Found 2026-08-31 while looking for a
    // way to drive `grouped` for NFR-2.
    // ❗ Same shape as 10 §4 layer 6's `void ev.listen(...)` with no `.catch()`:
    // a driving hook that fails silently is a feature that never runs and a
    // harness that never says so.
    // ⚠ Apply anything the stubs recorded BEFORE replacing them — the request
    // usually arrives first, because `on_page_load` beats React's mount.
    if (window.__pendingAddresses !== undefined) {
      setAddresses(window.__pendingAddresses);
      window.__pendingAddresses = undefined;
    }
    if (window.__pendingSettings) {
      setSettingsOpen(true);
      window.__pendingSettings = undefined;
    }
    if (window.__pendingGrouped !== undefined) {
      setGrouped(window.__pendingGrouped);
      window.__pendingGrouped = undefined;
    }
    if (window.__pendingFrameProbe !== undefined) {
      setFrameProbe(window.__pendingFrameProbe);
      window.__pendingFrameProbe = undefined;
    }
    window.__setAddresses = (v) => setAddresses(v);
    window.__openSettings = () => setSettingsOpen(true);
    // ⚠ NEW, and the reason the two above were found: 03 §5's virtualised list
    // engages only when the list is flat, and Group by Thread is ON by default,
    // so NFR-2 cannot be driven without a way to turn it off that does not
    // depend on clicking a menu at coordinates.
    window.__setGrouped = (v) => setGrouped(v);
    window.__frameProbe = (v) => setFrameProbe(v);
  }, []);

  // ⚠⚠ THE BODY IS FETCHED, NOT CARRIED ON THE ROW. 03 §5 virtualises the
  // list to ~30 DOM rows over a 200k-row mailbox, so a body per row would move
  // megabytes per scroll for content nothing is displaying — which is why
  // `ListRow` has a preview and not a body. One message is open at a time and
  // its body is requested when it opens.
  //
  // ⚠ Three states. `undefined` = not loaded yet, `null` = there is no store
  // (the browser preview), an object = loaded, possibly carrying `error`.
  // Collapsing the first two would make a pane that is permanently loading
  // look exactly like one that is working.
  const [body, setBody] = useState<MessageBody | null | undefined>(undefined);
  const [imip, setImip] = useState<ImipInvite | null>(null);
  const [mode, setMode] = useState<AppMode>("mail");
  const [calSpan, setCalSpan] = useState<CalendarSpan>("month");
  const [calAnchor, setCalAnchor] = useState<Date>(() => {
    const d = new Date();
    return new Date(d.getFullYear(), d.getMonth(), d.getDate());
  });
  const [calSearch, setCalSearch] = useState("");
  const [calNewEventTick, setCalNewEventTick] = useState(0);
  const calHeadingLabel = useMemo(() => {
    if (calSpan === "year") return String(calAnchor.getFullYear());
    if (calSpan === "day") {
      return calAnchor.toLocaleDateString([], {
        weekday: "short",
        month: "short",
        day: "numeric",
        year: "numeric",
      });
    }
    return calAnchor.toLocaleDateString([], { month: "long", year: "numeric" });
  }, [calAnchor, calSpan]);
  const stepCalPeriod = useCallback(
    (dir: -1 | 1) => {
      setCalAnchor((d) => {
        if (calSpan === "day") {
          const next = new Date(d.getTime());
          next.setDate(next.getDate() + dir);
          return next;
        }
        if (calSpan === "week") {
          const next = new Date(d.getTime());
          next.setDate(next.getDate() + dir * 7);
          return next;
        }
        if (calSpan === "month") {
          return new Date(d.getFullYear(), d.getMonth() + dir, 1);
        }
        return new Date(d.getFullYear() + dir, d.getMonth(), 1);
      });
    },
    [calSpan],
  );
  const [assistantOpen, setAssistantOpen] = useState(false);
  const [aiEnabled, setAiEnabled] = useState<boolean>(() => getAiEnabledPref());
  const onSetAiEnabled = useCallback((on: boolean) => {
    setAiEnabled(on);
    setAiEnabledPref(on);
    if (!on) setAssistantOpen(false);
  }, []);

  const selectedId = useMemo(() => {
    const only = selection.size === 1 ? [...selection][0] : undefined;
    return only;
  }, [selection]);

  // ⚠ `theme` is a dependency. The frame is a separate document on a separate
  // origin and cannot see this one's CSS variables, so its colours are baked in
  // when it is rendered — a theme change has to re-render it or the message
  // stays in the old theme's text colour against the new theme's background.
  const dark = theme !== "light";
  useEffect(() => {
    if (source !== "store" || selectedId === undefined) {
      setBody(source === "fixture" ? null : undefined);
      setImip(null);
      return;
    }
    let live = true;
    setBody(undefined);
    setImip(null);
    void loadBody(selectedId, dark).then((b) => {
      // ⚠ Dropped if the selection moved on while this was in flight. Without
      // it a slow message that is no longer open overwrites the one that is,
      // and the pane shows a body whose header belongs to another message.
      if (live) setBody(b === undefined ? null : b);
    });
    void loadMessageImip(selectedId).then((inv) => {
      if (live) setImip(inv);
    });
    return () => {
      live = false;
    };
  }, [selectedId, source, dark]);

  const onRespondImip = useCallback(
    (messageId: number, partstat: "ACCEPTED" | "TENTATIVE" | "DECLINED") => {
      void respondToImip(messageId, partstat).then(() =>
        loadMessageImip(messageId).then((inv) => setImip(inv)),
      );
    },
    [],
  );

  // 04 §8's `SetFlags`, from the reading pane. ⚠⚠ THE MESSAGE IS MARKED READ
  // WHERE IT IS OPENED, not where the list is clicked: the two differ on a
  // keyboard-driven selection, and a list that greys a row the user never
  // looked at is the complaint this ordering avoids.
  //
  // ⚠ SEPARATE from the body effect above rather than folded into it. That one
  // re-runs when the THEME changes — it has `dark` in its dependencies because
  // the frame's colours are baked in — and marking a message read again every
  // time someone toggles dark mode would be a queue row per toggle.
  //
  // ❗ Fire-and-forget on purpose. The Rust side is idempotent on the `\Seen`
  // bit, so a repeat is a no-op rather than a second operation, and a failure
  // here must not stop the message being displayed.
  useEffect(() => {
    if (source !== "store" || selectedId === undefined) return;
    void callHost("mark_message_read", {
      messageId: selectedId,
      mailboxId: mailbox.id,
    }).catch(() => undefined);
  }, [selectedId, source, mailbox.id]);

  const allowRemote = useCallback(
    (address: string, displayName: string | null) => {
      if (selectedId === undefined) return;
      void allowRemoteFrom(address, displayName, selectedId).then((ok) => {
        // Re-render the body so the notice reflects the decision. ⚠ A local
        // state flip would claim consent was recorded whether or not the write
        // succeeded; this asks the core what it now believes.
        if (ok) void loadBody(selectedId, dark).then((b) => setBody(b ?? null));
      });
    },
    [selectedId, dark],
  );

  // 10 §4 layer 6 — a click inside the frame arrives here instead of
  // navigating anywhere. ⚠ Nothing is opened: the core emits where the link
  // goes, and this shows it. `xdg-open` after a policy check is the piece that
  // is not built (see `body::serve_link`), so this deliberately stops at
  // telling the user rather than offering a button that would not work.
  const [linkClick, setLinkClick] = useState<LinkClick | null>(null);
  useEffect(() => {
    const ev = (window as unknown as {
      __TAURI__?: { event?: { listen: (e: string, h: (p: { payload: LinkClick }) => void) => Promise<() => void> } };
    }).__TAURI__?.event;
    if (!ev) return;
    let off: (() => void) | undefined;
    void ev
      .listen("lm://link-clicked", (e) => setLinkClick(e.payload))
      .then((u) => {
        off = u;
      })
      // ⚠⚠ NOT OPTIONAL, AND ITS ABSENCE HID A DEAD SUBSCRIPTION FOR SESSIONS.
      // Tauri v2 denies any command a capability does not grant, and `listen`
      // is a command. Without `core:event:allow-listen` this promise REJECTS —
      // and a `void`-ed promise with no `.catch()` turns that into an unhandled
      // rejection nothing reports. `tsc`, 792 tests and a 74/74 matrix all
      // passed while this listener received nothing at all.
      .catch((err: unknown) => {
        console.error("lm://link-clicked: subscription failed", err);
      });
    return () => off?.();
  }, []);

  // 02 §5's `sync:progress` — the core pushes, this never polls.
  //
  // ⚠⚠ The payload type is the GENERATED one. Session 14 shipped a sentence
  // that was never true past a clean `tsc` by hand-writing an inline type in
  // serde's externally tagged shape while the Rust enum was internally tagged:
  // an inline type cannot be "wrong", so nothing anywhere reported it. The
  // import at the top of this file is what makes `phase.kind` checkable.
  //
  // ⚠ Keyed by account id as a string. `SyncProgress.accountId` is a `bigint`
  // and two equal bigints are not the same Map key by identity — `1n === 1n` is
  // true, but the value arrives freshly deserialised each time and keying on it
  // invites exactly the sort of near-miss that renders nothing and explains
  // nothing.
  const [progress, setProgress] = useState<ReadonlyMap<string, SyncProgress>>(new Map());
  useEffect(() => {
    const ev = (window as unknown as {
      __TAURI__?: { event?: { listen: (e: string, h: (p: { payload: SyncProgress }) => void) => Promise<() => void> } };
    }).__TAURI__?.event;
    if (!ev) return;
    let off: (() => void) | undefined;
    void ev
      .listen("sync:progress", (e) => {
        // ⚠ LAST EVENT WINS, per account, rather than accumulating. The sidebar
        // renders a state and not a history, and an unbounded list keyed by a
        // loop that runs for the lifetime of the application is a leak with a
        // slow fuse.
        setProgress((prev) => {
          const next = new Map(prev);
          next.set(String(e.payload.accountId), e.payload);
          return next;
        });
        if (e.payload.phase.kind === "finished" && e.payload.phase.stored > 0) {
          void reloadStore(false);
          if (getNotificationsPref()) {
            const n = e.payload.phase.stored;
            void notifyDesktop(
              "Lamb Mail",
              n === 1 ? "You have 1 new message." : `You have ${String(n)} new messages.`,
            );
          }
        }
      })
      .then((u) => {
        off = u;
      })
      // ⚠ See the `lm://link-clicked` subscription above: a denied `listen`
      // rejects, and a rejection nobody catches is a feature that silently does
      // not exist.
      .catch((err: unknown) => {
        console.error("sync:progress: subscription failed", err);
      });
    return () => off?.();
  }, [reloadStore]);

  // `accounts:changed` — the ping that makes 04 §2.5's push indicator reachable.
  //
  // ⚠⚠ **THE FEATURE THIS EXISTS FOR WAS COMPLETE, TESTED AND UNREACHABLE.**
  // `push_broken` becomes true on a watcher's SECOND failure, ~5 s after
  // launch; `loadAccountStatus()` ran once at mount and again only after a
  // re-consent. So the field was always `false` at the only moment anything
  // asked. 9 Rust tests and the 76th self-test check passed throughout, because
  // they render the field rather than fetch it.
  //
  // ⚠ Re-READS rather than carrying the new state on the event. `store.ts`'s
  // rule that status is a command and not a subscription still holds — this is
  // an invalidation, not a second source of truth, so there is no path by which
  // the sidebar and `account_status` can disagree.
  //
  // ⚠ Same `.catch()` as the two subscriptions above, and for the same reason:
  // a denied `listen` rejects, and an uncaught rejection in a webview is
  // invisible to `tsc`, to the tests and to the matrix.
  useEffect(() => {
    const ev = (window as unknown as {
      __TAURI__?: { event?: { listen: (e: string, h: () => void) => Promise<() => void> } };
    }).__TAURI__?.event;
    if (!ev) return;
    let off: (() => void) | undefined;
    let live = true;
    void ev
      .listen("accounts:changed", () => {
        void (async () => {
          const st = await loadAccountStatus();
          // ⚠ The unmount guard is not ceremony: the fetch is a round trip to
          // the core, and a watcher can ping during teardown.
          if (st && live) setStatuses(st);
        })();
      })
      .then((u) => {
        off = u;
      })
      .catch((err: unknown) => {
        console.error("accounts:changed: subscription failed", err);
      });
    return () => {
      live = false;
      off?.();
    };
  }, []);

  useEffect(() => {
    const ev = (window as unknown as {
      __TAURI__?: { event?: { listen: (e: string, h: () => void) => Promise<() => void> } };
    }).__TAURI__?.event;
    if (!ev) return;
    let off: (() => void) | undefined;
    let live = true;
    void ev
      .listen("outbox:changed", () => {
        void (async () => {
          const ob = await loadOutbox();
          if (ob && live) {
            setOutboxEntries(ob);
            setNowSec(Math.floor(Date.now() / 1000));
          }
        })();
      })
      .then((u) => {
        off = u;
      })
      .catch((err: unknown) => {
        console.error("outbox:changed: subscription failed", err);
      });
    return () => {
      live = false;
      off?.();
    };
  }, []);

  useEffect(() => {
    if (pendingOutbox.length === 0) return;
    let ticks = 0;
    const t = setInterval(() => {
      const nextNow = Math.floor(Date.now() / 1000);
      setNowSec(nextNow);
      ticks += 1;
      const crossed = pendingOutbox.some(
        (o) => o.notBefore !== null && Number(o.notBefore) <= nextNow,
      );
      if (crossed || ticks % 3 === 0) {
        void loadOutbox().then((ob) => {
          if (ob) setOutboxEntries(ob);
        });
      }
    }, 1000);
    return () => clearInterval(t);
  }, [pendingOutbox]);

  useEffect(() => {
    if (!outboxNotice) return;
    const t = setTimeout(() => setOutboxNotice(null), 5000);
    return () => clearTimeout(t);
  }, [outboxNotice]);

  const refreshOutbox = useCallback(async () => {
    const ob = await loadOutbox();
    if (ob) setOutboxEntries(ob);
    setNowSec(Math.floor(Date.now() / 1000));
  }, []);

  const onRecallSubmission = useCallback(
    async (opId: number) => {
      const ok = await cancelSubmission(opId, true);
      await refreshOutbox();
      setOutboxNotice(
        ok ? "Message recalled and saved to Drafts." : "Too late to recall — already sending.",
      );
    },
    [refreshOutbox],
  );

  const onSendSubmissionNow = useCallback(
    async (opId: number) => {
      await sendSubmissionNow(opId);
      await refreshOutbox();
    },
    [refreshOutbox],
  );

  const onRescheduleSubmission = useCallback(
    async (opId: number, sendAt: number) => {
      await rescheduleSubmission(opId, sendAt);
      await refreshOutbox();
    },
    [refreshOutbox],
  );

  const onRetrySubmission = useCallback(
    async (opId: number) => {
      const ok = await retrySubmission(opId);
      if (ok) await refreshOutbox();
    },
    [refreshOutbox],
  );

  const onDiscardSubmission = useCallback(
    async (opId: number) => {
      const ok = await discardSubmission(opId);
      if (ok) await refreshOutbox();
    },
    [refreshOutbox],
  );

  // 04 §6 / 03 §9 — a store-backed search replaces the list.
  //
  // ⚠⚠ Only on the STORE-BACKED path. The fixture list is filtered in the
  // browser by `query.matches`, and running both would show a filtered fixture
  // and a searched store fighting over the same rows.
  //
  // ⚠ `usedIndex` is kept so §5's empty state can name the third situation:
  // not "this mailbox is empty" and not "nothing matched", but "this store's
  // index is empty" — which every store created before 2026-08-21 is, because
  // migrations 0005 and 0006 could not rebuild `messages_fts` without emptying
  // it, and 0006 is why "before 2026-08-21" has now been true of two of them.
  // 03 §9 point 1's scope. Defaults to All Mailboxes, which is what a search
  // field with no scope chosen has always meant here.
  const [scope, setScope] = useState<Scope>("all");
  const [searchUsedIndex, setSearchUsedIndex] = useState<boolean | undefined>(undefined);
  // ⚠⚠ LIFTED OUT OF THE EFFECT so `⌘⇧S` can save THE STRING THAT PRODUCED THE
  // RESULTS ON SCREEN, not a second reconstruction of it. §9 point 5 says the
  // smart mailbox is "pre-filled with the same predicate"; if the scope term
  // were dropped here, a search scoped to Current Mailbox would save as an
  // unscoped one and open, later, showing mail the user had just filtered out.
  // `lib/query.ts` takes the same position on an unevaluable token: widening
  // past what was asked is the direction that leaks mail into a view nobody
  // requested.
  const scopedQuery = useMemo(() => {
    if (!boxes) return "";
    // ⚠ The scope is prepended as a term, so it goes through the same compiler
    // path as a typed `mailbox:` — see `scopeTerm`.
    const account = boxes.find((b) => b.name === mailbox.label)?.accountName;
    return [
      scopeTerm(scope, {
        ...(mailbox.label ? { mailbox: mailbox.label } : {}),
        ...(account ? { account } : {}),
      }),
      toQueryString(query),
    ]
      .filter(Boolean)
      .join(" ");
  }, [boxes, scope, mailbox, query]);

  /** Whether the list is currently showing search results rather than a
   *  mailbox. ⚠ A REF, not state: it exists to tell "the query just became
   *  empty" apart from "the query has been empty all along", and a re-render
   *  per keystroke to track that would be a re-render for nothing. */
  const showingSearch = useRef(false);

  useEffect(() => {
    if (!boxes) return;
    if (queryIsEmpty(query)) {
      setSearchUsedIndex(undefined);
      // ⚠⚠ CLEARING A SEARCH PUTS THE MAILBOX BACK. Until now this returned
      // here, so the list went on showing the last search results while the
      // sidebar highlighted the mailbox — the sidebar and the list disagreeing
      // about what was open. 03 §9 point 5's transient item made it obvious
      // (the item vanished and its results stayed), but the early return
      // predates it.
      //
      // ⚠ Only on the TRANSITION out of a search. Reloading on every empty
      // query would fetch the same page again on mount and again on every
      // mailbox click, where `onSelectMailbox` has already loaded it.
      if (!showingSearch.current) return;
      showingSearch.current = false;
      // ⚠⚠ A SMART MAILBOX OWNS THE LIST AND CLEARS THE QUERY ON PURPOSE.
      // `onSelectSmart` sets the query empty precisely so this effect does not
      // race it; restoring the mailbox here would overwrite the saved search's
      // results with the inbox, one frame after opening it.
      if (openSmart !== undefined || unifiedView !== null) return;
      let restore = true;
      void loadMessages(mailbox.id, "dateReceived", 0, 200).then((p) => {
        if (restore && p) setLoaded(p);
      });
      return () => {
        restore = false;
      };
    }
    let live = true;
    showingSearch.current = true;
    // ⚠ Typing leaves whatever smart mailbox was open. The row must stop
    // looking selected the moment the list stops showing it, or the sidebar
    // asserts something about the list that is no longer true.
    setOpenSmart(undefined);
    setUnifiedView(null);
    setScheduledOpen(false);
    const scoped = scopedQuery;
    void searchMessages(scoped, 0, 200).then((r) => {
      // ⚠ A stale response must not overwrite a newer one: typing produces a
      // request per keystroke and they can finish out of order.
      if (!live || !r) return;
      setSearchUsedIndex(r.usedIndex);
      setLoaded({ messages: r.messages, total: r.total, ...(r.error ? { error: r.error } : {}) });
    });
    return () => {
      live = false;
    };
    // ⚠ `openSmart` IS a dependency, so the branch above never reads a stale
    // one. That is safe only because `showingSearch` gates the reload: this
    // effect re-fires whenever a smart mailbox is deselected, and on that path
    // the query has been empty all along, so it returns before touching the
    // list that has just replaced it.
  }, [query, boxes, scope, mailbox, scopedQuery, openSmart, unifiedView]);

  // Selecting a mailbox re-queries. ⚠ Skipped while deciding and in the
  // fixture path, where `mailbox.id` names nothing the store knows about.
  const onSelectMailbox = useCallback((id: number, label: string) => {
    setMailbox({ id, label });
    setUnifiedView(null);
    setScheduledOpen(false);
    // ⚠ Leaving the smart mailbox too. Selecting a real mailbox is leaving the
    // saved search, and a row left highlighted would claim otherwise.
    setOpenSmart(undefined);
    void loadMessages(id, "dateReceived", 0, 200).then((p) => {
      if (p) setLoaded(p);
    });
  }, []);

  const onSelectUnified = useCallback((kind: UnifiedKind) => {
    setUnifiedView(kind);
    setScheduledOpen(false);
    setOpenSmart(undefined);
    setQuery(EMPTY_QUERY);
    void loadUnifiedMessages(kind, "dateReceived", 0, 200).then((p) => {
      if (p) setLoaded(p);
    });
  }, []);

  const onSelectScheduled = useCallback(() => {
    setScheduledOpen(true);
    setUnifiedView(null);
    setOpenSmart(undefined);
    setQuery(EMPTY_QUERY);
    void refreshOutbox();
  }, [refreshOutbox]);

  const onMarkAllReadMailbox = useCallback(
    (mailboxId: number) => {
      setActionError(null);
      void markAllRead(mailboxId)
        .then(() => reloadStore(false))
        .catch((e) => setActionError(String(e)));
    },
    [reloadStore],
  );

  const onRenameMailbox = useCallback(
    async (mailboxId: number, newName: string) => {
      setActionError(null);
      try {
        await renameMailbox(mailboxId, newName);
        await reloadStore(false);
      } catch (e) {
        setActionError(String(e));
      }
    },
    [reloadStore],
  );

  const onDeleteMailbox = useCallback(
    async (mailboxId: number) => {
      setActionError(null);
      try {
        await deleteMailbox(mailboxId);
        await reloadStore(false);
      } catch (e) {
        setActionError(String(e));
      }
    },
    [reloadStore],
  );

  /**
   * 03 §9 point 5: opening a saved search re-runs it.
   *
   * ⚠⚠ THE PREDICATE GOES STRAIGHT TO `search_messages`, and the field is
   * CLEARED rather than filled with it. Filling the field would re-enter the
   * search effect and re-derive a query from the text — a second parse of a
   * string that is already exactly what the backend wants — and any difference
   * between the two parses would show as a saved search that returns something
   * else when opened. One path, per `smart.rs`'s own argument for storing the
   * string rather than an AST.
   * ⚠ Clearing the query makes the search effect return early, so it does not
   * race this and overwrite the rows with an empty-query result.
   */
  const onSelectSmart = useCallback((m: SmartMailbox) => {
    const id = Number(m.id);
    setQuery(EMPTY_QUERY);
    setUnifiedView(null);
    setScheduledOpen(false);
    setOpenSmart(id);
    setNaming(undefined);
    void searchMessages(m.predicate, 0, 200).then((r) => {
      if (!r) return;
      setSearchUsedIndex(r.usedIndex);
      setLoaded({ messages: r.messages, total: r.total, ...(r.error ? { error: r.error } : {}) });
    });
  }, []);

  const onRemoveSmart = useCallback(
    (id: number) => {
      void removeSmartMailbox(id).then(async (ok) => {
        if (!ok) return;
        // ⚠ Re-read the list rather than splicing it locally. The same argument
        // the re-consent path makes: the store is what the sidebar shows, and
        // "we just pressed delete" is not the same fact as "the row is gone".
        const sm = await loadSmartMailboxes();
        if (sm) setSmart(sm);
        // Removing the mailbox that is currently open has to put the list
        // somewhere real, or the user is left reading results from a saved
        // search that no longer exists.
        if (openSmart === id) {
          setOpenSmart(undefined);
          const p = await loadMessages(mailbox.id, "dateReceived", 0, 200);
          if (p) setLoaded(p);
        }
      });
    },
    [openSmart, mailbox.id],
  );

  /** `⌘⇧S`. ⚠ Refuses when there is no search on screen: §9 point 5 saves the
   *  search that is showing, and with an empty field there is nothing to name.
   *  `smart::save` would refuse the empty predicate anyway — this just declines
   *  to open a naming row that could only end in that refusal. */
  const onSaveSearch = useCallback(() => {
    if (!scopedQuery.trim()) return;
    setNaming({ value: toQueryString(query) });
  }, [scopedQuery, query]);

  const onCommitName = useCallback(() => {
    const value = naming?.value ?? "";
    void saveSmartMailbox(value, scopedQuery).then(async (r) => {
      if (!r.ok) {
        // ⚠ The row STAYS OPEN carrying the backend's sentence. Closing it on a
        // duplicate name would discard what the user typed and tell them
        // nothing.
        setNaming({ value, error: r.detail });
        return;
      }
      setNaming(undefined);
      const sm = await loadSmartMailboxes();
      if (sm) setSmart(sm);
    });
  }, [naming, scopedQuery]);

  // ⚠ Empty while deciding, NOT the fixture. Rendering invented mail for the
  // one frame it takes to resolve an `invoke` is a flash of fake data on every
  // launch — the same shape as the 13 palette repaints the self-test gate was
  // added to stop.
  const messages =
    source === "store" ? (loaded?.messages ?? []) : source === "fixture" ? MESSAGES : [];
  const order = useMemo(() => messages.map((m) => m.id), [messages]);

  // ⚠⚠ 03 §5'S VIRTUALISED LIST, AND THE GATE IS THE INTERESTING PART.
  //
  // The store can page and order a whole mailbox — `list::page` takes an offset
  // and returns the TRUE total — so the list can scroll 200,000 rows while
  // holding ~30. It could not do that until 2026-08-31: it asked for 200 rows
  // once and never asked again, which is why NFR-2 ("60 fps at 200k rows") had
  // nothing to measure.
  //
  // ⚠ It engages only where the store's order IS the user's order:
  //   · `grouped` shows one row per THREAD (03 §5) and `list::page` pages
  //     MESSAGES, so collapsing client-side changes how many rows exist.
  //     ❗ Grouping is ON BY DEFAULT, so the default view is still paged.
  //   · a search is its own ordered set, already server-side and already a page.
  //   · `subject` has no ordering in `Sort` (`dateReceived | sender`), and
  //     sorting one loaded page by subject while showing a 200k scrollbar
  //     would be a lie the user cannot see.
  // Each of those is a real gap rather than a simplification, and each is named
  // in HANDOFF rather than left for the next reader to rediscover.
  const serverSort: Sort | undefined =
    sort === "date" ? "dateReceived" : sort === "from" ? "sender" : undefined;
  // ⚠⚠ `!grouped` IS GONE, AS OF MIGRATION 0010. It was here because
  // `list::page` pages MESSAGES while the grouped view shows one row per
  // THREAD, so the row set the user saw was not the row set the store could
  // page — which left the DEFAULT view fetching a single page of a
  // 200,000-message mailbox. `list_threads` now pages threads directly, off
  // `mailbox_threads`, at the same cost as the flat page (0.001 s, measured).
  // ⚠ The other two gaps are unchanged and still real: a search is its own
  // ordered set, and `subject` has no ordering in `Sort`.
  const canVirtualise =
    source === "store" &&
    queryIsEmpty(query) &&
    serverSort !== undefined &&
    unifiedView === null &&
    openSmart === undefined;
  const win = useMessageWindow(
    mailbox.id,
    serverSort ?? "dateReceived",
    canVirtualise,
    grouped,
  );
  const virtualWindow = canVirtualise ? win : undefined;
  const statusTotal = virtualWindow ? virtualWindow.total : messages.length;
  const statusUnread = virtualWindow
    ? (boxes?.find((b) => b.id === mailbox.id)?.unread ?? 0)
    : messages.filter((m) => m.unread).length;

  const findMessage = useCallback(
    (id: number) => virtualWindow?.findById(id) ?? messages.find((m) => m.id === id),
    [virtualWindow, messages],
  );

  const refreshAfterAction = useCallback(
    async (removedIds?: readonly number[]) => {
      if (removedIds && removedIds.length > 0) {
        const gone = new Set(removedIds);
        const remaining = messages.filter((m) => !gone.has(m.id));
        setSelection((prev) => {
          const kept = [...prev].filter((id) => !gone.has(id));
          if (kept.length > 0) return new Set(kept);
          const next = remaining[0];
          if (next) {
            setAnchor(next.id);
            return new Set([next.id]);
          }
          return new Set();
        });
      }
      const mbs = await loadMailboxes();
      if (mbs) {
        setBoxes(
          mbs.map((m) => ({
            id: Number(m.id),
            name: m.name,
            role: m.role,
            unread: Number(m.unread),
            accountName: m.accountName,
          })),
        );
      }
      if (virtualWindow) virtualWindow.refresh();
      if (openSmart !== undefined) {
        const sm = smart?.find((x) => Number(x.id) === openSmart);
        if (sm) {
          const r = await searchMessages(sm.predicate, 0, 200);
          if (r) {
            setSearchUsedIndex(r.usedIndex);
            setLoaded({ messages: r.messages, total: r.total, ...(r.error ? { error: r.error } : {}) });
          }
        }
      } else if (unifiedView !== null) {
        const p = await loadUnifiedMessages(unifiedView, serverSort ?? "dateReceived", 0, 200);
        if (p) setLoaded(p);
      } else if (!queryIsEmpty(query)) {
        const r = await searchMessages(scopedQuery, 0, 200);
        if (r) {
          setSearchUsedIndex(r.usedIndex);
          setLoaded({ messages: r.messages, total: r.total, ...(r.error ? { error: r.error } : {}) });
        }
      } else {
        const p = await loadMessages(mailbox.id, serverSort ?? "dateReceived", 0, 200, grouped);
        if (p) setLoaded(p);
      }
    },
    [messages, virtualWindow, openSmart, unifiedView, smart, query, scopedQuery, mailbox.id, serverSort, grouped],
  );

  const activeMailboxId =
    openSmart === undefined && unifiedView === null && queryIsEmpty(query) ? mailbox.id : null;

  const onArchiveSelected = useCallback(() => {
    if (source !== "store" || selection.size === 0) return;
    const ids = [...selection];
    setActionError(null);
    void archiveMessages(ids, activeMailboxId).then(async (res) => {
      if (!res.ok) {
        if (res.error) setActionError(res.error);
        return;
      }
      await refreshAfterAction(activeMailboxId !== null ? ids : undefined);
    });
  }, [source, selection, activeMailboxId, refreshAfterAction]);

  const onDeleteSelected = useCallback(() => {
    if (source !== "store" || selection.size === 0) return;
    const ids = [...selection];
    setActionError(null);
    void deleteMessages(ids, activeMailboxId).then(async (res) => {
      if (!res.ok) {
        if (res.error) setActionError(res.error);
        return;
      }
      await refreshAfterAction(ids);
    });
  }, [source, selection, activeMailboxId, refreshAfterAction]);

  const onToggleReadSelected = useCallback(() => {
    if (source !== "store" || selection.size === 0) return;
    const ids = [...selection];
    const anyUnread = ids.some((id) => findMessage(id)?.unread ?? true);
    setActionError(null);
    void setMessagesFlags(ids, activeMailboxId, { seen: anyUnread }).then(async (res) => {
      if (!res.ok) {
        if (res.error) setActionError(res.error);
        return;
      }
      await refreshAfterAction();
    });
  }, [source, selection, activeMailboxId, findMessage, refreshAfterAction]);

  const onMarkSelectedRead = useCallback(() => {
    if (source !== "store" || selection.size === 0) return;
    const ids = [...selection];
    setActionError(null);
    void setMessagesFlags(ids, activeMailboxId, { seen: true }).then(async (res) => {
      if (!res.ok) {
        if (res.error) setActionError(res.error);
        return;
      }
      await refreshAfterAction();
    });
  }, [source, selection, activeMailboxId, refreshAfterAction]);

  const onToggleFlagSelected = useCallback(() => {
    if (source !== "store" || selection.size === 0) return;
    const ids = [...selection];
    const anyUnflagged = ids.some((id) => !(findMessage(id)?.flagged ?? false));
    setActionError(null);
    void setMessagesFlags(ids, activeMailboxId, { flagged: anyUnflagged }).then(async (res) => {
      if (!res.ok) {
        if (res.error) setActionError(res.error);
        return;
      }
      await refreshAfterAction();
    });
  }, [source, selection, activeMailboxId, findMessage, refreshAfterAction]);

  const onMarkJunkSelected = useCallback(
    (isJunk: boolean) => {
      if (source !== "store" || selection.size === 0) return;
      const ids = [...selection];
      setActionError(null);
      void markMessagesJunk(ids, activeMailboxId, isJunk).then(async (res) => {
        if (!res.ok) {
          if (res.error) setActionError(res.error);
          return;
        }
        await refreshAfterAction(ids);
      });
    },
    [source, selection, activeMailboxId, refreshAfterAction],
  );

  const onApplyRulesSelected = useCallback(() => {
    if (source !== "store" || selection.size === 0) return;
    const ids = [...selection];
    const mbId = activeMailboxId ?? mailbox.id;
    setActionError(null);
    void runRulesOnMessages(ids, mbId).then(async (res) => {
      if (!res.ok) {
        if (res.error) setActionError(res.error);
        return;
      }
      await refreshAfterAction();
    });
  }, [source, selection, activeMailboxId, mailbox.id, refreshAfterAction]);

  useEffect(() => {
    document.documentElement.setAttribute("data-theme", theme);
  }, [theme]);

  // Latest state, readable synchronously by the self-test. `useState` values
  // captured in a closure would be the render-time snapshot, which is exactly
  // the staleness the async controls exist to avoid.
  const snap = useRef<AppSnapshot>(null!);
  snap.current = {
    layout, sidebar, addresses, menubar, theme, query, sort, grouped,
    selection: [...selection], headerOpen, sortbar,
  };

  // §5: Shift extends from the anchor and REPLACES the selection — a range
  // taken after a toggle must not silently keep strays scrolled out of view.
  const select = useCallback(
    (id: number, mods: { range: boolean; toggle: boolean }) => {
      setSelection((prev) => {
        const next = new Set<number>();
        if (mods.range) {
          const a = order.indexOf(anchor);
          const b = order.indexOf(id);
          const [lo, hi] = a <= b ? [a, b] : [b, a];
          for (let k = lo; k <= hi; k++) next.add(order[k]!);
          return next;
        }
        if (mods.toggle) {
          prev.forEach((v) => next.add(v));
          next.has(id) ? next.delete(id) : next.add(id);
          setAnchor(id);
          return next;
        }
        next.add(id);
        setAnchor(id);
        return next;
      });
    },
    [anchor, order],
  );

  // Two frames, not one: the first lets React commit, the second lets style and
  // layout settle before anything measures geometry.
  //
  // Raced against a timer because requestAnimationFrame does NOT fire in a
  // backgrounded or unmapped window, and the self-test has to run in exactly
  // those conditions — an offscreen webview under Xvfb, or a browser tab that
  // is not the active one. Without the fallback the run simply never finishes
  // and the status bar sits on "checking…" forever, which is what happened.
  const tick = () =>
    new Promise<void>((resolve) => {
      let done = false;
      const finish = () => { if (!done) { done = true; resolve(); } };
      requestAnimationFrame(() => requestAnimationFrame(finish));
      setTimeout(finish, 50);
    });

  const ranRef = useRef(false);
  useEffect(() => {
    if (ranRef.current) return;
    ranRef.current = true;

    // `flushSync` is the load-bearing part, not `tick`. A bare `fn(); await
    // tick()` only waits a bounded interval and resolves on whichever of the
    // rAF pair or the 50ms timer fires FIRST — so under a loaded container the
    // timer won, the harness read the DOM before React had committed, and
    // required checks failed on some images and passed on others with the same
    // binary. flushSync commits before it returns, which makes the read
    // ordered rather than merely likely. `tick` stays for layout and style
    // recalc, but it is no longer what makes the check correct.
    const after = async (fn: () => void): Promise<void> => {
      flushSync(fn);
      await tick();
    };
    const controls: Controls = {
      setLayout: (m) => after(() => setLayout(m)),
      setSidebar: (on) => after(() => setSidebar(on)),
      setAddresses: (on) => after(() => setAddresses(on)),
      setMenubar: (on) => after(() => setMenubar(on)),
      setSortbar: (on) => after(() => setSortbar(on)),
      setTheme: (m) => after(() => setTheme(m)),
      setQuery: (q) => after(() => setQuery(typeof q === "string" ? { tokens: [], text: q } : q)),
      setSort: (k) => after(() => setSort(k)),
      setGrouped: (on) => after(() => setGrouped(on)),
      setSelection: (arr) => after(() => setSelection(new Set(arr))),
      toggleThread: (id) => after(() => setOpenThreads((s) => toggle(s, id))),
      toggleDisclosure: (l) => after(() => setExpanded((s) => toggle(s, l))),
      toggleSection: (a) => after(() => setCollapsedSections((s) => toggle(s, a))),
      setHeaderOpen: (on) => after(() => setHeaderOpen(on)),
      snapshot: () => snap.current,
    };

    void (async () => {
      // ⚠ ONLY WHEN ASKED. This suite drives the live window — it switches
      // theme, layout, sidebar and menu bar, doubles the root font size and
      // mirrors the document to RTL — and it used to do all of that on every
      // mount. MEASURED 2026-08-13 on a plain launch: 13 whole-window palette
      // repaints in 1.58 s, including single-frame flashes of the light palette
      // between dark frames. The app was running its acceptance suite in front
      // of the user, in the AppImage and the browser alike.
      //
      // The checks are NOT made gentler in response — driving real state is
      // where their value comes from, and Findings 12, 13 and 14 all came out
      // of it. They simply do not run unbidden. `--selftest` for the matrix,
      // `?selftest=1` for a browser session.
      //
      // ⚠ This gate cannot fail silently, and that is deliberate: if it ever
      // stops letting the suite run, nothing calls `reportSelfTest`, the Rust
      // side's 45 s watchdog fires, and the binary exits 2 — which
      // `test-matrix.sh` reports as the app never having started. Perturbation
      // -tested, packaging/perturb-selftest-gate.sh.
      if (!(await selftestRequested())) return;
      // ⚠ Before anything else: the suite asserts on the fixture's exact
      // contents, so the rows have to be the fixture's before it looks.
      setSource("fixture");
      setSelfTestRunning(true);
      await tick();
      const report = await runSelfTest(controls);
      const failed = report.checks.filter((c) => c.required && !c.passed);
      // Surfaced in the status bar as well as reported, so a browser run says
      // the same thing the AppImage does.
      setSelfTest({ total: report.checks.length, failed: failed.length });
      (window as unknown as { __results?: unknown }).__results = report.checks;
      await reportSelfTest(report);
    })();
  }, []);

  // The host owns both of these answers; asking it keeps one source of truth.
  // Failure is not fatal — `host.ts` falls back to the same defaults the Rust
  // side would, so a browser session behaves like a defaulted desktop.
  useEffect(() => {
    void (async () => {
      const [layoutInfo, mod] = await Promise.all([buttonLayout(), modifierDefault()]);
      setWm({ side: layoutInfo.side, order: layoutInfo.order });
      setModifier(mod);
    })();
  }, []);

  // ⚠⚠ THE THEME IS HANDED OVER, and it is a product fix rather than a harness
  // one. The compose window mounts `<Compose/>`, not `<App/>`, so it never had
  // this state — and `tokens.css` gives `:root:not([data-theme])` the DARK
  // token set, so a user on Light who pressed New Message got a dark window.
  // ❗ The dependency array now names `theme`, which is the part that is easy
  // to get wrong: without it this closure keeps the theme it was built with and
  // the window opens in whatever was in force when the callback was last
  // memoised, which is a subtler version of the same bug.
  const openCompose = useCallback(
    (opts?: { mode: "reply" | "reply_all" | "forward"; messageId: number }) => {
      const invoke = (window as unknown as {
        __TAURI__?: { core?: { invoke: (c: string, a?: unknown) => Promise<unknown> } };
      }).__TAURI__?.core?.invoke;
      if (invoke) {
        void invoke("open_compose", {
          theme,
          mode: opts?.mode ?? null,
          messageId: opts?.messageId ?? null,
        }).catch(() => undefined);
      } else {
        const extra = opts ? `&mode=${opts.mode}&replyTo=${opts.messageId}` : "";
        window.open(`${location.pathname}?compose=1&theme=${theme}${extra}`, "_blank", "width=720,height=560");
      }
    },
    [theme],
  );

  const onReplySelected = useCallback(() => {
    if (source !== "store" || selectedId === undefined) return;
    openCompose({ mode: "reply", messageId: selectedId });
  }, [source, selectedId, openCompose]);

  const onReplyAllSelected = useCallback(() => {
    if (source !== "store" || selectedId === undefined) return;
    openCompose({ mode: "reply_all", messageId: selectedId });
  }, [source, selectedId, openCompose]);

  const onForwardSelected = useCallback(() => {
    if (source !== "store" || selectedId === undefined) return;
    openCompose({ mode: "forward", messageId: selectedId });
  }, [source, selectedId, openCompose]);

  const onSaveAttachment = useCallback(async (messageId: number, partId: number) => {
    setActionError(null);
    try {
      const saved = await saveAttachment(messageId, partId);
      if (saved) {
        setSavedAttachment({
          messageId,
          partId,
          filename: saved.filename,
          path: saved.path,
        });
      }
    } catch (e) {
      setActionError(String(e));
    }
  }, []);

  const onOpenAttachment = useCallback(async (messageId: number, partId: number) => {
    setActionError(null);
    try {
      await openAttachment(messageId, partId);
    } catch (e) {
      setActionError(String(e));
    }
  }, []);

  const onWindowAction = useCallback((a: WinAction) => {
    if (a === "close" && getMinimizeOnClosePref()) {
      void windowCommand("minimise");
      return;
    }
    void windowCommand(a);
  }, []);

  const onMoveMessages = useCallback(
    (ids: readonly number[], destMailboxId: number) => {
      if (source !== "store" || ids.length === 0) return;
      setActionError(null);
      void moveMessages(ids, activeMailboxId, destMailboxId).then(async (res) => {
        if (!res.ok) {
          if (res.error) setActionError(res.error);
          return;
        }
        await refreshAfterAction(activeMailboxId !== null ? ids : undefined);
      });
    },
    [source, activeMailboxId, refreshAfterAction],
  );

  const onCreateMailbox = useCallback(
    async (accountId: number, name: string) => {
      setActionError(null);
      try {
        await createMailbox(accountId, name);
        await reloadStore(false);
      } catch (e) {
        setActionError(String(e));
      }
    },
    [reloadStore],
  );

  const moveTargets = useMemo(() => {
    if (source !== "store" || !boxes) return [];
    const cur = boxes.find((b) => b.id === mailbox.id);
    return boxes
      .filter((b) => b.id !== mailbox.id && (!cur || b.accountName === cur.accountName))
      .map((b) => ({ id: b.id, name: b.name }));
  }, [source, boxes, mailbox.id]);

  // Track total unread across refreshes so background sync arrivals notify cleanly.
  const prevUnreadRef = useRef<number | null>(null);
  useEffect(() => {
    if (source !== "store" || !boxes) return;
    const total = boxes.reduce((sum, b) => sum + b.unread, 0);
    if (prevUnreadRef.current !== null && total > prevUnreadRef.current && getNotificationsPref()) {
      const diff = total - prevUnreadRef.current;
      void notifyDesktop(
        "Lamb Mail",
        diff === 1 ? "1 new unread message." : `${String(diff)} new unread messages.`,
      );
    }
    prevUnreadRef.current = total;
  }, [source, boxes]);

  // Configurable auto-mark-as-read timer when a single unread message is opened.
  useEffect(() => {
    if (source !== "store" || mode !== "mail" || selection.size !== 1) return;
    const id = [...selection][0];
    if (id === undefined) return;
    const msg = findMessage(id);
    if (!msg?.unread) return;
    const delay = getMarkReadDelayMs();
    if (delay < 0) return;
    const timer = window.setTimeout(() => {
      void setMessagesFlags([id], activeMailboxId, { seen: true }).then(async (res) => {
        if (res.ok) await refreshAfterAction();
      });
    }, delay);
    return () => window.clearTimeout(timer);
  }, [source, mode, selection, findMessage, activeMailboxId, refreshAfterAction]);

  const onSyncNow = useCallback(() => {
    if (syncingNow) return;
    setSyncingNow(true);
    setActionError(null);
    void syncNow()
      .then(() => reloadStore(false))
      .catch((e) => setActionError(String(e)))
      .finally(() => setSyncingNow(false));
  }, [syncingNow, reloadStore]);

  const onMarkAllRead = useCallback(() => {
    if (source !== "store" || activeMailboxId === null) return;
    setActionError(null);
    void markAllRead(activeMailboxId)
      .then(() => refreshAfterAction())
      .catch((e) => setActionError(String(e)));
  }, [source, activeMailboxId, refreshAfterAction]);

  const onComposeTo = useCallback(
    (email: string) => {
      try {
        localStorage.setItem("lm-mail:compose-to", email);
      } catch {
        // ignore
      }
      openCompose();
    },
    [openCompose],
  );

  const onContextAction = useCallback(
    (action: ContextMessageAction) => {
      if (action === "reply") onReplySelected();
      else if (action === "replyAll") onReplyAllSelected();
      else if (action === "forward") onForwardSelected();
      else if (action === "toggleRead") onToggleReadSelected();
      else if (action === "toggleFlag") onToggleFlagSelected();
      else if (action === "archive") onArchiveSelected();
      else if (action === "junk") onMarkJunkSelected(true);
      else if (action === "delete") onDeleteSelected();
    },
    [
      onReplySelected,
      onReplyAllSelected,
      onForwardSelected,
      onToggleReadSelected,
      onToggleFlagSelected,
      onArchiveSelected,
      onMarkJunkSelected,
      onDeleteSelected,
    ],
  );

  const menuState: MenuState = {
    mode, layout, sidebar, menubar, addresses, theme, sort, grouped, modifier, sortbar,
  };
  const menus = buildMenus(menuState, {
    setMode,
    setLayout,
    setSidebar,
    setMenubar,
    setAddresses,
    setSortbar,
    setTheme: (t: Theme) => setTheme(t),
    setSort,
    setGrouped,
    openSettings: () => setSettingsOpen(true),
    openAbout: () => setAboutOpen(true),
    syncNow: onSyncNow,
    openOnboarding: () => {
      setSkipped(false);
      setShowOnboarding(true);
    },
    openCompose: () => openCompose(),
    windowCommand: onWindowAction,
    ...(source === "store" && activeMailboxId !== null ? { markAllRead: onMarkAllRead } : {}),
    ...(source === "store" && selectedId !== undefined
      ? {
          replySelected: onReplySelected,
          replyAllSelected: onReplyAllSelected,
          forwardSelected: onForwardSelected,
        }
      : {}),
    ...(source === "store" && selection.size > 0
      ? {
          archiveSelected: onArchiveSelected,
          deleteSelected: onDeleteSelected,
          toggleReadSelected: onToggleReadSelected,
          toggleFlagSelected: onToggleFlagSelected,
          markJunkSelected: () => onMarkJunkSelected(true),
          markNotJunkSelected: () => onMarkJunkSelected(false),
          applyRulesSelected: onApplyRulesSelected,
        }
      : {}),
  });

  // §12. Bound on the document so the shortcut works wherever focus is, except
  // inside a text field — a user typing "n" in the search box wants the letter,
  // not a compose window.
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      const t = e.target as HTMLElement | null;
      const typing =
        t?.tagName === "INPUT" || t?.tagName === "TEXTAREA" || t?.isContentEditable === true;
      if (aboutOpen && e.key === "Escape") {
        e.preventDefault();
        setAboutOpen(false);
        return;
      }
      const cmd = matchShortcut(e, modifier);
      if (!cmd) {
        if (
          !typing &&
          mode === "mail" &&
          !settingsOpen &&
          !aboutOpen &&
          !document.querySelector(".onboarding-scrim") &&
          !e.ctrlKey &&
          !e.metaKey &&
          !e.altKey &&
          order.length > 0 &&
          (e.key === "ArrowDown" || e.key === "j" || e.key === "ArrowUp" || e.key === "k")
        ) {
          e.preventDefault();
          const curIdx = selectedId !== undefined ? order.indexOf(selectedId) : -1;
          const forward = e.key === "ArrowDown" || e.key === "j";
          const nextIdx =
            curIdx === -1
              ? forward
                ? 0
                : order.length - 1
              : Math.max(0, Math.min(order.length - 1, curIdx + (forward ? 1 : -1)));
          const nextId = order[nextIdx];
          if (nextId !== undefined) {
            select(nextId, { range: false, toggle: false });
          }
        }
        return;
      }
      // ⚠⚠ `saveSearch` IS ALLOWED WHILE TYPING, and that is not a loosening of
      // the rule — it is the rule applied. The exclusion exists so a letter
      // typed into a field stays a letter; `⌘⇧S` is not a letter. And §9 point
      // 5's whole gesture is "I have just typed a search, keep it", which means
      // focus is in the search field every single time. Excluded, this shortcut
      // would be unreachable by the only route anyone would use it from —
      // working perfectly in a test that dispatches on `document`, dead in the
      // app. `settings` is here for the same reason: it must never be
      // unreachable.
      if (typing && cmd !== "settings" && cmd !== "saveSearch") return;
      e.preventDefault();
      if (cmd === "settings") setSettingsOpen(true);
      else if (cmd === "syncNow") onSyncNow();
      else if (cmd === "compose") openCompose();
      else if (cmd === "toggleSidebar") setSidebar((v) => !v);
      else if (cmd === "closeWindow") onWindowAction("close");
      else if (cmd === "find") document.querySelector<HTMLInputElement>(".search input")?.focus();
      else if (cmd === "saveSearch") onSaveSearch();
      else if (cmd === "archive") onArchiveSelected();
      else if (cmd === "delete") onDeleteSelected();
      else if (cmd === "toggleRead") onToggleReadSelected();
      else if (cmd === "toggleFlag") onToggleFlagSelected();
      else if (cmd === "reply") onReplySelected();
      else if (cmd === "replyAll") onReplyAllSelected();
      else if (cmd === "forward") onForwardSelected();
      else if (cmd === "modeMail") setMode("mail");
      else if (cmd === "modeCalendar") setMode("calendar");
      else if (cmd === "modeContacts") setMode("contacts");
    };
    document.addEventListener("keydown", onKey);
    return () => document.removeEventListener("keydown", onKey);
  }, [
    modifier,
    mode,
    settingsOpen,
    aboutOpen,
    order,
    selectedId,
    select,
    onSyncNow,
    openCompose,
    onWindowAction,
    onSaveSearch,
    onArchiveSelected,
    onDeleteSelected,
    onToggleReadSelected,
    onToggleFlagSelected,
    onReplySelected,
    onReplyAllSelected,
    onForwardSelected,
  ]);

  const toggle = <T,>(set: ReadonlySet<T>, v: T): ReadonlySet<T> => {
    const n = new Set(set);
    n.has(v) ? n.delete(v) : n.add(v);
    return n;
  };

  // 03 §14's onboarding, shown when the store has no enabled accounts.
  //
  // ⚠⚠ DERIVED, never stored. `setup_state` asks the store; there is no
  // "completed" flag, because a flag can disagree with reality and a flag
  // saying *done* beside a store with no accounts is a state nothing recovers
  // from. `undefined` means "not asked yet" and is distinct from "no accounts"
  // — rendering onboarding during the gap would flash it at every launch.
  const [setup, setSetup] = useState<SetupState | undefined>();
  const [skipped, setSkipped] = useState(false);
  const [showOnboarding, setShowOnboarding] = useState(false);
  const refreshSetup = useCallback(() => {
    void callHost<SetupState>("setup_state").then((s) => {
      // ⚠ Absent host (a plain browser tab during development) is NOT "no
      // accounts": it is "cannot tell", and it must not force onboarding onto
      // a self-test run that has no backend.
      if (s) setSetup(s);
    });
  }, []);
  useEffect(() => refreshSetup(), [refreshSetup]);

  // NFR-2 — 03 §5's "60 fps at 200k rows", finally emitted.
  //
  // ⚠ Reported through `callHost` to `frame_report`, which prints to stdout the
  // way `ui_ready` does, because the rig reads the process's output and a value
  // returned across the IPC boundary would have nowhere to go.
  useEffect(() => {
    if (!frameProbe) return;
    return startFrameProbe((s) => {
      void callHost("frame_report", {
        frames: s.frames,
        p50: s.p50,
        p95: s.p95,
        p99: s.p99,
        worst: s.worst,
        withinBudgetPct: s.withinBudgetPct,
        bursts: s.bursts,
        fetches: s.fetches,
        ipcMs: s.ipcMs,
        mapMs: s.mapMs,
        ipcWorst: s.ipcWorst,
        mapWorst: s.mapWorst,
        listCommits: s.listCommits,
        listP95: s.listP95,
        listWorst: s.listWorst,
        // ⚠ Read HERE rather than inside `frames.ts`. Putting it in the summary
        // made `frames` import `window` while `window` already imports
        // `frames` — a cycle that TypeScript accepts and that fails at runtime
        // only under an initialisation order nobody tests. The reporter knows
        // both modules already, so it is the honest place for it.
        pageSize: pageSize(),
      });
    });
  }, [frameProbe]);

  return (
    <div
      className="shell"
      data-layout={layout}
      data-mode={mode}
      data-sidebar={sidebar ? "on" : "off"}
    >
      <div className="backdrop" />

      {/* 03 §14's onboarding, OVER the shell rather than instead of it.
          ⚠⚠ An earlier draft returned early and rendered onboarding ALONE.
          That would have taken `.sidebar` and the message list out of the DOM
          on a store with no accounts — which is exactly what the nine-image
          matrix runs — and turned 74/74 into a failure on every image.
          ⚠ It is also the worse product: 03 §14 says "the first sync runs
          behind the UI; the app is usable while it fills in", which only means
          anything if the UI is there to run behind. Every mail client on this
          desktop puts setup in a sheet over its main window. */}
      {(showOnboarding || (setup?.needsOnboarding && !skipped)) && (
        <Onboarding
          theme={theme}
          setTheme={setTheme}
          onDone={() => {
            setSkipped(true);
            setShowOnboarding(false);
            refreshSetup();
            void reloadStore(false);
          }}
          onSkip={() => {
            setSkipped(true);
            setShowOnboarding(false);
          }}
        />
      )}

      {/* §3.1: decorations are off, so the window controls are the only mouse
          affordance for moving/closing — and they must survive hiding the bar,
          which is why they move into the toolbar rather than disappearing. */}
      {menubar && (
        <Menus
          menus={menus}
          trailing={<WindowControls side={wm.side} order={wm.order} onAction={onWindowAction} />}
        />
      )}

      <div className="toolbar" data-tauri-drag-region>
        {!menubar && <WindowControls side={wm.side} order={wm.order} onAction={onWindowAction} />}
        <div className="tb" role="button" tabIndex={0} aria-label="Sidebar"
             onClick={() => setSidebar((s) => !s)}>
          <Icon name="sidebar" />
        </div>
        <div className="mode-switch" role="tablist" aria-label="Workspace">
          <button
            type="button"
            role="tab"
            aria-selected={mode === "mail"}
            className={`mode-seg${mode === "mail" ? " active" : ""}`}
            onClick={() => setMode("mail")}
          >
            <Icon name="envelope" size={14} />
            <span>Mail</span>
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={mode === "calendar"}
            className={`mode-seg${mode === "calendar" ? " active" : ""}`}
            onClick={() => setMode("calendar")}
          >
            <Icon name="calendar" size={14} />
            <span>Calendar</span>
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={mode === "contacts"}
            className={`mode-seg${mode === "contacts" ? " active" : ""}`}
            onClick={() => setMode("contacts")}
          >
            <Icon name="contacts" size={14} />
            <span>Contacts</span>
          </button>
        </div>
        {mode === "mail" ? (
          <>
            <div className="tb accent" role="button" tabIndex={0} aria-label="New Message"
                 onClick={() => openCompose()}
                 onKeyDown={(e) => {
                   if (e.key === "Enter" || e.key === " ") { e.preventDefault(); openCompose(); }
                 }}>
              <Icon name="compose" />
            </div>
            <div className={`tb${syncingNow ? " spinning" : ""}`} role="button" tabIndex={0}
                 aria-label="Get New Mail"
                 onClick={onSyncNow}
                 onKeyDown={(e) => {
                   if (e.key === "Enter" || e.key === " ") { e.preventDefault(); onSyncNow(); }
                 }}>
              <Icon name="refresh" />
            </div>
            <div className="tb" role="button" tabIndex={0} aria-label="Reply"
                 onClick={onReplySelected}
                 onKeyDown={(e) => {
                   if (e.key === "Enter" || e.key === " ") { e.preventDefault(); onReplySelected(); }
                 }}>
              <Icon name="reply" />
            </div>
            <div className="tb" role="button" tabIndex={0} aria-label="Forward"
                 onClick={onForwardSelected}
                 onKeyDown={(e) => {
                   if (e.key === "Enter" || e.key === " ") { e.preventDefault(); onForwardSelected(); }
                 }}>
              <Icon name="forward" />
            </div>
            <div className="tb" role="button" tabIndex={0} aria-label="Archive"
                 onClick={onArchiveSelected}
                 onKeyDown={(e) => {
                   if (e.key === "Enter" || e.key === " ") { e.preventDefault(); onArchiveSelected(); }
                 }}>
              <Icon name="archive" />
            </div>
            <div className="tb" role="button" tabIndex={0} aria-label="Delete"
                 onClick={onDeleteSelected}
                 onKeyDown={(e) => {
                   if (e.key === "Enter" || e.key === " ") { e.preventDefault(); onDeleteSelected(); }
                 }}>
              <Icon name="trash" />
            </div>
            <SearchField
              query={query}
              onChange={setQuery}
              {...(boxes ? { scope, onScope: setScope, suggest: fetchSuggestions } : {})}
            />
          </>
        ) : mode === "calendar" ? (
          <>
            <span className="cal-tb-heading">{calHeadingLabel}</span>
            <button
              type="button"
              className="btn primary cal-tb-new"
              onClick={() => setCalNewEventTick((n) => n + 1)}
            >
              + New Event
            </button>
            <div className="cal-views" role="tablist" aria-label="Calendar span">
              {(["day", "week", "month", "year"] as const).map((v) => (
                <button
                  key={v}
                  type="button"
                  role="tab"
                  aria-selected={calSpan === v}
                  className={`cal-view-btn${calSpan === v ? " active" : ""}`}
                  onClick={() => setCalSpan(v)}
                >
                  {v[0]?.toUpperCase() + v.slice(1)}
                </button>
              ))}
            </div>
            <button
              type="button"
              className="btn cal-tb-sync"
              onClick={() => {
                setSettingsInitialTab("data");
                setSettingsOpen(true);
              }}
            >
              Sync
            </button>
            <div className="cal-tb-nav">
              <button
                type="button"
                className="btn"
                aria-label="Previous period"
                onClick={() => stepCalPeriod(-1)}
              >
                ◀
              </button>
              <button
                type="button"
                className="btn"
                onClick={() => {
                  const now = new Date();
                  setCalAnchor(new Date(now.getFullYear(), now.getMonth(), now.getDate()));
                }}
              >
                Today
              </button>
              <button
                type="button"
                className="btn"
                aria-label="Next period"
                onClick={() => stepCalPeriod(1)}
              >
                ▶
              </button>
            </div>
            <div className="cal-tb-search">
              <Icon name="search" size={14} />
              <input
                type="search"
                aria-label="Search calendar"
                placeholder="Search"
                value={calSearch}
                onChange={(e) => setCalSearch(e.currentTarget.value)}
              />
            </div>
          </>
        ) : (
          <div className="toolbar-spacer" />
        )}
        {aiEnabled && (
          <div
            className={`tb${assistantOpen ? " accent" : ""}`}
            role="button"
            tabIndex={0}
            aria-label="Assistant"
            aria-pressed={assistantOpen}
            onClick={() => setAssistantOpen((o) => !o)}
            onKeyDown={(e) => {
              if (e.key === "Enter" || e.key === " ") {
                e.preventDefault();
                setAssistantOpen((o) => !o);
              }
            }}
          >
            <Icon name="sparkles" />
          </div>
        )}
        {/* §3.2 rule 1: Settings is never only in the menu bar, because
            View ▸ Show Menu Bar can hide the bar. This gear and the shortcut
            are the two paths that make hiding it recoverable. It previously
            toggled email addresses — a control labelled Settings that did
            something else entirely. */}
        <div className="tb" role="button" tabIndex={0} aria-label="Settings"
             onClick={() => setSettingsOpen(true)}
             onKeyDown={(e) => {
               if (e.key === "Enter" || e.key === " ") { e.preventDefault(); setSettingsOpen(true); }
             }}>
          <Icon name="gear" />
        </div>
      </div>

      <div className="panes">
        {mode === "calendar" ? (
          <CalendarView
            span={calSpan}
            onSpanChange={setCalSpan}
            anchor={calAnchor}
            onAnchorChange={setCalAnchor}
            searchQuery={calSearch}
            newEventTick={calNewEventTick}
            showRail={sidebar}
            refreshTick={syncRefreshTick}
            onOpenContacts={() => setMode("contacts")}
          />
        ) : mode === "contacts" ? (
          <ContactsView
            refreshTick={syncRefreshTick}
            onComposeTo={onComposeTo}
            onOpenSync={() => {
              setSettingsInitialTab("data");
              setSettingsOpen(true);
            }}
          />
        ) : (
          <>
        <Sidebar
          onAddAccount={() => {
            setSkipped(false);
            setShowOnboarding(true);
          }}
          // ⚠⚠ THE MAILBOX ROW DOES NOT CLAIM SELECTION WHILE THE LIST IS
          // SHOWING SOMETHING ELSE. `selected` keys off the mailbox NAME and
          // `mailbox` keeps its last value through both a search and an open
          // smart mailbox — so without this the sidebar renders TWO
          // `aria-selected` rows and asserts two things are open at once.
          //
          // ⚠ Both cases, and the second was found only after fixing the first:
          // the smart-mailbox case was caught on the rig, and the identical
          // contradiction for a running SEARCH was still there one screenshot
          // later. `⌘⇧S`'s transient item is what is selected during a search;
          // before it existed nothing competed with the mailbox row, so this is
          // a contradiction the new item introduced rather than exposed.
          // ⚠ Empty string, not `undefined` — the prop is required, and no
          // mailbox can be named "", so it matches nothing by construction.
          selected={
            source === "store"
              ? openSmart !== undefined || unifiedView !== null || scheduledOpen || !queryIsEmpty(query)
                ? ""
                : mailbox.label
              : "All Inboxes"
          }
          {...(source === "store" && boxes
            ? {
                boxes,
                onSelect: onSelectMailbox,
                onMoveMessages,
                onCreateMailbox,
                unifiedView,
                onSelectUnified,
                scheduledOpen,
                scheduledCount: pendingOutbox.length,
                onSelectScheduled,
                onMarkAllReadMailbox,
                onRenameMailbox,
                onDeleteMailbox,
              }
            : {})}
          expanded={expanded}
          collapsed={collapsedSections}
          onToggleDisclosure={(l) => setExpanded((s) => toggle(s, l))}
          onToggleSection={(a) => setCollapsedSections((s) => toggle(s, a))}
          progress={progress}
          {...(source === "store" && boxes
            ? {
                smart: smart ?? [],
                onSelectSmart,
                onRemoveSmart,
                ...(openSmart !== undefined ? { selectedSmart: openSmart } : {}),
                // §9 point 5's transient item — present only while a search is
                // actually showing. ⚠ Keyed off the QUERY, not off `loaded`:
                // an empty result set is still a search being shown, and the
                // item vanishing on zero hits would take away the thing the
                // user is about to press ⌘⇧S on.
                ...(!queryIsEmpty(query)
                  ? {
                      searchResults: {
                        label: describeQuery(query),
                        count: loaded?.total ?? 0,
                      },
                      onSelectSearch: () => undefined,
                    }
                  : {}),
                ...(naming
                  ? {
                      naming: {
                        value: naming.value,
                        ...(naming.error ? { error: naming.error } : {}),
                        onChange: (v: string) => setNaming({ value: v }),
                        onCommit: onCommitName,
                        onCancel: () => setNaming(undefined),
                      },
                    }
                  : {}),
              }
            : {})}
          {...(statuses
            ? {
                statuses,
                onOpenError: (a: AccountStatus) => {
                  setReconsentResult(undefined);
                  setErrorFor(a);
                },
              }
            : {})}
        />
        {errorFor && (
          <AccountError
            account={errorFor}
            busy={reconsentBusy}
            {...(reconsentResult ? { result: reconsentResult } : {})}
            onClose={() => setErrorFor(undefined)}
            onReconsent={(id) => {
              setReconsentBusy(true);
              setReconsentResult(undefined);
              void reconsentAccount(id)
                .then(async (r) => {
                  setReconsentResult(r.detail);
                  // ⚠ Re-read rather than assume. The command can succeed and
                  // the account still be marked — a keyring that refused the
                  // write leaves the marker set on purpose — so the dot must
                  // come from the store, never from "we just pressed the
                  // button".
                  const st = await loadAccountStatus();
                  if (st) {
                    setStatuses(st);
                    setErrorFor(st.find((a) => a.id === id && a.state === "error"));
                  }
                })
                .finally(() => setReconsentBusy(false));
            }}
          />
        )}
        {scheduledOpen && source === "store" ? (
          <OutboxView
            entries={outboxEntries}
            nowSec={nowSec}
            onRecall={onRecallSubmission}
            onSendNow={onSendSubmissionNow}
            onReschedule={onRescheduleSubmission}
            onRetry={onRetrySubmission}
            onDiscard={onDiscardSubmission}
            onOpenCompose={() => openCompose()}
          />
        ) : (
          <>
        <MessageList
          {...(virtualWindow ? { window: virtualWindow } : {})}
          messages={messages}
          selection={selection}
          openThreads={openThreads as ReadonlySet<number>}
          grouped={grouped}
          sortbar={sortbar}
          sort={sort}
          query={query}
          {...(searchUsedIndex !== undefined ? { searchUsedIndex } : {})}
          onSelect={select}
          onContextAction={onContextAction}
          moveTargets={moveTargets}
          onMoveTo={(destId) => {
            if (selection.size > 0) onMoveMessages([...selection], destId);
          }}
          onToggleThread={(id) => setOpenThreads((s) => toggle(s, id))}
          onSort={setSort}
          onToggleGrouped={() => setGrouped((g) => !g)}
        />
        <ReadingPane
          messages={messages}
          selection={selection}
          showAddresses={addresses}
          headerOpen={headerOpen}
          onToggleHeader={() => setHeaderOpen((h) => !h)}
          body={body}
          imip={imip}
          onAllowRemote={allowRemote}
          onRespondImip={onRespondImip}
          onArchive={onArchiveSelected}
          onDelete={onDeleteSelected}
          onMarkRead={onMarkSelectedRead}
          onToggleFlag={onToggleFlagSelected}
          onSaveAttachment={(msgId, partId) => void onSaveAttachment(msgId, partId)}
          onOpenAttachment={(msgId, partId) => void onOpenAttachment(msgId, partId)}
          onReply={onReplySelected}
          onReplyAll={onReplyAllSelected}
          onForward={onForwardSelected}
          {...(source === "store" ? { onExportEml: exportMessageEml } : {})}
        />
          </>
        )}
        {aiEnabled && assistantOpen && (
          <AssistantPanel
            selectedMessageId={selectedId}
            onSelectMessage={(id) => {
              setSelection(new Set([id]));
              setAnchor(id);
            }}
            onOpenSettings={() => setSettingsOpen(true)}
            onClose={() => setAssistantOpen(false)}
          />
        )}
          </>
        )}
      </div>

      {activeRecall && (
        <div className="linkbar" role="status">
          <div className="linkbar-note">
            Sending &ldquo;{activeRecall.subject || "(No subject)"}&rdquo; in{" "}
            {formatHoldDuration(Number(activeRecall.notBefore) - nowSec)}
          </div>
          <button
            type="button"
            className="blocked-btn"
            onClick={() => void onRecallSubmission(Number(activeRecall.id))}
          >
            Recall
          </button>
          <button
            type="button"
            className="blocked-btn"
            onClick={() => void onSendSubmissionNow(Number(activeRecall.id))}
          >
            Send Now
          </button>
          <button
            type="button"
            className="blocked-btn"
            aria-label="Dismiss recall bar"
            onClick={() => {
              const id = Number(activeRecall.id);
              setDismissedRecallIds((prev) => new Set(prev).add(id));
            }}
          >
            &times;
          </button>
        </div>
      )}

      {outboxNotice && (
        <div className="linkbar" role="status">
          <div className="linkbar-note">{outboxNotice}</div>
          <button
            type="button"
            className="blocked-btn"
            onClick={() => {
              setOutboxNotice(null);
              openCompose();
            }}
          >
            Compose
          </button>
          <button
            type="button"
            className="blocked-btn"
            onClick={() => setOutboxNotice(null)}
          >
            Dismiss
          </button>
        </div>
      )}

      {failedOutbox.length > 0 && (
        <div className="linkbar" role="alert">
          <div className="linkbar-note">
            Send failed{failedOutbox[0]?.subject ? ` (${failedOutbox[0].subject})` : ""}:{" "}
            {failedOutbox[0]?.lastError ?? "permanent failure"}
          </div>
          <button
            type="button"
            className="blocked-btn"
            onClick={() => {
              const first = failedOutbox[0];
              if (!first) return;
              void onRetrySubmission(Number(first.id));
            }}
          >
            Retry
          </button>
          <button
            type="button"
            className="blocked-btn"
            onClick={() => {
              const first = failedOutbox[0];
              if (!first) return;
              void onDiscardSubmission(Number(first.id));
            }}
          >
            Delete
          </button>
        </div>
      )}

      {savedAttachment && (
        <div className="linkbar" role="status">
          <div className="linkbar-note">
            Saved {savedAttachment.filename} to <code>{savedAttachment.path}</code>
          </div>
          <button
            type="button"
            className="blocked-btn"
            onClick={() =>
              void onOpenAttachment(savedAttachment.messageId, savedAttachment.partId)
            }
          >
            Open
          </button>
          <button
            type="button"
            className="blocked-btn"
            onClick={() => setSavedAttachment(null)}
          >
            Dismiss
          </button>
        </div>
      )}

      {actionError && (
        <div className="linkbar" role="alert">
          <div className="linkbar-note">{actionError}</div>
          <button type="button" className="blocked-btn" onClick={() => setActionError(null)}>
            Dismiss
          </button>
        </div>
      )}

      {/* 10 §4 layer 6. ⚠ It tells, it does not open — see the effect above. */}
      {linkClick && (
        <div className="linkbar" role="alertdialog">
          <div className="linkbar-url">{linkClick.url}</div>
          {linkClick.isInternationalised && (
            /* ⚠ NOT a verdict. Plenty of legitimate mail links to
               internationalised hosts. It is the fact the user cannot see for
               themselves: `аpple.test` with a Cyrillic а renders identically
               to `apple.test`, and only the punycode distinguishes them. */
            <div className="linkbar-idn">
              This host is internationalised. It resolves to{" "}
              <code>{linkClick.asciiHost}</code>.
            </div>
          )}
          <div className="linkbar-note">
            Opening links is not implemented yet — nothing was opened.
          </div>
          <button type="button" className="blocked-btn" onClick={() => setLinkClick(null)}>
            Dismiss
          </button>
        </div>
      )}

      <div className="statusbar">
        <span>
          {/* ⚠ Pluralised. HANDOFF has carried "1 messages" as a known defect
              since session 9; it is one line and it was in the way. */}
          {/* ⚠⚠ THE MAILBOX'S COUNT, NOT THE LOADED PAGE'S, when the list is
              virtualised. `messages` is one page of 200; saying "200 messages"
              beside a scrollbar for 200,000 would be the same lie
              `aria-rowcount` was telling until today.
              ⚠ Unread comes from the SIDEBAR's row in that case, because it is
              a count the store already keeps — counting `messages` would count
              the page, and there is no honest way to count the unloaded rest
              from here. */}
          {/* ⚠⚠ "conversations" WHEN GROUPED, AND THE OLD WORDING WAS A LIE THE
              SCREENSHOT CAUGHT. With migration 0010 the grouped list holds one
              row per THREAD, so this counter read "10000 messages" over a
              mailbox of 200,000 — a number that is right about the rows and
              wrong about the noun, in the one place the user checks how much
              mail they have. */}
          {grouped && virtualWindow
            ? statusTotal === 1
              ? "1 conversation"
              : `${statusTotal} conversations`
            : statusTotal === 1
              ? "1 message"
              : `${statusTotal} messages`}
          ,{" "}
          {statusUnread} unread
        </span>
        {/* The layout modes now live in View, where §3.2 puts them; this is
            back to being a status readout rather than a control. */}
        {/* Three states, not two. "checking…" used to be the `else`, which was
            right while the suite ran on every mount and became a permanent lie
            the moment it was gated: a plain launch would sit on "checking…"
            for the life of the window, reporting work that was never going to
            happen. Nobody asked for a self-test, so the status bar says
            nothing about one. */}
        <span className="right">
          {selfTest
            ? `self-test ${selfTest.total - selfTest.failed}/${selfTest.total}` +
              (selfTest.failed ? ` · ${selfTest.failed} REQUIRED FAILED` : "") + " · "
            : selfTestRunning
              ? "checking… · "
              : ""}
          layout: {layout}
        </span>
      </div>

      {settingsOpen && (
        <Settings
          state={menuState}
          initialTab={settingsInitialTab}
          onClose={() => {
            setSettingsOpen(false);
            setSettingsInitialTab("general");
            setSyncRefreshTick((t) => t + 1);
          }}
          setMenubar={setMenubar}
          setAddresses={setAddresses}
          setTheme={(t) => setTheme(t)}
          setModifier={setModifier}
          aiEnabled={aiEnabled}
          onSetAiEnabled={onSetAiEnabled}
          accounts={statuses}
          // ⚠⚠ RE-READ, never patched in place. The pane can succeed at the
          // store and still leave the account looking different from what was
          // asked for — a keyring that refused a delete reports failure with
          // the row already gone — so the list comes from the store rather
          // than from "we just pressed the button". `AccountError`'s
          // re-consent takes the same care for the same reason.
          onAccountsChanged={() => {
            refreshSetup();
            void reloadStore(false);
          }}
          onReconsent={(a: AccountStatus) => {
            setReconsentResult(undefined);
            setErrorFor(a);
          }}
        />
      )}
      {aboutOpen && (
        <div
          className="sheet-scrim"
          onPointerDown={(e) => e.target === e.currentTarget && setAboutOpen(false)}
        >
          <div
            className="sheet about-dialog"
            id="about-dialog"
            role="dialog"
            aria-modal="true"
            aria-label="About Lamb Mail"
          >
            <h2>Lamb Mail</h2>
            <p className="about-ver">Version 0.2.7</p>
            <p className="about-desc">
              Desktop email, calendar, and contacts for Linux.
            </p>
            <p className="about-meta">
              Licensed under Apache-2.0 · Offline-first SQLite store
            </p>
            <div className="about-actions">
              <button
                type="button"
                className="btn primary"
                autoFocus
                onClick={() => setAboutOpen(false)}
              >
                Close
              </button>
            </div>
          </div>
        </div>
      )}
    </div>
  );
}
