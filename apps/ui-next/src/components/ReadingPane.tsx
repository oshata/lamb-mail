import { useRef, useState } from "react";
import type { Message } from "../lib/types";
import type { MessageBody } from "../ipc/MessageBody";
import type { ImipInvite } from "../ipc/ImipInvite";
import { partyLabel } from "../lib/format";
import { getReaderZoomPref, setReaderZoomPref } from "../lib/prefs";
import { Icon } from "./Icon";

interface Props {
  readonly messages: readonly Message[];
  readonly selection: ReadonlySet<number>;
  readonly showAddresses: boolean;
  readonly headerOpen: boolean;
  readonly onToggleHeader: () => void;
  /** ⚠ `undefined` means "not loaded yet", `null` means "there is no store to
   *  load from" — the browser preview. Rendering the same thing for both would
   *  make a permanently-loading pane indistinguishable from a working one. */
  readonly body?: MessageBody | null;
  readonly imip?: ImipInvite | null;
  readonly onAllowRemote?: (address: string, displayName: string | null) => void;
  readonly onRespondImip?: (
    messageId: number,
    partstat: "ACCEPTED" | "TENTATIVE" | "DECLINED",
  ) => void;
  readonly onArchive?: () => void;
  readonly onDelete?: () => void;
  readonly onMarkRead?: () => void;
  readonly onToggleFlag?: () => void;
  readonly onSaveAttachment?: (messageId: number, partId: number) => void;
  readonly onOpenAttachment?: (messageId: number, partId: number) => void;
  readonly onReply?: () => void;
  readonly onReplyAll?: () => void;
  readonly onForward?: () => void;
  readonly onExportEml?: (messageId: number) => Promise<string>;
}

function formatSize(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}

const BULK = [
  { icon: "archive", label: "Archive", key: "archive" },
  { icon: "trash", label: "Delete", key: "delete" },
  { icon: "envelope", label: "Mark as Read", key: "read" },
  { icon: "flag", label: "Flag", key: "flag" },
] as const;

