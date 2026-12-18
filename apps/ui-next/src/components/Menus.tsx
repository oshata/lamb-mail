import { useEffect, useRef, useState, type ReactNode } from "react";
import type { Menu, MenuItem } from "../lib/menus";

interface Props {
  readonly menus: readonly Menu[];
  /** Window controls live inside the bar (03 §3.1), so the bar renders them. */
  readonly trailing?: ReactNode;
}

/**
 * 03 §3.2's in-window menu bar.
 *
 * The behaviour that makes a menu bar feel native is the *switch*: once one
 * menu is open, moving the pointer across the titles opens each in turn
 * without a second click. Missing that is the difference between a menu bar
 * and nine buttons that each happen to show a popup.
 *
 * Everything here is keyboard-operable. An earlier round of this UI shipped 15
 * `role="button"` elements with no key handler at all — including the window
 * controls, which meant the app had been made closable by mouse only. Menus
 * are a primary navigation surface and 03 §15 makes them an accessibility
 * surface too, so arrow keys move between and within menus, Enter and Space
 * activate, and Escape closes and returns focus to the title.
 */
export function Menus({ menus, trailing }: Props) {
  const [open, setOpen] = useState<number | null>(null);
  const barRef = useRef<HTMLElement | null>(null);

  // A menu that survives a click on the message list is a menu that eats the
  // next click. `pointerdown` rather than `click` so it closes before the
  // underlying control reacts, and capture so a stopPropagation elsewhere in
  // the tree cannot strand it open.
  useEffect(() => {
    if (open === null) return;
    const onDown = (e: PointerEvent) => {
      if (!barRef.current?.contains(e.target as Node)) setOpen(null);
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        setOpen(null);
        (barRef.current?.querySelectorAll<HTMLElement>(".title")[open])?.focus();
      }
    };
    document.addEventListener("pointerdown", onDown, true);
    document.addEventListener("keydown", onKey);
    return () => {
      document.removeEventListener("pointerdown", onDown, true);
      document.removeEventListener("keydown", onKey);
    };
  }, [open]);

  const focusItem = (menu: number, index: number) => {
    const items = barRef.current?.querySelectorAll<HTMLElement>(
      `.menu[data-index="${menu}"] .mi:not([aria-disabled="true"])`,
    );
    if (!items?.length) return;
    const i = (index + items.length) % items.length;
    items[i]?.focus();
  };

  const step = (from: number, delta: number) => {
    const next = (from + delta + menus.length) % menus.length;
    setOpen(next);
    barRef.current?.querySelectorAll<HTMLElement>(".title")[next]?.focus();
  };

  return (
    <nav className="menubar" data-tauri-drag-region ref={barRef} role="menubar">
      {menus.map((m, i) => (
        <div key={m.title} className={`menu${open === i ? " open" : ""}`} data-index={i}>
          <div
            className="title"
            role="menuitem"
            tabIndex={0}
            aria-haspopup="menu"
            aria-expanded={open === i}
            style={i === 0 ? { fontWeight: 600 } : undefined}
            onClick={() => setOpen(open === i ? null : i)}
            // The switch-on-hover behaviour, and only while a menu is already
            // open — hovering the bar with everything closed must not open
            // anything, or the bar becomes a tripwire across the top of the app.
            onPointerEnter={() => open !== null && open !== i && setOpen(i)}
            onKeyDown={(e) => {
              if (e.key === "Enter" || e.key === " ") {
                e.preventDefault();
                setOpen(open === i ? null : i);
              } else if (e.key === "ArrowDown") {
                e.preventDefault();
                setOpen(i);
                requestAnimationFrame(() => focusItem(i, 0));
              } else if (e.key === "ArrowRight") {
                e.preventDefault();
                step(i, 1);
              } else if (e.key === "ArrowLeft") {
                e.preventDefault();
                step(i, -1);
              }
            }}
          >
            {m.title}
          </div>

          {open === i && (
            <div className="dropdown" role="menu" aria-label={m.title}>
              {m.items.map((item, j) => (
                <Row
                  key={j}
                  item={item}
                  onRun={() => setOpen(null)}
                  onNav={(delta) => focusItem(i, indexOfEnabled(m.items, j) + delta)}
                />
              ))}
            </div>
          )}
        </div>
      ))}
      {trailing}
    </nav>
  );
}

/** Position among the *focusable* rows, since separators and disabled rows are skipped. */
function indexOfEnabled(items: readonly MenuItem[], upto: number): number {
  let n = 0;
  for (let k = 0; k < upto; k++) {
    const it = items[k]!;
    if (it.kind === "item" && !it.unavailable) n++;
  }
  return n;
}

function Row({
  item,
  onRun,
  onNav,
}: {
  item: MenuItem;
  onRun: () => void;
  onNav: (delta: number) => void;
}) {
  if (item.kind === "separator") return <div className="msep" role="separator" />;

  const disabled = item.unavailable !== undefined;
  const activate = () => {
    if (disabled) return;
    item.run?.();
    onRun();
  };

  return (
    <div
      className={`mi${disabled ? " off" : ""}${item.checked ? " on" : ""}`}
      role={item.checked === undefined ? "menuitem" : "menuitemcheckbox"}
      {...(item.checked === undefined ? {} : { "aria-checked": item.checked })}
      aria-disabled={disabled}
      tabIndex={disabled ? -1 : 0}
      // The reason is attached rather than implied. A greyed row with no
      // explanation reads as a bug; one that says why reads as a roadmap.
      title={item.unavailable}
      onClick={activate}
      onKeyDown={(e) => {
        if (e.key === "Enter" || e.key === " ") {
          e.preventDefault();
          activate();
        } else if (e.key === "ArrowDown") {
          e.preventDefault();
          onNav(1);
        } else if (e.key === "ArrowUp") {
          e.preventDefault();
          onNav(-1);
        }
      }}
    >
      <span className="mcheck" aria-hidden="true">
        {item.checked ? "✓" : ""}
      </span>
      <span className="mlabel">{item.label}</span>
      {item.accel && <span className="maccel">{item.accel}</span>}
    </div>
  );
}
