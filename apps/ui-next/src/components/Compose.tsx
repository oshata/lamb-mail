import { useCallback, useEffect, useRef, useState, type ReactNode } from "react";
import { Icon } from "./Icon";
import { WindowControls, type WinAction } from "./WindowControls";
import { buttonLayout, callHost, modifierDefault, windowCommand } from "../lib/host";
import { matchShortcut } from "../lib/shortcuts";
import { formatHoldDuration, getUndoHoldSecs } from "../lib/prefs";
import { evaluateComposeSafety } from "../lib/composeSafety";
import { suggestRecipients } from "../lib/store";
import type { AccountStatus } from "../ipc/AccountStatus";
import type { ComposeSeed } from "../ipc/ComposeSeed";
import type { RecipientSuggestion } from "../ipc/RecipientSuggestion";
import type { SavedDraft } from "../ipc/SavedDraft";

interface Recipient {
  readonly value: string;
  readonly ok: boolean;
}

interface AttachedFile {
  readonly filename: string;
  readonly mimeType: string;
  readonly size: number;
  readonly dataBase64: string;
}

interface DraftSnapshot {
  readonly recipients: readonly Recipient[];
  readonly cc: readonly Recipient[];
  readonly bcc: readonly Recipient[];
  readonly showCcBcc: boolean;
  readonly subject: string;
  readonly html: string;
  readonly text: string;
  readonly richText: boolean;
  readonly attachments: readonly AttachedFile[];
  readonly inReplyTo: string | null;
  readonly references: readonly string[];
}

const MAX_ATTACH_BYTES = 25 * 1024 * 1024;
const WARN_ATTACH_BYTES = 10 * 1024 * 1024;
const LOCAL_AUTOSAVE_MS = 5000;
const REMOTE_AUTOSAVE_MS = 30000;

