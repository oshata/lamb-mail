/** 04 §6.2's fields, and the reason this is not two of them.
 *
 * ⚠⚠ It WAS `"from" | "subject"` — the two the M0 spike absorbed while typing.
 * 03 §9 point 3 turns any selected suggestion into a token pill, and the
 * suggestions come from the grammar, so a narrower union here would make a
 * `to:` or `mailbox:` suggestion unrepresentable in the very type it has to
 * become.
 * ⚠ Kept in step with `lm_search::Field` by `everySuggestedFieldIsRepresentable`
 * in the self-test — TypeScript cannot see a Rust enum, so the agreement is
 * asserted rather than derived. */
export type Field =
  | "from"
  | "to"
  | "cc"
  | "subject"
  | "body"
  | "mailbox"
  | "account"
  | "has"
  | "is"
  /** `filename:report` — 03 §9's Attachments group, added 2026-08-26.
   *  ⚠ Kept in step with `lm_search::Field` by
   *  `everySuggestedFieldIsRepresentable` in the self-test: TypeScript cannot
   *  see a Rust enum, so the agreement is asserted rather than derived. */
  | "filename"
  | "date"
  | "before"
  | "after"
  | "larger"
  | "smaller";

export const FIELDS: readonly Field[] = [
  "from", "to", "cc", "subject", "body", "mailbox", "account",
  "has", "is", "date", "before", "after", "larger", "smaller", "filename",
];

export interface Token {
  readonly field: Field;
  readonly value: string;
}

export interface Query {
  readonly tokens: readonly Token[];
  readonly text: string;
}

export const EMPTY_QUERY: Query = { tokens: [], text: "" };

/** ⚠ Built from `FIELDS` rather than spelled out, so a field added to the
 *  grammar cannot be absorbed by the suggestions and ignored while typing —
 *  which would make the same text behave differently depending on how it got
 *  into the field. */
const TOKEN_RE = new RegExp(`^\\s*(${FIELDS.join("|")})\\s*:\\s*(\\S+)\\s+`, "i");

/**
 * §9 point 3: a recognised `field:value` becomes a token as soon as the user
 * types the following space, so the conversion is visible while typing rather
 * than on submit.
 */
export function absorbToken(q: Query, raw: string): { query: Query; rest: string } {
  const m = TOKEN_RE.exec(raw);
  if (!m) return { query: { ...q, text: raw }, rest: raw };
  const token: Token = { field: m[1]!.toLowerCase() as Token["field"], value: m[2]! };
  const rest = raw.slice(m[0].length);
  return { query: { tokens: [...q.tokens, token], text: rest }, rest };
}

/** 03 §9 point 1's scope chips.
 *
 * ⚠ A scope is NOT a token pill. Pills are what the user typed and are removed
 * individually with ⌫; the scope is a mode with exactly one value, and one of
 * the three is always active. Rendering it as a pill would invite removing it
 * and leave the field in a state the spec does not have. */
export type Scope = "all" | "mailbox" | "account";

/** What a scope contributes to the query the backend parses.
 *
 * ⚠⚠ Emitted as a `field:value` TERM rather than a separate argument, so the
 * scope goes through exactly the same compiler path as a typed `mailbox:` — one
 * code path, one set of perturbation rows. A second mechanism would be a second
 * thing to keep correct.
 * ⚠ Quoted when it contains a space, for the reason `toQueryString` gives:
 * mailbox and account names routinely do. */
export function scopeTerm(scope: Scope, ctx: { mailbox?: string; account?: string }): string {
  const q = (f: string, v: string) => (/\s/.test(v) ? `${f}:"${v}"` : `${f}:${v}`);
  if (scope === "mailbox" && ctx.mailbox) return q("mailbox", ctx.mailbox);
  if (scope === "account" && ctx.account) return q("account", ctx.account);
  // ⚠ "all" contributes nothing, and an unresolvable context also contributes
  // nothing rather than an empty `mailbox:` — which the parser drops anyway,
  // but which would read as a scope that silently did not apply.
  return "";
}

/** Render a Query as the string 04 §6.2's parser reads.
 *
 * ⚠ A value containing a space is quoted, because the grammar splits on
 * whitespace: `subject:quarterly figures` is two terms, `subject:"quarterly
 * figures"` is one. The pill shows a single value, so emitting two terms would
 * silently search for something other than what is on screen.
 */
export function toQueryString(q: Query): string {
  const parts = q.tokens.map((t) =>
    /\s/.test(t.value) ? `${t.field}:"${t.value}"` : `${t.field}:${t.value}`,
  );
  const text = q.text.trim();
  if (text) parts.push(text);
  return parts.join(" ");
}

export function isEmpty(q: Query): boolean {
  return q.tokens.length === 0 && q.text.trim() === "";
}

/** Names the situation an empty state is describing (§5). */
export function describe(q: Query): string {
  const parts = q.tokens.map((t) => `${t.field}: ${t.value}`);
  if (q.text.trim()) parts.push(`“${q.text.trim()}”`);
  return parts.join(" + ") || "the current search";
}

export function matches(
  m: { from: { name: string; addr: string }; subject: string; preview: string },
  q: Query,
): boolean {
  for (const t of q.tokens) {
    const v = t.value.toLowerCase();
    if (t.field === "from") {
      if (!`${m.from.name} ${m.from.addr}`.toLowerCase().includes(v)) return false;
      continue;
    }
    if (t.field === "subject") {
      if (!m.subject.toLowerCase().includes(v)) return false;
      continue;
    }
    // ⚠⚠ A FIELD THIS PATH CANNOT EVALUATE MATCHES NOTHING, NEVER EVERYTHING.
    // Before the token type widened there were only two fields and every one
    // was handled; now a `mailbox:` or `date:` token can reach here, and
    // falling through would silently IGNORE it — showing mail the user filtered
    // out and calling it a match. `lm-search` takes the same position on an
    // unknown `is:` value, for the same reason: widening past what was asked is
    // the direction that leaks mail into a view nobody requested.
    // ⚠ This is the FIXTURE path only. The store path compiles every field.
    return false;
  }
  const text = q.text.trim().toLowerCase();
  if (!text) return true;
  return [m.from.name, m.from.addr, m.subject, m.preview].join(" ").toLowerCase().includes(text);
}
