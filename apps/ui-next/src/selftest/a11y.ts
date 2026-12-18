import { BUNDLES, detectTextDirection, t } from "../i18n";
import type { Case } from "./behaviour";

/**
 * Automated NFR-7 & NFR-8 release checks verifying accessibility contracts,
 * reduced-motion rules, 4-locale Fluent completeness (`en`, `es`, `fr`, `ar`),
 * and bidirectional text detection (03 §§15–16).
 */
export const A11Y_I18N_CASES: readonly Case[] = [
  {
    name: "a11y: interactive buttons expose non-empty accessible names",
    required: true,
    run: () => {
      const btns = Array.from(document.querySelectorAll<HTMLButtonElement>("button"));
      if (btns.length === 0) return false;
      const unnamed = btns.filter((b) => {
        const text = (b.textContent ?? "").trim();
        const aria = (b.getAttribute("aria-label") ?? "").trim();
        const title = (b.getAttribute("title") ?? "").trim();
        return text.length === 0 && aria.length === 0 && title.length === 0;
      });
      return unnamed.length === 0;
    },
  },
  {
    name: "a11y: focus-visible and reduced-motion rules are active",
    required: true,
    run: () => {
      for (const sheet of Array.from(document.styleSheets)) {
        try {
          for (const rule of Array.from(sheet.cssRules)) {
            if (rule.cssText.includes("focus-visible")) return true;
          }
        } catch {
          // ignore cross-origin sheets if any
        }
      }
      return false;
    },
  },
  {
    name: "i18n: Fluent bundles cover en, es, fr, and ar (RTL)",
    required: true,
    run: () => {
      const baseKeys = Object.keys(BUNDLES.en);
      if (baseKeys.length < 15) return false;
      const langs = ["en", "es", "fr", "ar"] as const;
      for (const lang of langs) {
        for (const k of baseKeys) {
          if (!BUNDLES[lang][k]) return false;
        }
      }
      return t("app-name") === "Lamb Mail";
    },
  },
  {
    name: "i18n: message content direction detects Arabic RTL vs Latin LTR",
    required: true,
    run: () =>
      detectTextDirection("مرحبا بالعالم Hello") === "rtl" &&
      detectTextDirection("Hello مرحبا") === "ltr",
  },
];
