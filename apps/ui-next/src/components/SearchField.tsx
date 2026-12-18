import { useEffect, useRef, useState } from "react";
import { Icon } from "./Icon";
import { absorbToken, type Field, type Query, type Scope } from "../lib/query";
import type { SearchSuggestionGroup } from "../ipc/SearchSuggestionGroup";

interface Props {
  readonly query: Query;
  readonly onChange: (q: Query) => void;
  /** 03 §9 point 1's scope. Absent on the fixture path, where there are no real
   *  mailboxes for a scope to mean anything against — which is why §9 lists the
   *  chips as "not built, and deliberately not half-built". */
  readonly scope?: Scope;
  readonly onScope?: (s: Scope) => void;
  /** 03 §9 point 2's grouped suggestions.
   *
   * ⚠ Injected rather than called directly, so this component has no opinion
   * about where suggestions come from — the fixture path passes nothing and
   * renders no list, which is the same reason `scope` is optional. */
  readonly suggest?: (prefix: string) => Promise<SearchSuggestionGroup[]>;
}

const SCOPES: readonly { id: Scope; label: string }[] = [
  { id: "all", label: "All Mailboxes" },
  { id: "mailbox", label: "Current Mailbox" },
  { id: "account", label: "Current Account" },
];

export function SearchField({ query, onChange, scope, onScope, suggest }: Props) {
  const [raw, setRaw] = useState("");
  const [groups, setGroups] = useState<readonly SearchSuggestionGroup[]>([]);
  // ⚠ A FLAT index over the grouped list. §9 groups for reading; the keyboard
  // moves through one sequence, because a user pressing ↓ is walking the list
  // they can see, not descending a tree.
  const [active, setActive] = useState(0);
  // ⚠⚠ Guards against an out-of-order response overwriting a newer one. Typing
  // is faster than a round trip, so without this the list can settle on the
  // answer to a prefix the user has already moved past — visible only as
  // suggestions that do not match what is in the field.
  const seq = useRef(0);
  // §9 point 1: the chips appear ON FOCUS, not permanently — the field is a
  // search box first and a scope control only while it is being used.
  const [focused, setFocused] = useState(false);

  useEffect(() => {
    if (!suggest) return;
    const mine = ++seq.current;
    let live = true;
    void suggest(raw).then((g) => {
      if (!live || mine !== seq.current) return;
      setGroups(g);
      setActive(0);
    });
    return () => {
      live = false;
    };
  }, [raw, suggest]);

  const flat = groups.flatMap((g) => g.items);
  // ⚠ The list is only offered while the field has focus, for the reason the
  // scope chips are: it is a search box first.
  const open = focused && flat.length > 0;

  function choose(i: number) {
    const s = flat[i];
    if (!s) return;
    // §9 point 3: a selected suggestion becomes a token pill.
    onChange({ ...query, tokens: [...query.tokens, { field: s.field as Field, value: s.value }] });
    setRaw("");
    setGroups([]);
  }

  return (
    <div className="search" id="search">
      <Icon name="search" size={13} />
      {scope && onScope && focused && (
        <span id="search-scopes" role="radiogroup" aria-label="Search scope">
          {SCOPES.map((sc) => (
            <span
              key={sc.id}
              className={`scope${scope === sc.id ? " on" : ""}`}
              role="radio"
              aria-checked={scope === sc.id}
              tabIndex={0}
              data-scope={sc.id}
              // ⚠ `onMouseDown`, not `onClick`: a click blurs the input first,
              // which hides the chips before the handler runs and makes them
              // unclickable. The bug is invisible in a DOM check — the chip is
              // present and correct right up until a human tries to press it.
              onMouseDown={(e) => {
                e.preventDefault();
                onScope(sc.id);
              }}
              onKeyDown={(e) => {
                if (e.key === "Enter" || e.key === " ") {
                  e.preventDefault();
                  onScope(sc.id);
                }
              }}
            >
              {sc.label}
            </span>
          ))}
        </span>
      )}
      <span id="search-pills">
        {query.tokens.map((t, i) => (
          <span className="pill" key={`${t.field}:${t.value}:${i}`}>
            <span className="pill-f">{t.field}:</span> {t.value}
            <span
              className="pill-x"
              role="button"
              tabIndex={0}
              aria-label={`Remove ${t.field}: ${t.value}`}
              onClick={() =>
                onChange({ ...query, tokens: query.tokens.filter((_, n) => n !== i) })
              }
            >
              <Icon name="close" size={9} />
            </span>
          </span>
        ))}
      </span>
      <input
        id="search-input"
        type="search"
        aria-label="Search mail"
        placeholder="Search"
        value={raw}
        onFocus={() => setFocused(true)}
        onBlur={() => setFocused(false)}
        onChange={(e) => {
          const next = absorbToken(query, e.target.value);
          setRaw(next.rest);
          onChange(next.query);
        }}
        role="combobox"
        aria-expanded={open}
        aria-controls="search-suggestions"
        aria-activedescendant={open ? `sugg-${active}` : undefined}
        onKeyDown={(e) => {
          if (open && (e.key === "ArrowDown" || e.key === "ArrowUp")) {
            e.preventDefault();
            // ⚠ Wraps. A list short enough to see all of makes wrapping the
            // obvious behaviour, and stopping at the end reads as a stuck key.
            const n = flat.length;
            setActive((a) => (e.key === "ArrowDown" ? (a + 1) % n : (a - 1 + n) % n));
            return;
          }
          if (open && e.key === "Enter") {
            e.preventDefault();
            choose(active);
            return;
          }
          // Backspace at the start removes the last pill — the behaviour every
          // token field has, and the only one that feels right.
          if (e.key === "Backspace" && raw === "" && query.tokens.length) {
            onChange({ ...query, tokens: query.tokens.slice(0, -1) });
          } else if (e.key === "Escape") {
            // ⚠ Escape closes the LIST first and clears the query only when
            // there is no list. Clearing everything while a suggestion list is
            // open throws away work the user was in the middle of choosing.
            if (open) {
              setGroups([]);
              return;
            }
            setRaw("");
            onChange({ tokens: [], text: "" });
          }
        }}
      />
      {open && (
        <div id="search-suggestions" role="listbox" aria-label="Search suggestions">
          {groups.map((g) => {
            const before = groups
              .slice(0, groups.indexOf(g))
              .reduce((n, x) => n + x.items.length, 0);
            return (
              <div className="sugg-group" key={g.kind}>
                {/* ⚠ `aria-hidden`: the heading is structure for the eye. A
                    screen reader walking the listbox must hear options, and a
                    non-option child of a listbox is a role violation. */}
                <div className="sugg-kind" aria-hidden="true">
                  {g.kind}
                </div>
                {g.items.map((s, j) => {
                  const i = before + j;
                  return (
                    <div
                      key={`${s.field}:${s.value}`}
                      id={`sugg-${i}`}
                      role="option"
                      aria-selected={i === active}
                      className={`sugg${i === active ? " on" : ""}`}
                      // ⚠ `onMouseDown`, not `onClick` — the same trap the
                      // scope chips hit: a click blurs the input first, which
                      // closes the list before the handler runs.
                      onMouseDown={(e) => {
                        e.preventDefault();
                        choose(i);
                      }}
                      onMouseEnter={() => setActive(i)}
                    >
                      <span className="sugg-f">{s.field}:</span>
                      <span className="sugg-l">{s.label}</span>
                      {s.detail && <span className="sugg-d">{s.detail}</span>}
                    </div>
                  );
                })}
              </div>
            );
          })}
        </div>
      )}
    </div>
  );
}
