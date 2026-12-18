/**
 * Text ordering for list columns — ICU collation, following the user's locale.
 *
 * This is NFR-8 ("ICU-backed collation"), [03 §14](../../../../docs/03-ui-spec.md)
 * ("driven by the system locale with a per-app override") and
 * [11 §8](../../../../docs/11-packaging-appimage.md) ("`LANG`/`LC_*` respected;
 * overridable in settings"). A mail client sorts people's names, and the user's
 * alphabet is the authority on those: a Polish user expects `Ł` after all of
 * `L`, a Swedish user expects `Ö` after `Z`, and neither is a preference the
 * application gets to override.
 *
 * ## What this replaced, and why
 *
 * Until 2026-08-12 this module folded to ASCII with a table we owned and
 * compared codepoints. That was deterministic and verified 9/9, but it was
 * written against a cause that turned out to be wrong. Findings 12 and 14 both
 * said `localeCompare` diverged "without ICU data". **The data was never
 * missing.** `libicudata.so.70` (29 MB) is bundled, WebKit links the bundled
 * copy, and it carries the *complete* CLDR collation set — 170 `coll/*.res`
 * tailorings, `root.res` and `ucadata.icu` (Finding 15). What differed was the
 * session locale.
 *
 * With the premise gone the conclusion had nothing holding it up. The fold
 * answered `Ł` by pretending it was `l`, which is right for English and wrong
 * for Polish, and it sorted Cyrillic, Greek, CJK, Arabic and Hebrew by
 * codepoint. It bought determinism *in the test harness* at the cost of
 * correctness *for the user*, while we shipped 29 MB of collation data and
 * declined to use it. The fold and its table are deleted rather than layered
 * under this — see HANDOFF's settled decision.
 *
 * The one thing that does keep a fold we own is **search**: `lm-store`'s ß gap
 * needs `Grusse` to find `Grüße`, applied identically at index and query time.
 * Matching and ordering are different problems with different correctness
 * criteria, and ICU separates them too. That fold lives with the search work,
 * not here.
 *
 * ## `C`/`POSIX` is not a locale, and must not be followed
 *
 * MEASURED 2026-08-12 against the bundled ICU 70 (`packaging/probe-collate.c`):
 *
 * | `LANG` | ICU default | `Ökonom, Zoe, Ana, Ærik, Émile, Ivan, zoe, Łukasz` sorts as |
 * | --- | --- | --- |
 * | *unset* | `en_US_POSIX` | `Ærik, Ana, Émile, Ivan, Ökonom, Zoe, zoe, `**`Łukasz`** |
 * | `C.UTF-8` | `en_US_POSIX` | `Ærik, Ana, Émile, Ivan, Ökonom, Zoe, zoe, `**`Łukasz`** |
 * | `en_US.UTF-8` | `en_US` → root | `Ærik, Ana, Émile, Ivan, `**`Łukasz`**`, Ökonom, zoe, Zoe` |
 * | `pl_PL.UTF-8` | `pl` | tailored Polish |
 * | `sv_SE.UTF-8` | `sv` | tailored Swedish |
 *
 * `en-US-u-va-posix` collation is codepoint-ish — it is what put `Ł` after `Zoe`
 * on `archlinux:latest` and started this whole thread. Following the user's
 * locale must not mean following it into a locale that means "no locale", so a
 * resolved POSIX variant falls back to {@link FALLBACK_LOCALE}. That is not a
 * guess about what the user wants; it is a refusal to apply an ordering that is
 * wrong in every language including English.
 *
 * ⚠️ The C-level probe and the JS layer do NOT agree on how the default is
 * derived: ICU's `uloc_getDefault` reads the POSIX environment, while WebKitGTK
 * feeds JSC from GLib's language list, which is why Finding 14 measured
 * `en-US` in the webview on images where `LANG` is unset while the C probe
 * reports `en_US_POSIX`. The probe is authoritative for *what a given locale
 * orders*; only the matrix is authoritative for *which locale the webview
 * picks*. `packaging/test-matrix.sh` pins `LANG` so the harness tests one thing.
 */

