import { setCollationLocale } from "../lib/collate";
import enRaw from "./en.ftl?raw";
import esRaw from "./es.ftl?raw";
import frRaw from "./fr.ftl?raw";
import arRaw from "./ar.ftl?raw";

export type AppLocale = "system" | "en" | "es" | "fr" | "ar";
export type ResolvedLang = "en" | "es" | "fr" | "ar";

export const LOCALE_OPTIONS: readonly { readonly code: AppLocale; readonly label: string }[] = [
  { code: "system", label: "System default (English)" },
  { code: "en", label: "English" },
  { code: "es", label: "Español" },
  { code: "fr", label: "Français" },
  { code: "ar", label: "العربية (RTL)" },
];

export function parseFtl(src: string): Record<string, string> {
  const dict: Record<string, string> = {};
  for (const line of src.split(/\r?\n/)) {
    const trimmed = line.trim();
    if (!trimmed || trimmed.startsWith("#")) continue;
    const eq = trimmed.indexOf("=");
    if (eq <= 0) continue;
    const k = trimmed.slice(0, eq).trim();
    const v = trimmed.slice(eq + 1).trim();
    if (k && v) dict[k] = v;
  }
  return dict;
}

export const BUNDLES: Record<ResolvedLang, Record<string, string>> = {
  en: parseFtl(enRaw),
  es: parseFtl(esRaw),
  fr: parseFtl(frRaw),
  ar: parseFtl(arRaw),
};

let currentLocale: AppLocale = "en";

export function resolveLang(loc: AppLocale): ResolvedLang {
  if (loc === "system") {
    const nav = typeof navigator !== "undefined" ? navigator.language.toLowerCase() : "en";
    if (nav.startsWith("es")) return "es";
    if (nav.startsWith("fr")) return "fr";
    if (nav.startsWith("ar")) return "ar";
    return "en";
  }
  return loc;
}

export function isRtlLocale(loc: AppLocale): boolean {
  return resolveLang(loc) === "ar";
}

export function getActiveLocale(): AppLocale {
  return currentLocale;
}

export function setActiveLocale(loc: AppLocale): void {
  currentLocale = loc;
  const resolved = resolveLang(loc);
  setCollationLocale(loc === "system" ? null : resolved);
  if (typeof document !== "undefined") {
    document.documentElement.lang = resolved;
    document.documentElement.dir = isRtlLocale(loc) ? "rtl" : "ltr";
  }
}

export function t(key: string, vars?: Record<string, string | number>): string {
  const lang = resolveLang(currentLocale);
  let msg = BUNDLES[lang][key] ?? BUNDLES.en[key] ?? key;
  if (vars) {
    for (const [k, v] of Object.entries(vars)) {
      msg = msg.replaceAll(`{$${k}}`, String(v));
    }
  }
  return msg;
}

/**
 * 03 §16: Detect paragraph direction from the first strong directional character
 * (Arabic/Hebrew -> "rtl", Latin -> "ltr").
 */
export function detectTextDirection(text: string): "rtl" | "ltr" {
  for (const ch of text) {
    const cp = ch.codePointAt(0) ?? 0;
    if (
      (cp >= 0x0590 && cp <= 0x08ff) || // Hebrew, Arabic, Syriac, Thaana
      (cp >= 0xfb1d && cp <= 0xfdff) ||
      (cp >= 0xfe70 && cp <= 0xfeff)
    ) {
      return "rtl";
    }
    if ((cp >= 0x41 && cp <= 0x5a) || (cp >= 0x61 && cp <= 0x7a)) {
      return "ltr";
    }
  }
  return "ltr";
}
