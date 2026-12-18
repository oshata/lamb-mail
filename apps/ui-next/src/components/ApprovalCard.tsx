import type { PendingApprovalDto } from "../ipc/PendingApprovalDto";

interface Props {
  readonly card: PendingApprovalDto;
  readonly busy: boolean;
  readonly onDecide: (approvalId: string, decision: "deny" | "approve" | "always_allow") => void;
}

/**
 * 09 §4.1 explicit approval card: shows full raw tool arguments (never summarised),
 * irreversibility state, taint state, and `[ Deny ]` / `[ Approve ]` / `[ Always allow ]`.
 */
export function ApprovalCard({ card, busy, onDecide }: Props) {
  let formattedArgs = card.argumentsJson;
  try {
    formattedArgs = JSON.stringify(JSON.parse(card.argumentsJson), null, 2);
  } catch {
    // Keep raw JSON string on parse fallback
  }
  const expiresLabel = new Date(Number(card.expiresAt) * 1000).toLocaleTimeString([], {
    hour: "2-digit",
    minute: "2-digit",
  });

  return (
    <div className="approval-card" role="region" aria-label={`Approval needed: ${card.toolName}`}>
      <div className="approval-hdr">
        <strong>Approval needed — {card.automationName}</strong>
        <span className="asst-badge">Expires {expiresLabel}</span>
      </div>
      <div className="asst-sub">
        <strong>Tool:</strong> <code>{card.toolName}</code> ({card.serverName})
      </div>
      <pre className="approval-pre">{formattedArgs}</pre>
      {card.irreversible && (
        <div className="approval-warn">This action cannot be undone.</div>
      )}
      {card.tainted && (
        <div className="approval-warn">
          Derived from message content — review carefully.
        </div>
      )}
      <div className="approval-actions">
        <button
          type="button"
          className="btn"
          disabled={busy}
          onClick={() => onDecide(card.id, "deny")}
        >
          Deny
        </button>
        <button
          type="button"
          className="btn primary"
          disabled={busy}
          onClick={() => onDecide(card.id, "approve")}
        >
          Approve
        </button>
        {card.toolName !== "mail_send" && (
          <button
            type="button"
            className="btn"
            disabled={busy}
            onClick={() => onDecide(card.id, "always_allow")}
          >
            Always allow {card.toolName}
          </button>
        )}
      </div>
    </div>
  );
}
