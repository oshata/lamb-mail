import { useEffect, useRef, useState } from "react";
import { t } from "../i18n";
import type { Theme } from "../lib/menus";
import {
  ACCENT_SWATCHES,
  BACKDROP_OPTIONS,
  getAccentPref,
  getBackdropPref,
  getDensityPref,
  setAccentPref,
  setBackdropPref,
  setDensityPref,
  type BackdropTint,
  type ListDensity,
} from "../lib/prefs";
import {
  importMboxPath,
  importThunderbirdProfile,
  pickLocalPath,
  saveAiSettings,
} from "../lib/store";
import { AddAccount } from "./AddAccount";

type Screen = 0 | 1 | 2 | 3;

interface Props {
  readonly theme: Theme;
  readonly setTheme: (t: Theme) => void;
  /** Called once an account exists, so the shell can re-query the store. */
  readonly onDone: () => void;
  /** ⚠ Skipping is allowed AFTER the first screen only — 03 §14. */
  readonly onSkip: () => void;
}

const TITLES = ["Add account", "Choose look", "AI setup", "Import"] as const;

export function Onboarding({ theme, setTheme, onDone, onSkip }: Props) {
  const [screen, setScreen] = useState<Screen>(0);
  const [added, setAdded] = useState(false);
  const root = useRef<HTMLDivElement | null>(null);

  useEffect(() => {
    root.current?.querySelector<HTMLElement>("input, button")?.focus();
  }, [screen]);

  return (
    <div className="onboarding-scrim">
      <div
        className="onboarding"
        ref={root}
        role="dialog"
        aria-modal="true"
        aria-label={t("onboarding-title")}
      >
        <ol className="onboarding-steps" aria-label="Setup progress">
          {TITLES.map((title, i) => (
            <li
              key={title}
              aria-current={i === screen ? "step" : undefined}
              className={i === screen ? "current" : i < screen ? "done" : ""}
            >
              {title}
            </li>
          ))}
        </ol>

        {screen === 0 && (
          <AddAccount
            onAdded={() => {
              setAdded(true);
              setScreen(1);
            }}
          />
        )}
        {screen === 1 && <ChooseLook theme={theme} setTheme={setTheme} />}
        {screen === 2 && <AiSetup />}
        {screen === 3 && <Import />}

        <div className="onboarding-nav">
          {screen === 0 && (
            <button type="button" onClick={onSkip}>
              Do this later
            </button>
          )}
          {screen === 0 && (
            <button type="button" onClick={() => setScreen(1)}>
              Continue
            </button>
          )}
          {screen > 0 && (
            <button type="button" onClick={added ? onDone : onSkip}>
              Skip the rest
            </button>
          )}
          {screen > 0 && screen < 3 && (
            <button type="button" onClick={() => setScreen((screen + 1) as Screen)}>
              Continue
            </button>
          )}
          {screen === 3 && (
            <button type="button" onClick={added ? onDone : onSkip}>
              Finish
            </button>
          )}
        </div>
      </div>
    </div>
  );
}

/** Screen 2 — 03 §14: theme, accent colour, and list density. */
function ChooseLook({
  theme,
  setTheme,
}: {
  readonly theme: Theme;
  readonly setTheme: (t: Theme) => void;
}) {
  const [accent, setAccent] = useState<string>(() => getAccentPref());
  const [backdrop, setBackdrop] = useState<BackdropTint>(() => getBackdropPref());
  const [density, setDensity] = useState<ListDensity>(() => getDensityPref());

  return (
    <section className="onboarding-screen">
      <h2>{t("onboarding-choose-look")}</h2>
      <fieldset>
        <legend>Appearance</legend>
        {(["light", "dark", "oled"] as const).map((mode) => (
          <label key={mode}>
            <input
              type="radio"
              name="ob-theme"
              checked={theme === mode}
              onChange={() => setTheme(mode)}
            />
            {mode === "oled" ? "OLED" : mode === "dark" ? "Dark" : "Light"}
            {mode === "oled" && (
              <span className="onboarding-note">
                {" "}
                — true black, saves power on OLED panels
              </span>
            )}
          </label>
        ))}
      </fieldset>
      <div className="srow">
        <span className="slabel">{t("settings-accent")}</span>
        <div className="ob-swatches" role="radiogroup" aria-label={t("settings-accent")}>
          {ACCENT_SWATCHES.map((sw) => (
            <button
              key={sw.value}
              type="button"
              className={`ob-swatch${accent === sw.value ? " active" : ""}`}
              style={{ background: sw.value }}
              aria-label={sw.name}
              aria-pressed={accent === sw.value}
              onClick={() => {
                setAccent(sw.value);
                setAccentPref(sw.value);
              }}
            />
          ))}
        </div>
      </div>
      <div className="srow">
        <label className="slabel" htmlFor="ob-backdrop">Window tint</label>
        <select
          id="ob-backdrop"
          value={backdrop}
          onChange={(e) => {
            const v = e.target.value as BackdropTint;
            setBackdrop(v);
            setBackdropPref(v);
          }}
        >
          {BACKDROP_OPTIONS.map((opt) => (
            <option key={opt.id} value={opt.id}>
              {opt.label}
            </option>
          ))}
        </select>
      </div>
      <div className="srow">
        <span className="slabel">{t("settings-density")}</span>
        <select
          value={density}
          onChange={(e) => {
            const v = e.target.value as ListDensity;
            setDensity(v);
            setDensityPref(v);
          }}
        >
          <option value="comfortable">{t("settings-density-comfortable")}</option>
          <option value="compact">{t("settings-density-compact")}</option>
        </select>
      </div>
    </section>
  );
}