function formatBytes(n: number): string {
  if (n < 1024) return `${n} B`;
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KB`;
  return `${(n / (1024 * 1024)).toFixed(1)} MB`;
}

function bytesToBase64(bytes: Uint8Array): string {
  const CHUNK = 12288; // multiple of 3 so intermediate chunks have no padding
  let out = "";
  for (let i = 0; i < bytes.length; i += CHUNK) {
    const slice = bytes.subarray(i, i + CHUNK);
    let bin = "";
    for (let j = 0; j < slice.length; j++) {
      bin += String.fromCharCode(slice[j]!);
    }
    out += btoa(bin);
  }
  return out;
}

type ComposeMode = "reply" | "reply_all" | "forward";

const isComposeMode = (v: string | null | undefined): v is ComposeMode =>
  v === "reply" || v === "reply_all" || v === "forward";

/** Deliberately permissive: this decides amber vs accent, not whether the user
 *  may send. §7 is explicit that an unresolvable address warns. */
const looksLikeAddress = (v: string) => /^[^@\s]+@[^@\s]+\.[^@\s]+$/.test(v.trim());

const splitAddresses = (list: readonly string[]): Recipient[] =>
  list.map((value) => ({ value, ok: looksLikeAddress(value) }));

function RecipientField({
  id,
  label,
  recipients,
  raw,
  onRawChange,
  onChange,
  trailing,
}: {
  readonly id: string;
  readonly label: string;
  readonly recipients: readonly Recipient[];
  readonly raw: string;
  readonly onRawChange: (v: string) => void;
  readonly onChange: (next: readonly Recipient[]) => void;
  readonly trailing?: ReactNode;
}) {
  const [suggestions, setSuggestions] = useState<readonly RecipientSuggestion[]>([]);
  const [focused, setFocused] = useState(false);

  const add = (v: string) => {
    const value = v.trim().replace(/[,;]$/, "");
    if (!value) return;
    onChange([...recipients, { value, ok: looksLikeAddress(value) }]);
  };

  useEffect(() => {
    const q = raw.trim();
    if (!focused || !q) {
      setSuggestions([]);
      return;
    }
    let active = true;
    const t = setTimeout(() => {
      void suggestRecipients(q, null, 6).then((items) => {
        if (active) setSuggestions(items);
      });
    }, 90);
    return () => {
      active = false;
      clearTimeout(t);
    };
  }, [raw, focused]);

  return (
    <div className="cfield ac-anchor">
      <label htmlFor={id}>{label}</label>
      <span className="ctokens">
        {recipients.map((r, i) => (
          <span
            key={`${r.value}-${i}`}
            className={`rcpt${r.ok ? "" : " unresolved"}`}
            title={r.ok ? undefined : "This does not look like an address"}
          >
            {r.value}
            <span
              className="rcpt-x"
              role="button"
              tabIndex={0}
              aria-label={`Remove ${r.value}`}
              onClick={() => onChange(recipients.filter((_, n) => n !== i))}
            >
              <Icon name="close" size={9} />
            </span>
          </span>
        ))}
      </span>
      <input
        id={id}
        aria-label={label}
        value={raw}
        onFocus={() => setFocused(true)}
        onChange={(e) => onRawChange(e.target.value)}
        onKeyDown={(e) => {
          if (e.key === "Enter" || e.key === "," || e.key === ";") {
            e.preventDefault();
            const first = suggestions[0];
            if (e.key === "Enter" && first && !raw.includes("@")) {
              const formatted = first.name ? `${first.name} <${first.addr}>` : first.addr;
              add(formatted);
            } else {
              add(raw);
            }
            onRawChange("");
            setSuggestions([]);
          } else if (e.key === "Escape") {
            setSuggestions([]);
          } else if (e.key === "Backspace" && !raw && recipients.length) {
            onChange(recipients.slice(0, -1));
          }
        }}
        onBlur={() => {
          setFocused(false);
          setSuggestions([]);
          add(raw);
          onRawChange("");
        }}
      />
      {trailing}
      {focused && suggestions.length > 0 && (
        <ul className="ac-dropdown" role="listbox" aria-label={`${label} suggestions`}>
          {suggestions.map((s) => (
            <li
              key={s.addr}
              className="ac-option"
              role="option"
              onMouseDown={(e) => {
                e.preventDefault();
                const formatted = s.name ? `${s.name} <${s.addr}>` : s.addr;
                add(formatted);
                onRawChange("");
                setSuggestions([]);
              }}
            >
              <span>{s.name ? `${s.name} <${s.addr}>` : s.addr}</span>
              <span className="ac-tag">{s.isVip ? "VIP" : s.source}</span>
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}

/**
 * §7: compose is a separate WINDOW, not a sheet — "because the reference
 * behaviour is that composing does not block reading", and a sheet blocks by
 * construction. The Rust side opens this document with ?compose=1.
 */
/**
 * The three modes `tokens.css` knows. ⚠ Anything else is dropped rather than
 * applied: `data-theme` is written to the document element, and a value from a
 * URL is not a value this window chose.
 */
const THEMES = ["light", "dark", "oled"] as const;
type ComposeTheme = (typeof THEMES)[number];

const isTheme = (v: string | null | undefined): v is ComposeTheme =>
  !!v && (THEMES as readonly string[]).includes(v);

/**
 * ⚠⚠ APPLIED AT MODULE SCOPE, BEFORE REACT MOUNTS, AND THAT IS THE POINT.
 * `tokens.css` carries a pre-JS default *"so the first paint is not a flash of
 * the wrong theme"*; setting this from a `useEffect` would put the flash back,
 * because the effect runs after the first commit.
 * ❗ This window had NO theme at all until 2026-09-09: it mounts `<Compose/>`
 * rather than `<App/>`, where the theme state and the `data-theme` write both
 * live, and `:root:not([data-theme])` takes the DARK token set unconditionally
 * — so a user who chose Light and pressed New Message got a dark window, every
 * time, since the window was drawn. `LM_MAIL_THEME` being ignored here was the
 * symptom that got noticed, because a harness was watching it; the user-facing
 * half was not.
 */
function applyTheme(mode: ComposeTheme) {
  document.documentElement.setAttribute("data-theme", mode);
}

{
  // 1. The opener's choice, carried on the URL by `open_compose` so it is in
  //    force before the first paint.
  const fromUrl = new URLSearchParams(location.search).get("theme");
  if (isTheme(fromUrl)) applyTheme(fromUrl);

  // 2. `LM_MAIL_THEME`, which `main.rs` evaluates into EVERY window from
  //    `on_page_load`. ⚠ `main.tsx`'s stub only records into `__pendingTheme`;
  //    `App` drains it on mount and this window never did, so the value was
  //    written and dropped.
  const pending = window.__pendingTheme;
  if (isTheme(pending)) {
    applyTheme(pending);
    window.__pendingTheme = undefined;
  }

  // 3. And replace the recording stub, so an eval arriving AFTER this module
  //    has run still lands. `on_page_load` can fire either side of it.
  window.__setTheme = (m) => {
    if (isTheme(m)) applyTheme(m);
  };
}

export function Compose() {
  const [recipients, setRecipients] = useState<readonly Recipient[]>([]);
  const [raw, setRaw] = useState("");
  const [cc, setCc] = useState<readonly Recipient[]>([]);
  const [rawCc, setRawCc] = useState("");
  const [bcc, setBcc] = useState<readonly Recipient[]>([]);
  const [rawBcc, setRawBcc] = useState("");
  const [showCcBcc, setShowCcBcc] = useState(false);
  const [richText, setRichText] = useState(true);
  const [subject, setSubject] = useState("");
  const [inReplyTo, setInReplyTo] = useState<string | null>(null);
  const [references, setReferences] = useState<readonly string[]>([]);
  const [attachments, setAttachments] = useState<readonly AttachedFile[]>([]);
  const [dragOver, setDragOver] = useState(false);
  const [undo, setUndo] = useState<{
    opId: number;
    remaining: number;
    scheduledAt?: number;
    snapshot: DraftSnapshot;
  } | null>(null);
  const [scheduleOpen, setScheduleOpen] = useState(false);
  const [customSendAt, setCustomSendAt] = useState(() => {
    const d = new Date(Date.now() + 3600 * 1000);
    const pad = (n: number) => String(n).padStart(2, "0");
    return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}T${pad(d.getHours())}:${pad(d.getMinutes())}`;
  });
  const fileInputRef = useRef<HTMLInputElement | null>(null);
  // ⚠⚠ The account is FETCHED, not assumed. This window showed a hard-coded
  // "Lucas Rose <lucas@me.com>" from the day it was drawn — placeholder text in
  // the one field that decides who a message comes from.
  const [accounts, setAccounts] = useState<readonly AccountStatus[]>([]);
  const [selectedAccountId, setSelectedAccountId] = useState<string>("");
  const preferredAccountIdRef = useRef<string | null>(null);
  const [status, setStatus] = useState("Draft saved");
  const [sending, setSending] = useState(false);
  const [draftId, setDraftId] = useState<number | null>(null);
  const [savedDrafts, setSavedDrafts] = useState<readonly SavedDraft[]>([]);
  const [dirtyTick, setDirtyTick] = useState(0);
  const [safetyWarnings, setSafetyWarnings] = useState<readonly string[]>([]);
  const lastRemoteSyncRef = useRef<number>(0);
  // ⚠ A ref, not state. The body is `contentEditable`, and making React own its
  // children fights the browser over the caret on every keystroke.
  const bodyRef = useRef<HTMLDivElement | null>(null);
  const markDirty = useCallback(() => {
    setSafetyWarnings([]);
    setDirtyTick((n) => n + 1);
  }, []);

  const account =
    accounts.find((a) => String(a.id) === selectedAccountId) ?? accounts[0];

  // ⚠⚠ ADDED 2026-08-19, after looking at this window on the viewport rig.
  // It runs `decorations: false` like the main one, drew NO window controls,
  // and mounts `<Compose/>` rather than `<App/>` — so §12's `⌘W` handler,
  // which lives in App, never existed here either. **The window could not be
  // closed by any means the app provided**; only the window manager's own
  // Alt+F4 got out of it, and a desktop is not obliged to offer one.
  //
  // Invisible to the matrix by construction: it runs headless, and the compose
  // window is checked for RENDERING, not for what it renders. Found by looking,
  // which is now the third user-visible defect found that way and none other.
  const [wm, setWm] = useState<{ side: string; order: readonly string[] }>({
    side: "right",
    order: ["minimise", "maximise", "close"],
  });
  const [modifier, setModifier] = useState<"ctrl" | "super">("ctrl");

  useEffect(() => {
    void (async () => {
      const [layoutInfo, mod] = await Promise.all([buttonLayout(), modifierDefault()]);
      setWm({ side: layoutInfo.side, order: layoutInfo.order });
      setModifier(mod);
    })();
  }, []);

  const onWindowAction = useCallback((a: WinAction) => {
    void windowCommand(a);
  }, []);

  // The compose window's liveness signal — the self-test deliberately does not
  // run here, because two windows reporting would give the matrix two verdicts
  // for one launch.
  //
  // ⚠ It reports the window-control COUNT, so "this window can be closed" is
  // gated on all nine images rather than being something somebody looked at
  // once. It shipped un-closable precisely because nothing checked: the matrix
  // asserted the window RENDERED and never what it rendered.
  //
  // ⚠⚠ Reported from an EFFECT, which runs after commit. The first version
  // fired from `main.tsx` inside `requestAnimationFrame` and reported
  // `controls=0` for a window whose controls were visible in a screenshot —
  // React 19 commits asynchronously, so the DOM was not there yet.
  useEffect(() => {
    const tauri = (window as unknown as {
      __TAURI__?: { core?: { invoke: (c: string, a?: unknown) => Promise<unknown> } };
    }).__TAURI__;
    void tauri?.core?.invoke("compose_ready", {
      webkit: /AppleWebKit\/([\d.]+)/.exec(navigator.userAgent)?.[1] ?? "?",
      controls: document.querySelectorAll("#wincontrols .wc").length,
      // ⚠ Read back off the DOCUMENT rather than reported from the value this
      // module applied. A theme that was computed and not applied is exactly
      // the bug this window had, and an intent-based report would have called
      // it fixed.
      theme: document.documentElement.getAttribute("data-theme") ?? "none",
    });
  }, []);

  // 03 §11's accounts are the only source of a From address.
  useEffect(() => {
    void (async () => {
      const all = await callHost<AccountStatus[]>("account_status");
      // ⚠ Only ENABLED ones. A paused account cannot send, and offering it
      // as the sender would fail at dispatch rather than here.
      const enabled = (all ?? []).filter((a) => a.enabled);
      setAccounts(enabled);
      const pref = preferredAccountIdRef.current;
      const match = pref ? enabled.find((a) => String(a.id) === pref) : undefined;
      if (match) {
        setSelectedAccountId(String(match.id));
      } else if (enabled[0]) {
        setSelectedAccountId(String(enabled[0].id));
      }
      const drafts = await callHost<SavedDraft[]>("list_drafts");
      if (drafts) setSavedDrafts(drafts);
    })();
  }, []);

  useEffect(() => {
    if (!account) return;
    let active = true;
    void callHost<string | null>("get_signature", {
      accountId: Number(account.id),
    }).then((sig) => {
      if (!active || !sig || !sig.trim()) return;
      if (dirtyTick > 0 || draftId !== null) return;
      if (!bodyRef.current || bodyRef.current.innerText.trim().length > 0) return;
      bodyRef.current.innerText = `\n\n-- \n${sig}`;
    });
    return () => {
      active = false;
    };
  }, [account, dirtyTick, draftId]);

  const loadSeed = useCallback(async (mode: ComposeMode, messageId: number) => {
    const seed = await callHost<ComposeSeed | null>("prepare_compose", {
      messageId,
      mode,
    });
    if (!seed) return;
    const pref = String(seed.accountId);
    preferredAccountIdRef.current = pref;
    setSelectedAccountId(pref);
    setRecipients(splitAddresses(seed.to));
    setRaw("");
    setCc(splitAddresses(seed.cc));
    setRawCc("");
    setBcc([]);
    setRawBcc("");
    setShowCcBcc(seed.cc.length > 0);
    setSubject(seed.subject);
    setInReplyTo(seed.inReplyTo);
    setReferences(seed.references);
    if (bodyRef.current) {
      bodyRef.current.innerText = seed.body;
    }
    if (mode === "forward") {
      document.getElementById("c-to")?.focus();
    } else if (bodyRef.current) {
      bodyRef.current.focus();
      const sel = window.getSelection();
      if (sel) {
        const range = document.createRange();
        range.setStart(bodyRef.current, 0);
        range.collapse(true);
        sel.removeAllRanges();
        sel.addRange(range);
      }
    }
  }, []);

  useEffect(() => {
    window.__loadComposeSeed = (mode, messageId) => {
      void loadSeed(mode, messageId);
    };
    const params = new URLSearchParams(location.search);
    const mode = params.get("mode");
    const replyTo = Number(params.get("replyTo"));
    if (isComposeMode(mode) && Number.isInteger(replyTo) && replyTo > 0) {
      void loadSeed(mode, replyTo);
    } else {
      try {
        const preTo = localStorage.getItem("lm-mail:compose-to");
        if (preTo) {
          localStorage.removeItem("lm-mail:compose-to");
          setRecipients(
            splitAddresses(
              preTo
                .split(",")
                .map((x) => x.trim())
                .filter(Boolean),
            ),
          );
        }
      } catch {
        // ignore
      }
    }
  }, [loadSeed]);

  const addFiles = useCallback(
    async (files: FileList | null) => {
      if (!files || files.length === 0) return;
      let total = attachments.reduce((sum, a) => sum + a.size, 0);
      const added: AttachedFile[] = [];
      for (const f of [...files]) {
        if (total + f.size > MAX_ATTACH_BYTES) {
          setStatus("Attachments exceed the 25 MB limit");
          break;
        }
        const buf = new Uint8Array(await f.arrayBuffer());
        total += buf.byteLength;
        added.push({
          filename: f.name || "attachment.bin",
          mimeType: f.type || "application/octet-stream",
          size: buf.byteLength,
          dataBase64: bytesToBase64(buf),
        });
      }
      if (added.length > 0) {
        setAttachments((prev) => [...prev, ...added]);
      }
    },
    [attachments],
  );

  useEffect(() => {
    if (!undo) return;
    if (undo.remaining <= 0) {
      setUndo(null);
      setStatus("Queued to send");
      return;
    }
    const timer = setTimeout(() => {
      setUndo((u) => (u ? { ...u, remaining: u.remaining - 1 } : null));
    }, 1000);
    return () => clearTimeout(timer);
  }, [undo]);

  const cancelUndo = useCallback(async () => {
    if (!undo) return;
    const current = undo;
    const cancelled = await callHost<boolean>("cancel_submission", {
      opId: current.opId,
      saveAsDraft: false,
    });
    setUndo(null);
    if (!cancelled) {
      setStatus("Too late to recall \u2014 already sending");
      return;
    }
    const s = current.snapshot;
    setRecipients(s.recipients);
    setRaw("");
    setCc(s.cc);
    setRawCc("");
    setBcc(s.bcc);
    setRawBcc("");
    setShowCcBcc(s.showCcBcc);
    setSubject(s.subject);
    setRichText(s.richText);
    setAttachments(s.attachments);
    setInReplyTo(s.inReplyTo);
    setReferences(s.references);
    if (bodyRef.current) {
      if (s.richText) bodyRef.current.innerHTML = s.html;
      else bodyRef.current.innerText = s.text;
    }
    setStatus("Message recalled");
    markDirty();
  }, [undo, markDirty]);

  const sendNowFromUndo = useCallback(async () => {
    if (!undo) return;
    const current = undo;
    const sent = await callHost<boolean>("send_submission_now", {
      opId: current.opId,
    });
    setUndo(null);
    setStatus(sent ? "Queued to send" : "Already sending");
  }, [undo]);

  const saveCurrentDraft = useCallback(
    async (syncRemote: boolean) => {
      if (!account || sending || undo) return;
      const flush = (list: readonly Recipient[], r: string) => {
        const pending = r.trim().replace(/[,;]$/, "");
        return [...list.map((x) => x.value), ...(pending ? [pending] : [])];
      };
      const toList = flush(recipients, raw);
      const ccList = flush(cc, rawCc);
      const bccList = flush(bcc, rawBcc);
      const plainBody = bodyRef.current?.innerText ?? "";
      const htmlBody = richText ? (bodyRef.current?.innerHTML ?? "") : null;
      if (
        toList.length === 0 &&
        ccList.length === 0 &&
        bccList.length === 0 &&
        !subject.trim() &&
        !plainBody.trim()
      ) {
        return;
      }
      try {
        const id = await callHost<number>("save_draft", {
          draftId,
          accountId: Number(account.id),
          from: account.email,
          to: toList,
          cc: ccList,
          bcc: bccList,
          subject,
          bodyPlain: plainBody,
          bodyHtml: htmlBody && htmlBody.trim() ? htmlBody : null,
          richText,
          inReplyTo,
          references,
          syncRemote,
        });
        if (id !== undefined) {
          setDraftId(Number(id));
          setStatus(syncRemote ? "Draft synced" : "Draft saved");
          if (syncRemote) {
            lastRemoteSyncRef.current = Date.now();
          }
        }
      } catch (e) {
        setStatus(String(e));
      }
    },
    [
      account,
      bcc,
      cc,
      draftId,
      inReplyTo,
      raw,
      rawBcc,
      rawCc,
      recipients,
      references,
      richText,
      sending,
      subject,
      undo,
    ],
  );

  useEffect(() => {
    if (dirtyTick === 0 || undo || sending) return;
    const t = setTimeout(() => void saveCurrentDraft(false), LOCAL_AUTOSAVE_MS);
    return () => clearTimeout(t);
  }, [dirtyTick, undo, sending, saveCurrentDraft]);

  useEffect(() => {
    if (dirtyTick === 0 || undo || sending) return;
    const delay =
      lastRemoteSyncRef.current === 0
        ? REMOTE_AUTOSAVE_MS
        : Math.max(1000, REMOTE_AUTOSAVE_MS - (Date.now() - lastRemoteSyncRef.current));
    const t = setTimeout(() => void saveCurrentDraft(true), delay);
    return () => clearTimeout(t);
  }, [dirtyTick, undo, sending, saveCurrentDraft]);

  const resumeDraft = useCallback((d: SavedDraft) => {
    const acc = String(d.accountId);
    preferredAccountIdRef.current = acc;
    setSelectedAccountId(acc);
    setRecipients(splitAddresses(d.to));
    setRaw("");
    setCc(splitAddresses(d.cc));
    setRawCc("");
    setBcc(splitAddresses(d.bcc));
    setRawBcc("");
    setShowCcBcc(d.cc.length > 0 || d.bcc.length > 0);
    setSubject(d.subject);
    setRichText(d.richText);
    setInReplyTo(d.inReplyTo);
    setReferences(d.references);
    if (bodyRef.current) {
      if (d.richText && d.bodyHtml) bodyRef.current.innerHTML = d.bodyHtml;
      else bodyRef.current.innerText = d.bodyPlain;
    }
    setDraftId(Number(d.id));
    setDirtyTick(0);
    setStatus("Draft loaded");
  }, []);

  const discardDraft = useCallback(async () => {
    if (draftId !== null) {
      const removedId = draftId;
      await callHost<boolean>("delete_draft", { draftId: removedId });
      setSavedDrafts((xs) => xs.filter((d) => Number(d.id) !== removedId));
    }
    setRecipients([]);
    setRaw("");
    setCc([]);
    setRawCc("");
    setBcc([]);
    setRawBcc("");
    setSubject("");
    setAttachments([]);
    setInReplyTo(null);
    setReferences([]);
    if (bodyRef.current) {
      bodyRef.current.innerHTML = "";
    }
    setDraftId(null);
    setDirtyTick(0);
    setStatus("Draft discarded");
  }, [draftId]);

  const send = useCallback(
    async (skipSafety = false, sendAtUnix?: number) => {
      if (sending) return;
      // ⚠ Whatever is still in the input counts as a recipient. Requiring the
      // user to press Enter first loses the address they just typed, silently.
      const flush = (list: readonly Recipient[], r: string) => {
        const pending = r.trim().replace(/[,;]$/, "");
        return [...list.map((x) => x.value), ...(pending ? [pending] : [])];
      };
      const toList = flush(recipients, raw);
      const ccList = flush(cc, rawCc);
      const bccList = flush(bcc, rawBcc);
      if (!account) {
        setStatus("No account is set up to send from");
        return;
      }
      if (toList.length + ccList.length + bccList.length === 0) {
        setStatus("Add at least one recipient");
        return;
      }
      const plainBody = bodyRef.current?.innerText ?? "";
      const htmlBody = richText ? (bodyRef.current?.innerHTML ?? "") : null;
      if (!skipSafety) {
        const warnings = evaluateComposeSafety({
          fromEmail: account.email,
          recipients: [...toList, ...ccList, ...bccList],
          plainBody,
          attachmentCount: attachments.length,
        });
        if (warnings.length > 0) {
          setSafetyWarnings(warnings);
          setStatus("Review warning before sending");
          return;
        }
      }
      setSafetyWarnings([]);
    const snapshot: DraftSnapshot = {
      recipients: splitAddresses(toList),
      cc: splitAddresses(ccList),
      bcc: splitAddresses(bccList),
      showCcBcc: showCcBcc || ccList.length > 0 || bccList.length > 0,
      subject,
      html: htmlBody ?? "",
      text: plainBody,
      richText,
      attachments,
      inReplyTo,
      references,
    };
    const nowSec = Math.floor(Date.now() / 1000);
    const isScheduled = typeof sendAtUnix === "number" && sendAtUnix > nowSec;
    const holdSecs = isScheduled ? 0 : getUndoHoldSecs();
    setSending(true);
    setUndo(null);
    setScheduleOpen(false);
    setStatus(isScheduled ? "Scheduling\u2026" : "Queueing\u2026");
    try {
      const opId = await callHost<number>("compose_and_queue", {
        accountId: account.id,
        from: account.email,
        to: toList,
        cc: ccList,
        bcc: bccList,
        subject,
        body: plainBody,
        htmlBody: htmlBody && htmlBody.trim() ? htmlBody : null,
        attachments: attachments.map((a) => ({
          filename: a.filename,
          mimeType: a.mimeType,
          dataBase64: a.dataBase64,
        })),
        inReplyTo,
        references,
        holdSecs,
        sendAt: isScheduled ? sendAtUnix : null,
      });
      setRecipients([]);
      setRaw("");
      setCc([]);
      setRawCc("");
      setBcc([]);
      setRawBcc("");
      setAttachments([]);
      setInReplyTo(null);
      setReferences([]);
      if (bodyRef.current) {
        bodyRef.current.innerHTML = "";
      }
      if (draftId !== null) {
        const sentDraftId = draftId;
        void callHost<boolean>("delete_draft", { draftId: sentDraftId });
        setSavedDrafts((xs) => xs.filter((d) => Number(d.id) !== sentDraftId));
        setDraftId(null);
      }
      setDirtyTick(0);
      if (isScheduled && opId !== undefined) {
        setUndo({
          opId: Number(opId),
          remaining: sendAtUnix - nowSec,
          scheduledAt: sendAtUnix,
          snapshot,
        });
        setStatus(`Scheduled for ${new Date(sendAtUnix * 1000).toLocaleString([], { weekday: "short", month: "short", day: "numeric", hour: "numeric", minute: "2-digit" })}`);
      } else if (holdSecs > 0 && opId !== undefined) {
        setUndo({ opId: Number(opId), remaining: holdSecs, snapshot });
        setStatus(`Sending in ${formatHoldDuration(holdSecs)}`);
      } else {
        // ⚠⚠ "Queued", not "Sent", and the difference is the whole point of §7's
        // queue: the row is durable and the dispatcher sends it, so this window
        // does not wait on a server and a closed app does not lose the message.
        // ❗ Claiming "Sent" here would be a lie the user could act on.
        setStatus("Queued to send");
      }
    } catch (e) {
      // ⚠ The reason, verbatim. "Could not send" tells the user nothing they
      // can act on, and the Rust side already returns a sentence.
      setStatus(String(e));
    } finally {
      setSending(false);
    }
  }, [
    account,
    attachments,
    bcc,
    cc,
    draftId,
    inReplyTo,
    raw,
    rawBcc,
    rawCc,
    recipients,
    references,
    richText,
    sending,
    showCcBcc,
    subject,
  ]);

  // §12. ⚠ Escape closes as well as `⌘W`, and `⌘⇧D` sends from anywhere in the window.
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.preventDefault();
        void windowCommand("close");
        return;
      }
      const cmd = matchShortcut(e, modifier);
      if (cmd === "closeWindow") {
        e.preventDefault();
        void windowCommand("close");
      } else if (cmd === "send") {
        e.preventDefault();
        void send();
      }
    };
    document.addEventListener("keydown", onKey);
    return () => document.removeEventListener("keydown", onKey);
  }, [modifier, send]);

  const totalAttachBytes = attachments.reduce((sum, a) => sum + a.size, 0);

  return (
    <div
      id="compose"
      data-richtext={richText ? "on" : "off"}
      className={dragOver ? "drop-active" : undefined}
      onDragOver={(e) => {
        e.preventDefault();
        setDragOver(true);
      }}
      onDragLeave={() => setDragOver(false)}
      onDrop={(e) => {
        e.preventDefault();
        setDragOver(false);
        void addFiles(e.dataTransfer?.files ?? null);
      }}
    >
      <input
        ref={fileInputRef}
        type="file"
        multiple
        style={{ display: "none" }}
        onChange={(e) => {
          void addFiles(e.target.files);
          e.target.value = "";
        }}
      />
      <div id="compose-bar" data-tauri-drag-region>
        <span className="cbar-actions">
          <span
            className="tb"
            role="button"
            tabIndex={0}
            aria-label="Attach file"
            onClick={() => fileInputRef.current?.click()}
            onKeyDown={(e) => {
              if (e.key === "Enter" || e.key === " ") {
                e.preventDefault();
                fileInputRef.current?.click();
              }
            }}
          >
            <Icon name="paperclip" />
          </span>
          {/* §7: "Send is the only filled button in the window." */}
          <span
            className="btn-send"
            role="button"
            tabIndex={0}
            aria-disabled={sending}
            onClick={() => void send()}
            onKeyDown={(e) => {
              if (e.key === "Enter" || e.key === " ") {
                e.preventDefault();
                void send();
              }
            }}
          >
            Send
          </span>
          <span className="schedule-anchor">
            <span
              className="tb btn-schedule"
              role="button"
              tabIndex={0}
              aria-label="Send Later"
              aria-expanded={scheduleOpen}
              title="Schedule send for later"
              onClick={() => setScheduleOpen((o) => !o)}
              onKeyDown={(e) => {
                if (e.key === "Enter" || e.key === " ") {
                  e.preventDefault();
                  setScheduleOpen((o) => !o);
                }
              }}
            >
              <Icon name="clock" size={14} />
            </span>
            {scheduleOpen && (
              <div className="schedule-popover" role="dialog" aria-label="Schedule send">
                <div className="schedule-title">Send Later</div>
                <button
                  type="button"
                  className="schedule-opt"
                  onClick={() => void send(false, Math.floor(Date.now() / 1000) + 3600)}
                >
                  In 1 hour
                </button>
                <button
                  type="button"
                  className="schedule-opt"
                  onClick={() => {
                    const d = new Date();
                    if (d.getHours() < 17) {
                      d.setHours(18, 0, 0, 0);
                    } else {
                      d.setTime(d.getTime() + 3 * 3600 * 1000);
                    }
                    void send(false, Math.floor(d.getTime() / 1000));
                  }}
                >
                  Later today
                </button>
                <button
                  type="button"
                  className="schedule-opt"
                  onClick={() => {
                    const d = new Date();
                    d.setDate(d.getDate() + 1);
                    d.setHours(9, 0, 0, 0);
                    void send(false, Math.floor(d.getTime() / 1000));
                  }}
                >
                  Tomorrow morning (9:00 AM)
                </button>
                <button
                  type="button"
                  className="schedule-opt"
                  onClick={() => {
                    const d = new Date();
                    const daysUntilMon = ((8 - d.getDay()) % 7) || 7;
                    d.setDate(d.getDate() + daysUntilMon);
                    d.setHours(9, 0, 0, 0);
                    void send(false, Math.floor(d.getTime() / 1000));
                  }}
                >
                  Monday morning (9:00 AM)
                </button>
                <div className="schedule-custom">
                  <input
                    type="datetime-local"
                    aria-label="Custom send date and time"
                    value={customSendAt}
                    onChange={(e) => setCustomSendAt(e.currentTarget.value)}
                  />
                  <button
                    type="button"
                    className="btn-undo"
                    onClick={() => {
                      const ms = Date.parse(customSendAt);
                      const ts = Number.isFinite(ms) ? Math.floor(ms / 1000) : 0;
                      if (ts <= Math.floor(Date.now() / 1000)) {
                        setStatus("Pick a future date and time");
                        setScheduleOpen(false);
                        return;
                      }
                      void send(false, ts);
                    }}
                  >
                    Schedule
                  </button>
                </div>
              </div>
            )}
          </span>
        </span>
        <WindowControls side={wm.side} order={wm.order} onAction={onWindowAction} />
      </div>

      <div id="compose-fields">
        <div className="cfield">
          <label htmlFor="c-from">From</label>
          {accounts.length > 1 ? (
            <select
              id="c-from"
              className="cfrom-select"
              aria-label="From"
              value={account ? String(account.id) : ""}
              onChange={(e) => setSelectedAccountId(e.target.value)}
            >
              {accounts.map((a) => (
                <option key={String(a.id)} value={String(a.id)}>
                  {a.displayName} &lt;{a.email}&gt;
                </option>
              ))}
            </select>
          ) : (
            <span className="cfrom" id="c-from">
              {account ? `${account.displayName} <${account.email}>` : "No account"}
            </span>
          )}
        </div>
        <RecipientField
          id="c-to"
          label="To"
          recipients={recipients}
          raw={raw}
          onRawChange={(v) => {
            setRaw(v);
            markDirty();
          }}
          onChange={(next) => {
            setRecipients(next);
            markDirty();
          }}
          trailing={
            <span
              className="cc-toggle"
              role="button"
              tabIndex={0}
              aria-expanded={showCcBcc}
              onClick={() => setShowCcBcc((v) => !v)}
              onKeyDown={(e) => {
                if (e.key === "Enter" || e.key === " ") {
                  e.preventDefault();
                  setShowCcBcc((v) => !v);
                }
              }}
            >
              Cc/Bcc
            </span>
          }
        />
        {showCcBcc && (
          <>
            <RecipientField
              id="c-cc"
              label="Cc"
              recipients={cc}
              raw={rawCc}
              onRawChange={(v) => {
                setRawCc(v);
                markDirty();
              }}
              onChange={(next) => {
                setCc(next);
                markDirty();
              }}
            />
            <RecipientField
              id="c-bcc"
              label="Bcc"
              recipients={bcc}
              raw={rawBcc}
              onRawChange={(v) => {
                setRawBcc(v);
                markDirty();
              }}
              onChange={(next) => {
                setBcc(next);
                markDirty();
              }}
            />
          </>
        )}
        <div className="cfield">
          <label htmlFor="c-subject">Subject</label>
          <input
            id="c-subject"
            aria-label="Subject"
            value={subject}
            onChange={(e) => {
              setSubject(e.target.value);
              markDirty();
            }}
          />
        </div>
      </div>

      <div id="compose-body" ref={bodyRef} contentEditable role="textbox"
           aria-multiline="true" aria-label="Message body"
           onInput={markDirty}
           suppressContentEditableWarning />

      {attachments.length > 0 && (
        <div id="compose-attachments">
          {attachments.map((a, i) => (
            <span key={`${a.filename}-${i}`} className="cattach">
              <Icon name="paperclip" size={12} />
              <span>{a.filename}</span>
              <span className="cattach-size">{formatBytes(a.size)}</span>
              <span
                className="rcpt-x"
                role="button"
                tabIndex={0}
                aria-label={`Remove ${a.filename}`}
                onClick={() => setAttachments((xs) => xs.filter((_, n) => n !== i))}
              >
                <Icon name="close" size={9} />
              </span>
            </span>
          ))}
          {totalAttachBytes > WARN_ATTACH_BYTES && (
            <span className="cattach-warn">
              Total {formatBytes(totalAttachBytes)} (25 MB max)
            </span>
          )}
        </div>
      )}

      <div id="compose-foot">
        {/* §7: the formatting bar is HIDDEN in plain-text mode, not disabled —
            a disabled control still says the capability exists here. */}
        <span className="fmt" id="c-fmt">
          {(["Bold", "Italic", "Underline"] as const).map((label) => (
            <span
              key={label}
              className="tb"
              role="button"
              tabIndex={0}
              aria-label={label}
              onMouseDown={(e) => e.preventDefault()}
              onClick={() => {
                bodyRef.current?.focus();
                document.execCommand(label.toLowerCase());
                markDirty();
              }}
              onKeyDown={(e) => {
                if (e.key === "Enter" || e.key === " ") {
                  e.preventDefault();
                  bodyRef.current?.focus();
                  document.execCommand(label.toLowerCase());
                  markDirty();
                }
              }}
            >
              {label[0]}
            </span>
          ))}
        </span>
        <span
          id="c-plain"
          className="lhead-o"
          role="button"
          tabIndex={0}
          onClick={() => {
            setRichText((r) => !r);
            markDirty();
          }}
        >
          {richText ? "Rich text" : "Plain text"}
        </span>
        {!undo &&
          draftId === null &&
          savedDrafts.length > 0 &&
          recipients.length === 0 &&
          !raw.trim() &&
          cc.length === 0 &&
          !rawCc.trim() &&
          bcc.length === 0 &&
          !rawBcc.trim() &&
          !subject.trim() &&
          attachments.length === 0 &&
          !(bodyRef.current?.innerText ?? "").trim() && (
            <button
              type="button"
              className="btn-draft"
              onClick={() => resumeDraft(savedDrafts[0]!)}
            >
              Resume draft
            </button>
          )}
        {!undo && draftId !== null && (
          <button
            type="button"
            className="btn-draft"
            onClick={() => void discardDraft()}
          >
            Discard
          </button>
        )}
        {!undo && safetyWarnings.length > 0 && (
          <>
            <span className="csafety-warn">{safetyWarnings.join(" · ")}</span>
            <button
              type="button"
              className="btn-undo"
              onClick={() => void send(true)}
            >
              Send anyway
            </button>
            <button
              type="button"
              className="btn-draft"
              onClick={() => {
                setSafetyWarnings([]);
                setStatus("Send paused");
              }}
            >
              Cancel
            </button>
          </>
        )}
        <span id="c-draft">
          {undo
            ? undo.scheduledAt
              ? `Scheduled for ${new Date(undo.scheduledAt * 1000).toLocaleString([], { weekday: "short", month: "short", day: "numeric", hour: "numeric", minute: "2-digit" })}`
              : `Sending in ${formatHoldDuration(undo.remaining)}`
            : status}
        </span>
        {undo && (
          <>
            <button
              type="button"
              className="btn-draft"
              onClick={() => void sendNowFromUndo()}
            >
              Send Now
            </button>
            <button
              type="button"
              className="btn-undo"
              onClick={() => void cancelUndo()}
            >
              Recall
            </button>
          </>
        )}
      </div>
    </div>
  );
}
