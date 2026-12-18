import { getActiveLocale, resolveLang } from "../i18n";

/**
 * §5's date rule has four tiers, and each boundary is a real decision:
 *   today         -> "2:14 PM"     (time, because today is about when)
 *   within 7 days -> "Mon"         (weekday, because the name is the fact)
 *   this year     -> "3 Mar"
 *   older         -> "3 Mar 2024"  (the year only earns its space here)
 *
 * `now` is injected so the boundaries are testable on any day rather than only
 * on the day someone happens to look.
 */
export function formatListDate(ts: number, now: number): string {
  const pref = getActiveLocale();
  const localeArg = pref === "system" ? undefined : resolveLang(pref);
  const d = new Date(ts);
  const n = new Date(now);
  const midnight = new Date(n.getFullYear(), n.getMonth(), n.getDate()).getTime();

  if (d.getTime() >= midnight) {
    return d.toLocaleTimeString(localeArg, { hour: "numeric", minute: "2-digit" });
  }
  if (d.getTime() >= midnight - 6 * 864e5) {
    return d.toLocaleDateString(localeArg, { weekday: "short" });
  }
  const sameYear = d.getFullYear() === n.getFullYear();
  return d.toLocaleDateString(
    localeArg,
    sameYear
      ? { day: "numeric", month: "short" }
      : { day: "numeric", month: "short", year: "numeric" },
  );
}

/**
 * "Alex Rivera (ar@me.com)" when addresses are shown (§6).
 *
 * The address is omitted when it merely repeats the display name, so a sender
 * called `billing@example.com` does not render as
 * `billing@example.com (billing@example.com)`.
 *
 * No escaping here, unlike the spike: React escapes by construction, which is
 * exactly the class of bug the hand-rolled version had to guard against.
 */
export function partyLabel(p: { name: string; addr: string }, showAddress: boolean): string {
  if (!showAddress || !p.addr || p.addr === p.name) return p.name;
  return `${p.name} (${p.addr})`;
}
