import type { AccountStatus } from "../ipc/AccountStatus";

/**
 * 03 §223's account error detail — *"Clicking the error dot opens the account's
 * error detail, **not settings**."*
 *
 * ⚠⚠ The spec's emphasis is the design. Sending someone to a settings screen
 * when their mail has stopped makes them hunt for the problem among controls
 * that are all working; this says what is wrong and offers the one action that
 * fixes it.
 *
 * ⚠ 10 §2.3 requires the mark to come "with a re-consent affordance". This is
 * that affordance, and until it existed the only way out of `Auth::Expired`
 * was to edit `store.db` by hand.
 */
export interface AccountErrorProps {
  readonly account: AccountStatus;
  readonly onClose: () => void;
  /** ⚠ Absent while a re-consent is in flight, so the button cannot be
   *  pressed twice — a second authorization would race the first and, on a
   *  provider that rotates refresh tokens, invalidate it. */
  readonly onReconsent?: (id: bigint) => void;
  readonly busy?: boolean;
  /** What the last attempt said, when one has been made. */
  readonly result?: string;
}

/**
 * ⚠ Epoch seconds to something a person can read. `since` is when the account
 * was FIRST marked, so "yesterday" and "three weeks ago" are different
 * situations and a bare flag could not tell them apart.
 */
function when(since: bigint | null): string | null {
  if (since === null) return null;
  const d = new Date(Number(since) * 1000);
  if (Number.isNaN(d.getTime())) return null;
  return d.toLocaleString();
}

/**
 * ⚠⚠ The provider's code is shown, not translated away. `invalid_grant` is the
 * difference between "you revoked this" and "we are misconfigured", and a
 * friendly sentence that hid it would make the two indistinguishable in a bug
 * report. The plain-English line is added ABOVE it, not instead of it.
 */
export function AccountError(p: AccountErrorProps) {
  const a = p.account;
  const since = when(a.since);
  return (
    <div className="acct-error" role="dialog" aria-label={`${a.displayName}: sync error`}>
      <div className="acct-error-head">
        <span className="status-error" aria-hidden="true" />
        <strong>{a.displayName}</strong>
        <button type="button" className="acct-error-close" aria-label="Close" onClick={p.onClose}>
          ×
        </button>
      </div>

      <p className="acct-error-msg">
        {a.needsReconsent
          ? `${a.email} needs you to sign in again before it can sync.`
          : `${a.email} reported a problem.`}
      </p>

      {since && (
        <p className="acct-error-since">
          Stopped syncing {since}.
        </p>
      )}

      {a.detail && (
        <p className="acct-error-detail">
          Reported by the provider: <code>{a.detail}</code>
        </p>
      )}

      {a.needsReconsent && p.onReconsent && (
        <button
          type="button"
          className="acct-error-action"
          data-reconsent={String(a.id)}
          disabled={p.busy}
          onClick={() => p.onReconsent?.(a.id)}
        >
          {p.busy ? "Waiting for your browser…" : "Sign in again"}
        </button>
      )}

      {/* ⚠ The outcome is shown here rather than in a toast: the user is
          already looking at this panel, and a message that appears somewhere
          else is one they can miss while reading the reason it appeared. */}
      {p.result && <p className="acct-error-result">{p.result}</p>}
    </div>
  );
}
