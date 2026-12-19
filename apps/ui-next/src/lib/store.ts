import type { ListPage } from "../ipc/ListPage";
import type { SearchPage } from "../ipc/SearchPage";
import type { ListRow } from "../ipc/ListRow";
import type { AccountStatus } from "../ipc/AccountStatus";
import type { AccountFootprint } from "../ipc/AccountFootprint";
import type { SetupOutcome } from "../ipc/SetupOutcome";
import type { MailboxRow } from "../ipc/MailboxRow";
import type { SmartMailbox } from "../ipc/SmartMailbox";
import type { MessageBody } from "../ipc/MessageBody";
import type { OutboxEntry } from "../ipc/OutboxEntry";
import type { SavedAttachment } from "../ipc/SavedAttachment";
import type { CalendarInfo } from "../ipc/CalendarInfo";
import type { EventOccurrence } from "../ipc/EventOccurrence";
import type { ParsedEventPreview } from "../ipc/ParsedEventPreview";
import type { ImipInvite } from "../ipc/ImipInvite";
import type { ImipRsvpResult } from "../ipc/ImipRsvpResult";
import type { ContactInfo } from "../ipc/ContactInfo";
import type { RecipientSuggestion } from "../ipc/RecipientSuggestion";
import type { PreviousRecipient } from "../ipc/PreviousRecipient";
import type { AiSettings } from "../ipc/AiSettings";
import type { AiFeatureFlags } from "../ipc/AiFeatureFlags";
import type { ProviderProfileDto } from "../ipc/ProviderProfileDto";
import type { UsageSummary } from "../ipc/UsageSummary";
import type { ThreadSummaryResult } from "../ipc/ThreadSummaryResult";
import type { DraftReplyResult } from "../ipc/DraftReplyResult";
import type { ExtractResult } from "../ipc/ExtractResult";
import type { SemanticSearchHit } from "../ipc/SemanticSearchHit";
import type { McpServerDto } from "../ipc/McpServerDto";
import type { AutomationTemplateDto } from "../ipc/AutomationTemplateDto";
import type { AutomationDto } from "../ipc/AutomationDto";
import type { AutomationRunDto } from "../ipc/AutomationRunDto";
import type { PendingApprovalDto } from "../ipc/PendingApprovalDto";
import type { AuditLogEntryDto } from "../ipc/AuditLogEntryDto";
import type { UndoRunReportDto } from "../ipc/UndoRunReportDto";
import type { TriageResultDto } from "../ipc/TriageResultDto";
import type { ScheduleProposalDto } from "../ipc/ScheduleProposalDto";
import type { ImportReportDto } from "../ipc/ImportReportDto";
import type { DesktopIntegrationStatusDto } from "../ipc/DesktopIntegrationStatusDto";
import type { UpdateCheckResultDto } from "../ipc/UpdateCheckResultDto";
import type { Sort } from "../ipc/Sort";
import type { Message } from "./types";

/**
 * The message list, read from the real store.
 *
 * ⚠ **The store is the default source and the fixture is only used under
 * `--selftest`.** That split is deliberate and it costs nothing that exists
 * today: the self-test asserts on the fixture's exact contents — attachment
 * presence, thread parent/child shape, row counts — and two of those the store
 * cannot yet produce. 06 §3.2 stores a flat `thread_id`, so the parent-child
 * shape does not exist; and nothing maps `message_parts` into a list row.
 * Swapping the self-test onto real data would mean weakening 74 matrix checks
 * to accommodate missing data, which is paying in evidence for a cosmetic win.
 *
 * ⚠ So the render path for real rows is NOT matrix-covered. The QUERY behind it
 * is — `IngestHealth.list_order` and `.list_slot` are asserted on all nine
 * images — but the mapping below is not, and saying so is the point of this
 * paragraph.
 */

function invoker(): ((c: string, a?: unknown) => Promise<unknown>) | undefined {
  return (
    window as unknown as {
      __TAURI__?: { core?: { invoke: (c: string, a?: unknown) => Promise<unknown> } };
    }
  ).__TAURI__?.core?.invoke;
}

/** 06 §3.2's bitfield. ⚠ Bit 0 is `\Seen`, pinned by `idx_msg_unread`. */
const SEEN = 1n;
const FLAGGED = 4n;