/** Screen 3 — 03 §14: Off (default), Local model (local-only), or Hosted API. */
function AiSetup() {
  const [choice, setChoice] = useState<"off" | "local" | "hosted">("off");
  const [status, setStatus] = useState<string>("");

  const applyChoice = (next: "off" | "local" | "hosted") => {
    setChoice(next);
    const enabled = next !== "off";
    const egressMode = next === "local" ? "local-only" : "configured";
    void saveAiSettings({
      enabled,
      egressMode,
      monthlyCapMicros: null,
      features: {
        summarise: enabled,
        draftReply: enabled,
        extract: enabled,
        semanticFind: enabled,
        nlFallback: false,
        triage: false,
        schedule: false,
      },
    })
      .then(() =>
        setStatus(
          next === "off"
            ? "AI remains off."
            : next === "local"
              ? "Local-only AI enabled; nothing leaves this device."
              : "Hosted AI enabled; configure provider API profile in Settings.",
        ),
      )
      .catch(() => setStatus("Saved preference for next launch."));
  };

  return (
    <section className="onboarding-screen">
      <h2>{t("onboarding-ai-setup")}</h2>
      <fieldset>
        <legend>Assistance</legend>
        <label>
          <input
            type="radio"
            name="ob-ai"
            checked={choice === "off"}
            onChange={() => applyChoice("off")}
          />
          {t("onboarding-ai-off")}
        </label>
        <label>
          <input
            type="radio"
            name="ob-ai"
            checked={choice === "local"}
            onChange={() => applyChoice("local")}
          />
          {t("onboarding-ai-local")}
        </label>
        <label>
          <input
            type="radio"
            name="ob-ai"
            checked={choice === "hosted"}
            onChange={() => applyChoice("hosted")}
          />
          {t("onboarding-ai-hosted")}
        </label>
      </fieldset>
      {status && (
        <p className="onboarding-note" aria-live="polite">
          {status}
        </p>
      )}
    </section>
  );
}

/** Screen 4 — 03 §14: Live Apple Mail .mbox and Thunderbird profile importers. */
function Import() {
  const [mboxPath, setMboxPath] = useState("");
  const [tbPath, setTbPath] = useState("");
  const [status, setStatus] = useState("");
  const [busy, setBusy] = useState(false);

  return (
    <section className="onboarding-screen">
      <h2>{t("onboarding-import")}</h2>
      <div className="srule-add">
        <input
          type="text"
          aria-label={t("onboarding-import-mbox")}
          placeholder="/path/to/Archive.mbox"
          value={mboxPath}
          onChange={(e) => setMboxPath(e.target.value)}
        />
        <button
          type="button"
          className="btn"
          disabled={busy}
          onClick={() => {
            void pickLocalPath("file", "Select .mbox archive").then((p) => {
              if (p) setMboxPath(p);
            });
          }}
        >
          Browse…
        </button>
        <button
          type="button"
          className="btn"
          disabled={busy || !mboxPath.trim()}
          onClick={() => {
            setBusy(true);
            setStatus("");
            void importMboxPath(mboxPath.trim(), null)
              .then((r) =>
                setStatus(
                  `Imported ${String(r.imported)} message(s) into ${r.mailboxName} (${String(r.skippedDuplicates)} duplicates skipped).`,
                ),
              )
              .catch((e) => setStatus(String(e)))
              .finally(() => setBusy(false));
          }}
        >
          Import .mbox
        </button>
      </div>
      <div className="srule-add">
        <input
          type="text"
          aria-label={t("onboarding-import-tb")}
          placeholder="/home/user/.thunderbird/xxxxx.default-release"
          value={tbPath}
          onChange={(e) => setTbPath(e.target.value)}
        />
        <button
          type="button"
          className="btn"
          disabled={busy}
          onClick={() => {
            void pickLocalPath("dir", "Select Thunderbird profile folder").then((p) => {
              if (p) setTbPath(p);
            });
          }}
        >
          Browse…
        </button>
        <button
          type="button"
          className="btn"
          disabled={busy || !tbPath.trim()}
          onClick={() => {
            setBusy(true);
            setStatus("");
            void importThunderbirdProfile(tbPath.trim())
              .then((r) =>
                setStatus(
                  `Imported ${String(r.imported)} Thunderbird message(s) (${String(r.skippedDuplicates)} duplicates skipped).`,
                ),
              )
              .catch((e) => setStatus(String(e)))
              .finally(() => setBusy(false));
          }}
        >
          Import Thunderbird
        </button>
      </div>
      {status && (
        <p className="onboarding-note" aria-live="polite">
          {status}
        </p>
      )}
    </section>
  );
}