export function ReadingPane({
  messages, selection, showAddresses, headerOpen: open, onToggleHeader,
  body, imip, onAllowRemote, onRespondImip, onArchive, onDelete, onMarkRead, onToggleFlag,
  onSaveAttachment, onOpenAttachment, onReply, onReplyAll, onForward, onExportEml,
}: Props) {
  const [zoom, setZoom] = useState<number>(() => getReaderZoomPref());
  const [exportNote, setExportNote] = useState<string>("");
  const frameRef = useRef<HTMLIFrameElement | null>(null);
  const stepZoom = (delta: number) => {
    setZoom((z) => {
      const next = Math.max(85, Math.min(150, z + delta));
      setReaderZoomPref(next);
      return next;
    });
  };
  // §6: collapsed by default, because it keeps the body above the fold.

  // §5: more than one selected REPLACES the pane. Showing one message's body
  // while several are selected invites acting on the wrong one.
  if (selection.size > 1) {
    return (
      <div className="reading">
        <div className="bulk">
          <div className="bulk-count">{selection.size} messages selected</div>
          <div className="bulk-actions">
            {BULK.map((b) => {
              const run =
                b.key === "archive"
                  ? onArchive
                  : b.key === "delete"
                    ? onDelete
                    : b.key === "read"
                      ? onMarkRead
                      : onToggleFlag;
              return (
                <div
                  key={b.label}
                  className="bulk-btn"
                  role="button"
                  tabIndex={0}
                  onClick={() => run?.()}
                  onKeyDown={(e) => {
                    if (e.key === "Enter" || e.key === " ") {
                      e.preventDefault();
                      run?.();
                    }
                  }}
                >
                  <Icon name={b.icon} size={15} />
                  <span>{b.label}</span>
                </div>
              );
            })}
          </div>
        </div>
      </div>
    );
  }

  const id = [...selection][0];
  const m = id === undefined ? undefined : messages.find((x) => x.id === id);
  if (!m) {
    return (
      <div className="reading">
        <div className="bulk">
          <div className="bulk-count">No message selected</div>
        </div>
      </div>
    );
  }

  const row = (label: string, value: string) =>
    value ? (
      <div className="drow" key={label}>
        <span className="dlabel">{label}</span>
        <span className="dval">{value}</span>
      </div>
    ) : null;

  return (
    <div className="reading">
      <h1>{m.subject}</h1>
      <div className="hdr">
        <div className="avatar">{m.initials}</div>
        <div className="hdr-main">
          <div className="who">{partyLabel(m.from, showAddresses)}</div>
          <div className="to">
            To: {m.to.map((t) => partyLabel(t, showAddresses)).join(", ")}
          </div>
        </div>
        <div className="date">{m.date}</div>
        <span
          className={`chev hdr-chev${open ? " open" : ""}`}
          role="button"
          tabIndex={0}
          aria-expanded={open}
          aria-label={open ? "Hide details" : "Show details"}
          onClick={onToggleHeader}
        >
          <Icon name="chevron" size={11} />
        </span>
      </div>

      {open && (
        <div className="hdr-detail">
          {/* Absent fields are omitted rather than shown empty: a blank "Cc:"
              is noise pretending to be information. */}
          {row("To", m.to.map((t) => partyLabel(t, showAddresses)).join(", "))}
          {row("Cc", (m.cc ?? []).map((t) => partyLabel(t, showAddresses)).join(", "))}
          {row("Date", m.date)}
          {row("Security", m.security ?? "")}
        </div>
      )}

      {(onReply || onReplyAll || onForward || onExportEml || body) && (
        <div className="rp-actions" role="toolbar" aria-label="Message actions">
          {onReply && (
            <button type="button" className="rp-act-btn" onClick={onReply}>
              <Icon name="reply" size={12} /> Reply
            </button>
          )}
          {onReplyAll && (
            <button type="button" className="rp-act-btn" onClick={onReplyAll}>
              Reply All
            </button>
          )}
          {onForward && (
            <button type="button" className="rp-act-btn" onClick={onForward}>
              <Icon name="forward" size={12} /> Forward
            </button>
          )}
          <span className="rp-act-spacer" />
          <button
            type="button"
            className="rp-act-btn"
            aria-label="Zoom out"
            onClick={() => stepZoom(-10)}
          >
            A−
          </button>
          <span className="rp-zoom-lbl">{zoom}%</span>
          <button
            type="button"
            className="rp-act-btn"
            aria-label="Zoom in"
            onClick={() => stepZoom(10)}
          >
            A+
          </button>
          <button
            type="button"
            className="rp-act-btn"
            onClick={() => {
              try {
                frameRef.current?.contentWindow?.print();
              } catch {
                window.print();
              }
            }}
          >
            Print
          </button>
          {onExportEml && body && (
            <button
              type="button"
              className="rp-act-btn"
              onClick={() => {
                setExportNote("");
                void onExportEml(Number(body.messageId))
                  .then((p) => setExportNote(`Saved ${p.split("/").pop() ?? p}`))
                  .catch((e) => setExportNote(String(e)));
              }}
            >
              Export .eml
            </button>
          )}
          {exportNote && <span className="rp-export-note">{exportNote}</span>}
        </div>
      )}

      {imip && (
        <div className="imip-card" role="region" aria-label="Calendar invitation">
          <div className="imip-head">
            <Icon name="calendar" size={14} />
            <strong>{imip.summary}</strong>
            <span className="imip-method">{imip.method}</span>
          </div>
          <div className="imip-meta">
            <span>
              {new Date(Number(imip.startUtc) * 1000).toLocaleString([], {
                dateStyle: "medium",
                timeStyle: imip.isAllDay ? undefined : "short",
              })}
            </span>
            {imip.location && <span> · {imip.location}</span>}
            {imip.organizerAddr && (
              <span> · Organizer: {imip.organizerName || imip.organizerAddr}</span>
            )}
          </div>
          {!imip.organizerAligned && imip.alignmentWarning && (
            <div className="imip-warn" role="alert">
              Warning: {imip.alignmentWarning}
            </div>
          )}
          {imip.updateDiff && <div className="imip-diff">{imip.updateDiff}</div>}
          {(imip.method === "REQUEST" || imip.method === "PUBLISH") && (
            <div className="imip-actions">
              {(
                [
                  ["ACCEPTED", "Accept"],
                  ["TENTATIVE", "Maybe"],
                  ["DECLINED", "Decline"],
                ] as const
              ).map(([status, label]) => (
                <button
                  key={status}
                  type="button"
                  className={`btn${imip.currentPartstat === status ? " primary" : ""}`}
                  onClick={() => onRespondImip?.(Number(imip.messageId), status)}
                >
                  {label}
                </button>
              ))}
            </div>
          )}
        </div>
      )}

      {/* 10 §4 layer 3 — THE ISOLATED FRAME.
        *
        * ⚠⚠ `src`, never `srcDoc`. `srcDoc` would mean this document holds the
        * message markup as a string and hands it to the frame, which puts
        * attacker-chosen bytes through the application's own origin — the
        * origin that has `__TAURI__` on its window. With `src` the bytes go
        * from the core to the webview over a scheme this document cannot read.
        *
        * ⚠⚠ `sandbox="allow-same-origin"` and NOTHING ELSE, per 10 §4. Every
        * token absent from that string is a capability withheld:
        *   no allow-scripts        — nothing in a message runs
        *   no allow-forms          — nothing in a message submits
        *   no allow-popups         — nothing in a message opens a window
        *   no allow-top-navigation — a message cannot navigate the app away
        * Adding one of these is a security change. It will not look like one
        * in a diff, which is why they are listed here rather than implied by
        * the single token that IS present.
        *
        * ⚠ `key` is the message id, so React REPLACES the frame rather than
        * reusing it across a selection change. A reused frame keeps the
        * previous document alive until the new one loads, and the handler
        * would be answering for a message that is no longer displayed. */}
      {body?.error ? (
        <div className="body body-error">{body.error}</div>
      ) : body ? (
        <>
          {body.remoteImages > 0 && (
            <div className="blocked" role="status">
              <Icon name="envelope" size={14} />
              <span className="blocked-n">
                {/* ⚠⚠ THE NOTICE STAYS UP AFTER CONSENT, and only its wording
                  * changes. It used to disappear — the core zeroed the count
                  * when the sender was allowlisted — so clicking "Always load
                  * from <sender>" removed the warning while `serve_remote`
                  * still resolved to nothing. The button looked like it had
                  * worked and no image ever appeared.
                  *
                  * ⚠ Pluralised in both branches. "1 remote images" is the
                  * kind of detail that reads as carelessness everywhere else
                  * in the app. */}
                {body.remoteAllowed
                  ? body.remoteImages === 1
                    ? "Loaded 1 remote image (sender allowed)"
                    : `Loaded ${body.remoteImages} remote images (sender allowed)`
                  : body.remoteImages === 1
                    ? "Blocked 1 remote image"
                    : `Blocked ${body.remoteImages} remote images`}
              </span>
              {/* ⚠ No "Load once" button. 10 §4 gives Load and "Always load
                * from <sender>"; a one-shot load needs the same fetch path
                * that does not exist yet, so offering it would be a control
                * that silently does nothing. Only the durable decision is
                * offered, and it is honest about what it records. */}
              {/* ⚠ No button once consent is recorded. Offering it again
                * would invite the user to re-grant something already granted
                * in the hope of a different outcome. */}
              {!body.remoteAllowed && body.senderAddr && (
                <button
                  type="button"
                  className="blocked-btn"
                  onClick={() =>
                    onAllowRemote?.(body.senderAddr!, body.senderDisplay || null)
                  }
                >
                  {/* Shows the name, stores the address. */}
                  Always load from {body.senderDisplay || body.senderAddr}
                </button>
              )}
            </div>
          )}
          <iframe
            ref={frameRef}
            key={`${body.messageId}:${body.frameUrl}`}
            className="body-frame"
            title="Message body"
            src={body.frameUrl}
            style={zoom !== 100 ? { zoom: `${String(zoom)}%` } : undefined}
            sandbox="allow-same-origin"
            referrerPolicy="no-referrer"
          />
        </>
      ) : body === null ? (
        <div className="body body-error">
          No store to read this message from.
        </div>
      ) : (
        <div className="body body-loading">Loading…</div>
      )}

      {body?.attachments && body.attachments.length > 0 ? (
        <div className="chips">
          {body.attachments.map((a) => {
            const msgId = Number(body.messageId);
            const pId = Number(a.partId);
            const act = () => {
              if (!a.downloaded) return;
              if (onSaveAttachment) onSaveAttachment(msgId, pId);
              else onOpenAttachment?.(msgId, pId);
            };
            return (
              <div
                key={String(a.partId)}
                className="chip"
                role="button"
                tabIndex={0}
                title={
                  a.downloaded
                    ? "Save attachment to Downloads"
                    : "Attachment not downloaded yet"
                }
                onClick={act}
                onKeyDown={(e) => {
                  if (e.key === "Enter" || e.key === " ") {
                    e.preventDefault();
                    act();
                  }
                }}
              >
                <Icon name="paperclip" size={13} />
                <span className="chip-n">{a.filename}</span>
                <span className="chip-s">
                  {a.downloaded
                    ? formatSize(Number(a.sizeBytes))
                    : `${formatSize(Number(a.sizeBytes))} · not downloaded`}
                </span>
                {a.downloaded && onOpenAttachment && (
                  <button
                    type="button"
                    className="chip-act"
                    onClick={(e) => {
                      e.stopPropagation();
                      onOpenAttachment(msgId, pId);
                    }}
                  >
                    Open
                  </button>
                )}
              </div>
            );
          })}
        </div>
      ) : m.files?.length ? (
        <div className="chips">
          {m.files.map((f) => (
            <div key={f.name} className="chip" role="button" tabIndex={0}>
              <Icon name="paperclip" size={13} />
              <span className="chip-n">{f.name}</span>
              <span className="chip-s">{f.size}</span>
            </div>
          ))}
        </div>
      ) : null}
    </div>
  );
}