/** Two letters for the avatar, from whatever the row actually has. */
function initialsOf(display: string): string {
  const parts = display
    .replace(/[<>"]/g, " ")
    .split(/[\s@.]+/)
    .filter(Boolean);
  if (parts.length === 0) return "?";
  const first = parts[0]![0] ?? "?";
  const second = parts.length > 1 ? (parts[parts.length - 1]![0] ?? "") : "";
  return (first + second).toUpperCase();
}

/**
 * A stored row, in the shape the list renders.
 *
 * ⚠ `thread`, `parent` and `files` are deliberately absent rather than
 * defaulted. A `thread: 1` on every row would render a conversation badge on
 * mail that is not a conversation, and `files: []` would claim we know a
 * message has no attachments when what we know is that nothing has looked.
 */
export function rowToMessage(r: ListRow): Message {
  const display = r.senderDisplay || r.senderAddr || "";
  const ts = Number(r.dateReceived) * 1000;
  return {
    id: Number(r.id),
    // ⚠ Spread conditionally so a flat row has NO `threadCount` key at all,
    // rather than one holding `undefined`. `exactOptionalPropertyTypes` aside,
    // the distinction is the same one this function already makes about
    // `parent`: absent means nothing counted.
    ...(r.threadCount !== null && r.threadCount !== undefined
      ? { threadCount: Number(r.threadCount) }
      : {}),
    from: { name: r.senderName ?? display, addr: r.senderAddr ?? "" },
    initials: initialsOf(display),
    ts,
    subject: r.subject ?? "",
    preview: r.preview ?? "",
    to: [],
    date: new Date(ts).toLocaleString(),
    body: "",
    unread: (BigInt(r.flags) & SEEN) === 0n,
    flagged: (BigInt(r.flags) & FLAGGED) !== 0n,
  };
}

export interface Loaded {
  readonly messages: readonly Message[];
  readonly total: number;
  /** ⚠ Set when the query itself failed, which 03 §5 must not render as an
   *  empty mailbox — "nothing here" and "we could not look" are different. */
  readonly error?: string;
}

/** One page of a mailbox. Returns `undefined` outside Tauri (browser preview). */
/** 04 §6 / 03 §9's search, against the store.
 *
 * ⚠⚠ `usedIndex` is returned, not swallowed. Migrations 0005 and 0006 both
 * emptied `messages_fts`, so on a store older than 2026-08-21 a full-text query
 * finds nothing for existing mail — and that is indistinguishable from "nothing
 * matched" in the rows alone. 03 §5 already insists an empty mailbox and a
 * search that matched nothing are different situations; this is a third, and
 * the UI can only say so if it is told. */
export async function searchMessages(
  query: string,
  offset: number,
  limit: number,
): Promise<(Loaded & { usedIndex: boolean }) | undefined> {
  const invoke = invoker();
  if (!invoke) return undefined;
  try {
    const page = (await invoke("search_messages", { query, offset, limit })) as SearchPage;
    return {
      messages: page.rows.map(rowToMessage),
      total: Number(page.total),
      usedIndex: page.usedIndex,
    };
  } catch (e) {
    return { messages: [], total: 0, usedIndex: false, error: String(e) };
  }
}

export async function loadMessages(
  mailboxId: number,
  sort: Sort,
  offset: number,
  limit: number,
  /**
   * Ask the store for one row per THREAD — 03 §5's default view.
   *
   * ⚠ A different COMMAND, not a flag on this one: `list_threads` is served by
   * migration 0010's `mailbox_threads`, and both return the same `ListPage`, so
   * the only difference the caller sees is which rows come back.
   */
  grouped = false,
): Promise<Loaded | undefined> {
  const invoke = invoker();
  if (!invoke) return undefined;
  try {
    const page = (await invoke(grouped ? "list_threads" : "list_messages", {
      mailboxId,
      sort,
      offset,
      limit,
    })) as ListPage;
    return {
      messages: page.rows.map(rowToMessage),
      total: Number(page.total),
    };
  } catch (e) {
    return { messages: [], total: 0, error: String(e) };
  }
}


/**
 * Tell the core the first page of the list is on screen — NFR-1's stopwatch.
 *
 * ⚠ The core cannot observe "interactive": it is up long before a window
 * exists, and the window exists long before rows are on it. This is the one
 * moment that means what the requirement says.
 *
 * ⚠⚠ Failures are SWALLOWED but never silent: outside Tauri there is no
 * `invoke` and nothing to report to, and inside it a rejection would otherwise
 * be invisible — the exact shape that let `lm://link-clicked` sit dead. It is a
 * measurement surface, so a failure to report must never break the app.
 */
export async function reportReady(
  rows: number,
  pageMs: number,
  queryMs: number,
): Promise<void> {
  const invoke = invoker();
  if (!invoke) return;
  try {
    await invoke("ui_ready", { rows, pageMs, queryMs });
  } catch (e) {
    console.warn("ui_ready failed", e);
  }
}

/** Every mailbox, for the sidebar. `undefined` outside Tauri. */
export async function loadMailboxes(): Promise<readonly MailboxRow[] | undefined> {
  const invoke = invoker();
  if (!invoke) return undefined;
  try {
    return (await invoke("list_mailboxes")) as MailboxRow[];
  } catch {
    return [];
  }
}

/**
 * 03 §223's account status, for the sidebar dot. `undefined` outside Tauri.
 *
 * ⚠ A COMMAND, not a subscription. 02 §5 says the UI subscribes rather than
 * polls, and that rule is about `sync:progress` — a stream of changes.
 *
 * ⚠⚠ **THE JUSTIFICATION THAT USED TO FOLLOW WAS TRUE OF ONE FIELD AND NOT OF
 * ANOTHER, AND THE GAP COST A SESSION.** It read: "a state an account STAYS in
 * until a human acts on it, so asking once when the sidebar loads and again
 * after a re-consent is the whole of the need." That is right about
 * `Auth::Expired`. It is WRONG about `pushBroken`, which goes true on a
 * watcher's second failure and false again on its own when the watcher
 * reconnects — so under the old rule the field was always `false` at the only
 * moment anything asked, and a correct, tested, rendered indicator could never
 * appear.
 *
 * ⚠ So there is now a THIRD trigger: `App.tsx` listens for `accounts:changed`
 * and calls this again. That is an INVALIDATION, not a subscription — the
 * event carries no payload and this remains the single source of truth, so
 * there is no second copy of the state to drift. 02 §5 is still not reopened.
 * See `lm-app`'s `account_status` and `sync_engine::notify_accounts_changed`.
 */
export async function loadAccountStatus(): Promise<readonly AccountStatus[] | undefined> {
  const invoke = invoker();
  if (!invoke) return undefined;
  try {
    return (await invoke("account_status")) as AccountStatus[];
  } catch {
    return [];
  }
}

/**
 * 10 §2.3's re-consent. Opens the system browser and blocks until the user
 * finishes or the listener gives up.
 *
 * ⚠ Returns the failure as a string rather than throwing: every caller has to
 * show it either way, and a rejected sign-in is an ordinary outcome — the user
 * declining on the consent screen is not an exception.
 */
export async function reconsentAccount(
  accountId: bigint,
): Promise<{ ok: boolean; detail: string }> {
  const invoke = invoker();
  if (!invoke) return { ok: false, detail: "not running in the app" };
  try {
    // ⚠⚠ The GENERATED type, not a hand-written guess at the shape. The first
    // draft matched `{ Failed: { detail } }` — serde's EXTERNALLY tagged form —
    // while `SetupOutcome` carries `#[serde(tag = "kind")]` and is INTERNALLY
    // tagged, so nothing ever matched and every refusal rendered as "the
    // sign-in did not report an outcome". `tsc` was clean, because the guess
    // was written as an inline type and an inline type cannot be wrong.
    // Caught on the rig by pressing the button and reading the screen.
    const out = (await invoke("reconsent_account", { accountId })) as SetupOutcome;
    switch (out.kind) {
      case "created":
        return { ok: true, detail: "Signed in. Syncing again." };
      case "signInRejected":
      case "failed":
        return { ok: false, detail: out.detail };
    }
  } catch (e) {
    return { ok: false, detail: String(e) };
  }
}

/**
 * 03 §11's Accounts pane — how much local mail a removal would delete.
 *
 * ⚠ Asked when the confirmation OPENS. The user is shown the size of the thing
 * before agreeing to it, not after.
 */
export async function accountFootprint(
  accountId: bigint,
): Promise<AccountFootprint | undefined> {
  const invoke = invoker();
  if (!invoke) return undefined;
  try {
    return (await invoke("account_footprint", { accountId })) as AccountFootprint;
  } catch {
    return undefined;
  }
}

/**
 * Turn one account's syncing on or off. Reversible; nothing is deleted.
 *
 * ⚠ The host restarts the sync engine as part of this call — see
 * `set_account_enabled`. Without that the column would change and the polling
 * would not, which is a switch that reports success and does nothing.
 */
export async function setAccountEnabled(
  accountId: bigint,
  enabled: boolean,
): Promise<{ ok: boolean; detail: string }> {
  const invoke = invoker();
  if (!invoke) return { ok: false, detail: "not running in the app" };
  try {
    await invoke("set_account_enabled", { accountId, enabled });
    return { ok: true, detail: "" };
  } catch (e) {
    return { ok: false, detail: String(e) };
  }
}

/**
 * Remove an account and the mail stored for it ON THIS MACHINE.
 *
 * ⚠⚠ **Nothing is deleted on the mail server.** The host issues no IMAP
 * command; re-adding the address downloads the mail again. The confirmation
 * says so to the user, and it is true because `remove_account` cannot reach the
 * network — it takes a database connection and a keyring, and neither can.
 *
 * ⚠ Returns the failure as a string rather than throwing, for
 * `reconsentAccount`'s reason: the caller has to show it either way.
 */
export async function removeAccount(
  accountId: bigint,
): Promise<{ ok: boolean; detail: string }> {
  const invoke = invoker();
  if (!invoke) return { ok: false, detail: "not running in the app" };
  try {
    await invoke("remove_account", { accountId });
    return { ok: true, detail: "" };
  } catch (e) {
    return { ok: false, detail: String(e) };
  }
}

/**
 * One message's body — 10 §4.
 *
 * ⚠⚠ **This does not return HTML, and that is the design.** The core returns a
 * `frameUrl` on the `lmmail-body:` scheme and keeps the sanitised markup on its
 * own side. If the markup came back through here, this document — the
 * application's own origin, with `__TAURI__` on its window — would be holding
 * attacker-chosen bytes and writing them into the frame itself. Layer 3's whole
 * purpose is that those bytes never touch this origin on the way in.
 *
 * ⚠ `undefined` outside Tauri. The browser preview has no store, no blobs and
 * no protocol handler, so there is no body to show and no honest way to invent
 * one.
 */
export async function loadBody(
  messageId: number,
  dark: boolean,
): Promise<MessageBody | undefined> {
  const invoke = invoker();
  if (!invoke) return undefined;
  try {
    return (await invoke("message_body", { messageId, dark })) as MessageBody;
  } catch (e) {
    return {
      messageId: BigInt(messageId),
      frameUrl: "",
      sourceType: "",
      remoteImages: 0,
      droppedCids: 0,
      senderAddr: null,
      senderDisplay: "",
      remoteAllowed: false,
      error: String(e),
      attachments: [],
    } as MessageBody;
  }
}

/**
 * 10 §4's "Always load from <sender>".
 *
 * ⚠ Takes the ADDRESS. The button says "Always load from Alex Rivera" because
 * that is what the user recognises, and it stores `alex@example.com`, because
 * 10 §1 T1 makes the display name a string any sender can choose.
 */
export async function allowRemoteFrom(
  address: string,
  displayName: string | null,
  messageId: number,
): Promise<boolean> {
  const invoke = invoker();
  if (!invoke) return false;
  try {
    await invoke("allow_remote_from", { address, displayName, messageId });
    return true;
  } catch {
    return false;
  }
}

/**
 * 03 §9 point 5's saved searches, for the sidebar's own section (§4, §215).
 *
 * ⚠ `undefined` outside Tauri, `[]` on failure — the same split every reader
 * here uses. The section simply does not render without a store, which is
 * honest: the fixture path has no saved searches and inventing two would put
 * demo rows in the one place §215 reserves for the user's own.
 */
export async function loadSmartMailboxes(): Promise<readonly SmartMailbox[] | undefined> {
  const invoke = invoker();
  if (!invoke) return undefined;
  try {
    return (await invoke("smart_mailboxes")) as SmartMailbox[];
  } catch {
    return [];
  }
}

/**
 * Saves the current search — `⌘⇧S`.
 *
 * ⚠⚠ RETURNS THE REFUSAL, never throws it away. `smart::save` has three
 * distinct user-fixable refusals — no name, an empty predicate, and a duplicate
 * name — and each is a sentence written FOR the user ("a smart mailbox called
 * \"Unread\" already exists"). Collapsing them into a boolean, the way
 * `allowRemoteFrom` can afford to, would leave the naming row saying nothing
 * while the user retypes the name that will never be accepted.
 */
export async function saveSmartMailbox(
  name: string,
  predicate: string,
): Promise<{ ok: true; id: number } | { ok: false; detail: string }> {
  const invoke = invoker();
  if (!invoke) return { ok: false, detail: "not running in the app" };
  try {
    const id = (await invoke("save_smart_mailbox", { name, predicate })) as number;
    return { ok: true, id: Number(id) };
  } catch (e) {
    // ⚠ The command maps `smart::save`'s String through `StoreError`, so what
    // arrives is the sentence, not a SQLite code. Rendered as-is.
    return { ok: false, detail: String(e) };
  }
}

/** Removes a saved search. `false` when there was no host or the delete failed. */
export async function removeSmartMailbox(id: number): Promise<boolean> {
  const invoke = invoker();
  if (!invoke) return false;
  try {
    await invoke("remove_smart_mailbox", { id });
    return true;
  } catch {
    return false;
  }
}

export interface ActionResult {
  readonly ok: boolean;
  readonly count: number;
  readonly error?: string;
}

async function runMessageAction(
  command: "set_messages_flags" | "archive_messages" | "delete_messages",
  args: Record<string, unknown>,
): Promise<ActionResult> {
  const invoke = invoker();
  if (!invoke) return { ok: false, count: 0 };
  try {
    const count = (await invoke(command, args)) as number;
    return { ok: true, count: Number(count) };
  } catch (e) {
    return { ok: false, count: 0, error: String(e) };
  }
}

export function setMessagesFlags(
  messageIds: readonly number[],
  mailboxId: number | null,
  opts: { seen?: boolean; flagged?: boolean },
): Promise<ActionResult> {
  return runMessageAction("set_messages_flags", {
    messageIds,
    mailboxId,
    seen: opts.seen ?? null,
    flagged: opts.flagged ?? null,
  });
}

export function archiveMessages(
  messageIds: readonly number[],
  mailboxId: number | null,
): Promise<ActionResult> {
  return runMessageAction("archive_messages", { messageIds, mailboxId });
}

export function deleteMessages(
  messageIds: readonly number[],
  mailboxId: number | null,
): Promise<ActionResult> {
  return runMessageAction("delete_messages", { messageIds, mailboxId });
}

export async function saveAttachment(
  messageId: number,
  partId: number,
): Promise<SavedAttachment | undefined> {
  const invoke = invoker();
  if (!invoke) return undefined;
  return (await invoke("save_attachment", { messageId, partId })) as SavedAttachment;
}

export async function openAttachment(
  messageId: number,
  partId: number,
): Promise<SavedAttachment | undefined> {
  const invoke = invoker();
  if (!invoke) return undefined;
  return (await invoke("open_attachment", { messageId, partId })) as SavedAttachment;
}

export async function loadOutbox(): Promise<readonly OutboxEntry[] | undefined> {
  const invoke = invoker();
  if (!invoke) return undefined;
  try {
    return (await invoke("list_outbox")) as OutboxEntry[];
  } catch {
    return [];
  }
}

export async function retrySubmission(opId: number): Promise<boolean> {
  const invoke = invoker();
  if (!invoke) return false;
  return Boolean(await invoke("retry_submission", { opId }));
}

export async function discardSubmission(opId: number): Promise<boolean> {
  const invoke = invoker();
  if (!invoke) return false;
  return Boolean(await invoke("discard_submission", { opId }));
}

export async function cancelSubmission(opId: number, saveAsDraft = false): Promise<boolean> {
  const invoke = invoker();
  if (!invoke) return false;
  return Boolean(await invoke("cancel_submission", { opId, saveAsDraft }));
}

export async function sendSubmissionNow(opId: number): Promise<boolean> {
  const invoke = invoker();
  if (!invoke) return false;
  return Boolean(await invoke("send_submission_now", { opId }));
}

export async function rescheduleSubmission(opId: number, sendAt: number): Promise<boolean> {
  const invoke = invoker();
  if (!invoke) return false;
  return Boolean(await invoke("reschedule_submission", { opId, sendAt }));
}

export function markMessagesJunk(
  messageIds: readonly number[],
  mailboxId: number | null,
  isJunk: boolean,
): Promise<ActionResult> {
  const invoke = invoker();
  if (!invoke) return Promise.resolve({ ok: false, count: 0 });
  return invoke("mark_messages_junk", { messageIds, mailboxId, isJunk })
    .then((count) => ({ ok: true, count: Number(count) }))
    .catch((e) => ({ ok: false, count: 0, error: String(e) }));
}

export function runRulesOnMessages(
  messageIds: readonly number[],
  mailboxId: number,
): Promise<ActionResult> {
  const invoke = invoker();
  if (!invoke) return Promise.resolve({ ok: false, count: 0 });
  return invoke("run_rules_on_messages", { messageIds, mailboxId })
    .then((count) => ({ ok: true, count: Number(count) }))
    .catch((e) => ({ ok: false, count: 0, error: String(e) }));
}

export interface EventDraftInput {
  readonly id: number | null;
  readonly calendarId: number;
  readonly summary: string;
  readonly description: string | null;
  readonly location: string | null;
  readonly startUtc: number;
  readonly endUtc: number;
  readonly tzid: string | null;
  readonly isAllDay: boolean;
  readonly rrule: string | null;
}

export interface ContactDraftInput {
  readonly id: number | null;
  readonly displayName: string;
  readonly givenName: string | null;
  readonly familyName: string | null;
  readonly organization: string | null;
  readonly title: string | null;
  readonly birthday: string | null;
  readonly isVip: boolean;
  readonly emails: readonly string[];
  readonly phones: readonly string[];
}

export async function loadCalendars(): Promise<readonly CalendarInfo[] | undefined> {
  const invoke = invoker();
  if (!invoke) return undefined;
  try {
    return (await invoke("list_calendars")) as CalendarInfo[];
  } catch {
    return [];
  }
}

export async function setCalendarVisible(calendarId: number, visible: boolean): Promise<void> {
  const invoke = invoker();
  if (!invoke) return;
  await invoke("set_calendar_visible", { calendarId, visible });
}

export async function loadOccurrences(
  startUtc: number,
  endUtc: number,
): Promise<readonly EventOccurrence[] | undefined> {
  const invoke = invoker();
  if (!invoke) return undefined;
  try {
    return (await invoke("list_occurrences", { startUtc, endUtc })) as EventOccurrence[];
  } catch {
    return [];
  }
}

export async function saveCalendarEvent(input: EventDraftInput): Promise<number> {
  const invoke = invoker();
  if (!invoke) throw new Error("not running in the app");
  const id = (await invoke("save_event", { input })) as number | bigint;
  return Number(id);
}

export async function deleteCalendarEvent(eventId: number): Promise<void> {
  const invoke = invoker();
  if (!invoke) return;
  await invoke("delete_event", { eventId });
}

export async function parseNaturalEventText(
  text: string,
  tzName?: string | null,
): Promise<ParsedEventPreview | null> {
  const invoke = invoker();
  if (!invoke) return null;
  try {
    return (await invoke("parse_natural_event", {
      text,
      tzName: tzName ?? null,
    })) as ParsedEventPreview | null;
  } catch {
    return null;
  }
}

export async function loadMessageImip(messageId: number): Promise<ImipInvite | null> {
  const invoke = invoker();
  if (!invoke) return null;
  try {
    return (await invoke("message_imip", { messageId })) as ImipInvite | null;
  } catch {
    return null;
  }
}

export async function respondToImip(
  messageId: number,
  partstat: "ACCEPTED" | "TENTATIVE" | "DECLINED",
): Promise<ImipRsvpResult | null> {
  const invoke = invoker();
  if (!invoke) return null;
  return (await invoke("respond_imip", { messageId, partstat })) as ImipRsvpResult;
}

export async function loadContacts(): Promise<readonly ContactInfo[] | undefined> {
  const invoke = invoker();
  if (!invoke) return undefined;
  try {
    return (await invoke("list_contacts")) as ContactInfo[];
  } catch {
    return [];
  }
}

export async function saveContactEntry(input: ContactDraftInput): Promise<ContactInfo> {
  const invoke = invoker();
  if (!invoke) throw new Error("not running in the app");
  return (await invoke("save_contact", { input })) as ContactInfo;
}

export async function deleteContactEntry(contactId: number): Promise<void> {
  const invoke = invoker();
  if (!invoke) return;
  await invoke("delete_contact", { contactId });
}

export async function suggestRecipients(
  query: string,
  threadId?: number | null,
  limit = 8,
): Promise<readonly RecipientSuggestion[]> {
  const invoke = invoker();
  if (!invoke) return [];
  try {
    return (await invoke("suggest_recipients", {
      query,
      threadId: threadId ?? null,
      limit,
    })) as RecipientSuggestion[];
  } catch {
    return [];
  }
}

export async function loadPreviousRecipients(): Promise<readonly PreviousRecipient[]> {
  const invoke = invoker();
  if (!invoke) return [];
  try {
    return (await invoke("list_previous_recipients")) as PreviousRecipient[];
  } catch {
    return [];
  }
}

export async function clearPreviousRecipients(addr?: string | null): Promise<number> {
  const invoke = invoker();
  if (!invoke) return 0;
  try {
    return Number((await invoke("clear_previous_recipients", { addr: addr ?? null })) as number);
  } catch {
    return 0;
  }
}

export interface AiSettingsDraft {
  readonly enabled: boolean;
  readonly egressMode: string;
  readonly monthlyCapMicros: number | null;
  readonly features: AiFeatureFlags;
}

export interface ProviderProfileDraft {
  readonly id: number | null;
  readonly name: string;
  readonly kind: string;
  readonly model: string;
  readonly baseUrl: string | null;
  readonly secretHandle: string | null;
  readonly isDefault: boolean;
}

export interface McpServerDraft {
  readonly id: number | null;
  readonly name: string;
  readonly transport: string;
  readonly configJson: string;
  readonly enabled: boolean;
}

export async function loadAiSettings(): Promise<AiSettings | null> {
  const invoke = invoker();
  if (!invoke) return null;
  try {
    return (await invoke("get_ai_settings")) as AiSettings;
  } catch {
    return null;
  }
}

export async function saveAiSettings(settings: AiSettingsDraft): Promise<void> {
  const invoke = invoker();
  if (!invoke) throw new Error("not running in the app");
  await invoke("save_ai_settings", { settings });
}

export async function loadProviderProfiles(): Promise<readonly ProviderProfileDto[]> {
  const invoke = invoker();
  if (!invoke) return [];
  try {
    return (await invoke("list_provider_profiles")) as ProviderProfileDto[];
  } catch {
    return [];
  }
}

export async function saveProviderProfile(input: ProviderProfileDraft): Promise<number> {
  const invoke = invoker();
  if (!invoke) throw new Error("not running in the app");
  return Number((await invoke("save_provider_profile", { input })) as number);
}

export async function deleteProviderProfile(profileId: number): Promise<void> {
  const invoke = invoker();
  if (!invoke) return;
  await invoke("delete_provider_profile", { profileId });
}

export async function loadAiUsage(): Promise<UsageSummary | null> {
  const invoke = invoker();
  if (!invoke) return null;
  try {
    return (await invoke("get_ai_usage")) as UsageSummary;
  } catch {
    return null;
  }
}

export async function aiSummariseThread(messageId: number): Promise<ThreadSummaryResult> {
  const invoke = invoker();
  if (!invoke) throw new Error("not running in the app");
  return (await invoke("ai_summarise_thread", { messageId })) as ThreadSummaryResult;
}

export async function aiDraftReply(messageId: number, intent: string): Promise<DraftReplyResult> {
  const invoke = invoker();
  if (!invoke) throw new Error("not running in the app");
  return (await invoke("ai_draft_reply", { messageId, intent })) as DraftReplyResult;
}

export async function aiExtractItems(messageId: number): Promise<ExtractResult> {
  const invoke = invoker();
  if (!invoke) throw new Error("not running in the app");
  return (await invoke("ai_extract_items", { messageId })) as ExtractResult;
}

export async function semanticSearchMessages(
  query: string,
  limit = 20,
): Promise<readonly SemanticSearchHit[]> {
  const invoke = invoker();
  if (!invoke) return [];
  try {
    return (await invoke("semantic_search_messages", { query, limit })) as SemanticSearchHit[];
  } catch {
    return [];
  }
}

export async function loadMcpServers(): Promise<readonly McpServerDto[]> {
  const invoke = invoker();
  if (!invoke) return [];
  try {
    return (await invoke("list_mcp_servers")) as McpServerDto[];
  } catch {
    return [];
  }
}

export async function saveMcpServer(input: McpServerDraft): Promise<number> {
  const invoke = invoker();
  if (!invoke) throw new Error("not running in the app");
  return Number((await invoke("save_mcp_server", { input })) as number);
}

export async function deleteMcpServer(serverId: number): Promise<void> {
  const invoke = invoker();
  if (!invoke) return;
  await invoke("delete_mcp_server", { serverId });
}

export interface AutomationDraft {
  readonly id: number | null;
  readonly name: string;
  readonly enabled: boolean;
  readonly triggerJson: string;
  readonly objective: string;
  readonly allowedTools: readonly string[];
  readonly maxSteps: number;
  readonly providerProfile: string | null;
  readonly approvalMode: string;
  readonly templateId: string | null;
}

export async function loadAutomationTemplates(): Promise<readonly AutomationTemplateDto[]> {
  const invoke = invoker();
  if (!invoke) return [];
  try {
    return (await invoke("list_automation_templates")) as AutomationTemplateDto[];
  } catch {
    return [];
  }
}

export async function loadAutomations(): Promise<readonly AutomationDto[]> {
  const invoke = invoker();
  if (!invoke) return [];
  try {
    return (await invoke("list_automations")) as AutomationDto[];
  } catch {
    return [];
  }
}

export async function saveAutomation(input: AutomationDraft): Promise<number> {
  const invoke = invoker();
  if (!invoke) throw new Error("not running in the app");
  return Number((await invoke("save_automation", { input })) as number);
}

export async function deleteAutomation(automationId: number): Promise<void> {
  const invoke = invoker();
  if (!invoke) return;
  await invoke("delete_automation", { automationId });
}

export async function installAutomationTemplate(templateId: string): Promise<number> {
  const invoke = invoker();
  if (!invoke) throw new Error("not running in the app");
  return Number((await invoke("install_automation_template", { templateId })) as number);
}

export async function runAutomationNow(
  automationId: number,
  triggerKind: string,
  messageIds: readonly number[],
  dryRunOverride: boolean | null,
): Promise<AutomationRunDto> {
  const invoke = invoker();
  if (!invoke) throw new Error("not running in the app");
  return (await invoke("run_automation_now", {
    automationId,
    triggerKind,
    messageIds,
    dryRunOverride,
  })) as AutomationRunDto;
}

export async function loadAutomationRuns(
  automationId: number | null = null,
  limit = 50,
): Promise<readonly AutomationRunDto[]> {
  const invoke = invoker();
  if (!invoke) return [];
  try {
    return (await invoke("list_automation_runs", { automationId, limit })) as AutomationRunDto[];
  } catch {
    return [];
  }
}

export async function loadPendingApprovals(): Promise<readonly PendingApprovalDto[]> {
  const invoke = invoker();
  if (!invoke) return [];
  try {
    return (await invoke("list_pending_approvals")) as PendingApprovalDto[];
  } catch {
    return [];
  }
}

export async function decideApproval(
  approvalId: string,
  decision: "deny" | "approve" | "always_allow",
): Promise<AutomationRunDto> {
  const invoke = invoker();
  if (!invoke) throw new Error("not running in the app");
  return (await invoke("decide_approval", { approvalId, decision })) as AutomationRunDto;
}

export async function loadAuditLog(
  runId: number | null = null,
  actorFilter: string | null = null,
  limit = 200,
): Promise<readonly AuditLogEntryDto[]> {
  const invoke = invoker();
  if (!invoke) return [];
  try {
    return (await invoke("list_audit_log", { runId, actorFilter, limit })) as AuditLogEntryDto[];
  } catch {
    return [];
  }
}

export async function exportAuditLog(format: "jsonl" | "csv"): Promise<string> {
  const invoke = invoker();
  if (!invoke) return "";
  return (await invoke("export_audit_log", { format })) as string;
}

export async function undoAutomationRun(runId: number): Promise<UndoRunReportDto> {
  const invoke = invoker();
  if (!invoke) throw new Error("not running in the app");
  return (await invoke("undo_automation_run", { runId })) as UndoRunReportDto;
}

export async function aiTriageMessages(messageIds: readonly number[]): Promise<TriageResultDto> {
  const invoke = invoker();
  if (!invoke) throw new Error("not running in the app");
  return (await invoke("ai_triage_messages", { messageIds })) as TriageResultDto;
}

export async function aiProposeMeeting(
  threadId: number,
  durationMins = 30,
  daysAhead = 5,
): Promise<ScheduleProposalDto> {
  const invoke = invoker();
  if (!invoke) throw new Error("not running in the app");
  return (await invoke("ai_propose_meeting", { threadId, durationMins, daysAhead })) as ScheduleProposalDto;
}

export async function importMboxPath(
  path: string,
  mailboxName: string | null = null,
): Promise<ImportReportDto> {
  const invoke = invoker();
  if (!invoke) throw new Error("not running in the app");
  return (await invoke("import_mbox_path", { path, mailboxName })) as ImportReportDto;
}

export async function importThunderbirdProfile(profileDir: string): Promise<ImportReportDto> {
  const invoke = invoker();
  if (!invoke) throw new Error("not running in the app");
  return (await invoke("import_thunderbird_profile", { profileDir })) as ImportReportDto;
}

export async function exportContactsVcard(): Promise<string> {
  const invoke = invoker();
  if (!invoke) return "";
  return (await invoke("export_contacts_vcard")) as string;
}

export async function importContactsVcard(vcardText: string): Promise<number> {
  const invoke = invoker();
  if (!invoke) throw new Error("not running in the app");
  return Number((await invoke("import_contacts_vcard", { vcardText })) as number);
}

export async function loadDesktopIntegrationStatus(): Promise<DesktopIntegrationStatusDto | null> {
  const invoke = invoker();
  if (!invoke) return null;
  try {
    return (await invoke("get_desktop_integration_status")) as DesktopIntegrationStatusDto;
  } catch {
    return null;
  }
}

export async function installDesktopIntegration(): Promise<DesktopIntegrationStatusDto> {
  const invoke = invoker();
  if (!invoke) throw new Error("not running in the app");
  return (await invoke("install_desktop_integration")) as DesktopIntegrationStatusDto;
}

export async function checkForUpdates(): Promise<UpdateCheckResultDto> {
  const invoke = invoker();
  if (!invoke) throw new Error("not running in the app");
  return (await invoke("check_for_updates")) as UpdateCheckResultDto;
}

export async function syncNow(): Promise<number> {
  const invoke = invoker();
  if (!invoke) return 0;
  return Number((await invoke("sync_now")) as number);
}

export async function markAllRead(mailboxId: number): Promise<number> {
  const invoke = invoker();
  if (!invoke) return 0;
  return Number((await invoke("mark_all_read", { mailboxId })) as number);
}

export async function pickLocalPath(
  mode: "file" | "dir",
  title: string,
): Promise<string | null> {
  const invoke = invoker();
  if (!invoke) return null;
  return (await invoke("pick_local_path", { mode, title })) as string | null;
}

export async function notifyDesktop(title: string, body: string): Promise<boolean> {
  const invoke = invoker();
  if (!invoke) return false;
  return Boolean((await invoke("notify_desktop", { title, body })) as boolean);
}

export async function moveMessages(
  messageIds: readonly number[],
  mailboxId: number | null,
  destMailboxId: number,
): Promise<ActionResult> {
  const invoke = invoker();
  if (!invoke) return { ok: false, count: 0 };
  try {
    const count = (await invoke("move_messages", {
      messageIds,
      mailboxId,
      destMailboxId,
    })) as number;
    return { ok: true, count: Number(count) };
  } catch (e) {
    return { ok: false, count: 0, error: String(e) };
  }
}

export async function createMailbox(accountId: number, name: string): Promise<number> {
  const invoke = invoker();
  if (!invoke) throw new Error("not running in the app");
  return Number((await invoke("create_mailbox", { accountId, name })) as number);
}

export async function createCalendar(name: string, colour: string): Promise<CalendarInfo> {
  const invoke = invoker();
  if (!invoke) throw new Error("not running in the app");
  return (await invoke("create_calendar", { name, colour })) as CalendarInfo;
}

export async function getAutostart(): Promise<boolean> {
  const invoke = invoker();
  if (!invoke) return false;
  try {
    return Boolean((await invoke("get_autostart")) as boolean);
  } catch {
    return false;
  }
}

export async function setAutostart(enabled: boolean): Promise<boolean> {
  const invoke = invoker();
  if (!invoke) return false;
  return Boolean((await invoke("set_autostart", { enabled })) as boolean);
}

export type UnifiedKind = "all_inboxes" | "flagged" | "unread";

export async function loadUnifiedMessages(
  kind: UnifiedKind,
  sort: Sort,
  offset: number,
  limit: number,
): Promise<Loaded | undefined> {
  const invoke = invoker();
  if (!invoke) return undefined;
  try {
    const page = (await invoke("list_unified_messages", {
      kind,
      sort,
      offset,
      limit,
    })) as ListPage;
    return {
      messages: page.rows.map((r) => rowToMessage(r)),
      total: Number(page.total),
    };
  } catch (e) {
    return { messages: [], total: 0, error: String(e) };
  }
}

export async function renameMailbox(mailboxId: number, newName: string): Promise<void> {
  const invoke = invoker();
  if (!invoke) throw new Error("not running in the app");
  await invoke("rename_mailbox", { mailboxId, newName });
}

export async function deleteMailbox(mailboxId: number): Promise<void> {
  const invoke = invoker();
  if (!invoke) throw new Error("not running in the app");
  await invoke("delete_mailbox", { mailboxId });
}

export async function syncCaldavSource(
  url: string,
  username: string,
  password: string,
): Promise<string> {
  const invoke = invoker();
  if (!invoke) throw new Error("not running in the app");
  return String((await invoke("sync_caldav_source", { url, username, password })) as string);
}

export async function syncCarddavSource(
  url: string,
  username: string,
  password: string,
): Promise<string> {
  const invoke = invoker();
  if (!invoke) throw new Error("not running in the app");
  return String((await invoke("sync_carddav_source", { url, username, password })) as string);
}

export async function exportMessageEml(messageId: number): Promise<string> {
  const invoke = invoker();
  if (!invoke) throw new Error("not running in the app");
  return String((await invoke("export_message_eml", { messageId })) as string);
}

export async function applyAppimageUpdate(version: string): Promise<string> {
  const invoke = invoker();
  if (!invoke) throw new Error("not running in the app");
  return String((await invoke("apply_appimage_update", { version })) as string);
}