/** Used when the environment resolves to `C`/`POSIX`, or when a caller passes
 *  a locale ICU cannot use. Root collation: correct within every script, and
 *  the ordering the fixture names are written for. */
const FALLBACK_LOCALE = "en";

/** A resolved tag carrying the POSIX collation variant, e.g.
 *  `en-US-u-va-posix`. Matched on the resolved tag rather than on `LANG`,
 *  because the resolution rules are ICU's and not ours to reimplement. */
const POSIX_VARIANT = /-u-(.+-)?va-posix\b/i;

/** Building a collator is expensive enough that a list sort must not do it per
 *  comparison, and locales are a tiny fixed set in practice. */
const CACHE = new Map<string, (a: string, b: string) => number>();

/**
 * A comparator for one named locale, independent of the environment and of the
 * override. This is what the self-test asserts literal orders through, so that
 * checking the ordering rules does not require mutating global state — an
 * earlier draft saved and restored the override around each assertion and got
 * the restore subtly wrong.
 */
export function comparerFor(locale: string): (a: string, b: string) => number {
  const hit = CACHE.get(locale);
  if (hit) return hit;
  const collator = new Intl.Collator(locale);
  const cmp = (a: string, b: string): number => {
    const r = collator.compare(a, b);
    if (r !== 0) return r;
    // Keeps the sort total. Collation deliberately treats some distinct
    // strings as equal (normalisation forms, ignorable characters), and two
    // rows that compare equal would otherwise order by whatever the engine's
    // sort does with ties. Codepoint order is defined by ECMAScript and cannot
    // vary by image.
    return a < b ? -1 : a > b ? 1 : 0;
  };
  CACHE.set(locale, cmp);
  return cmp;
}

/** The per-app override promised by 11 §8. Settings does not write it yet —
 *  the seam exists so that when it does, nothing else has to move. */
let override: string | null = null;
let effective: string | null = null;

/**
 * The policy, as a pure function of the two tags that decide it: what Settings
 * asked for (or `null`) and what the session resolved to. Separated from the
 * `Intl` plumbing so the self-test can assert it directly, including the case
 * that actually bites — an environment resolving to `en-US-u-va-posix`, which
 * cannot be simulated from inside the page.
 *
 * ⚠️ It is separated for a second reason, learned from the first matrix run of
 * this change going red on all nine images. Asserting the policy through a
 * requested tag proves nothing: `Intl` drops `-u-` keys it does not recognise,
 * so `new Intl.Collator("en-US-u-va-posix").resolvedOptions().locale` is plain
 * `en-US` and the POSIX request is neutralised by canonicalisation before any
 * code here sees it. The check would have stayed green with this guard
 * deleted. The environment path has no such canonicalisation — Finding 14
 * measured `en-US-u-va-posix` coming back from the default collator on
 * `archlinux:latest` — which is exactly where the guard is load-bearing.
 */
export function chooseLocale(requested: string | null, environment: string): string {
  if (requested !== null && !POSIX_VARIANT.test(requested)) return requested;
  return POSIX_VARIANT.test(environment) ? FALLBACK_LOCALE : environment;
}

function resolve(): string {
  let requested = override;
  if (requested !== null) {
    // A malformed override must not brick the sender column.
    try {
      new Intl.Collator(requested);
    } catch {
      requested = null;
    }
  }
  return chooseLocale(requested, new Intl.Collator().resolvedOptions().locale);
}

/** The BCP-47 tag actually being used to order lists. Exposed for the
 *  self-test and for Settings to display; it is the *resolved* tag, not the
 *  requested one, so a fallback is visible rather than silent. */
export function collationLocale(): string {
  if (effective === null) effective = resolve();
  return effective;
}

/** What Settings asked for, or `null` when following the environment.
 *  Distinct from {@link collationLocale}, which is what that request resolved
 *  to — save and restore THIS, not that. */
export function collationOverride(): string | null {
  return override;
}

/** Per-app override (11 §8). `null` returns to following the environment. */
export function setCollationLocale(locale: string | null): void {
  override = locale;
  effective = null;
}

export function compareText(a: string, b: string): number {
  return comparerFor(collationLocale())(a, b);
}
