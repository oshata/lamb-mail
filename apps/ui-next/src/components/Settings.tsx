import { useEffect, useRef, useState } from "react";
import { LOCALE_OPTIONS, t, type AppLocale } from "../i18n";
import { modLabel, type MenuState, type Theme } from "../lib/menus";
import {
  ACCENT_SWATCHES,
  BACKDROP_OPTIONS,
  formatHoldDuration,
  getAccentPref,
  getBackdropPref,
  getDensityPref,
  getLocalePref,
  getMarkReadDelayMs,
  getMinimizeOnClosePref,
  getNotificationsPref,
  getUndoHoldSecs,
  MARK_READ_DELAY_OPTIONS,
  MAX_UNDO_HOLD_SECS,
  setAccentPref,
  setBackdropPref,
  setDensityPref,
  setLocalePref,
  setMarkReadDelayMs,
  setMinimizeOnClosePref,
  setNotificationsPref,
  setUndoHoldSecs,
  UNDO_HOLD_OPTIONS,
  type BackdropTint,
  type ListDensity,
} from "../lib/prefs";
import { callHost } from "../lib/host";
import {
  applyAppimageUpdate,
  checkForUpdates,
  clearPreviousRecipients,
  deleteMcpServer,
  deleteProviderProfile,
  exportContactsVcard,
  getAutostart,
  importContactsVcard,
  importMboxPath,
  importThunderbirdProfile,
  installDesktopIntegration,
  loadAiSettings,
  loadAiUsage,
  loadDesktopIntegrationStatus,
  loadMcpServers,
  loadPreviousRecipients,
  loadProviderProfiles,
  notifyDesktop,
  pickLocalPath,
  saveAiSettings,
  saveMcpServer,
  saveProviderProfile,
  setAutostart,
  syncCaldavSource,
  syncCarddavSource,
  type AiSettingsDraft,
} from "../lib/store";
import type { DesktopIntegrationStatusDto } from "../ipc/DesktopIntegrationStatusDto";
import type { UpdateCheckResultDto } from "../ipc/UpdateCheckResultDto";
import type { AccountStatus } from "../ipc/AccountStatus";
import type { McpServerDto } from "../ipc/McpServerDto";
import type { PreviousRecipient } from "../ipc/PreviousRecipient";
import type { ProviderProfileDto } from "../ipc/ProviderProfileDto";
import type { Rule } from "../ipc/Rule";
import type { UsageSummary } from "../ipc/UsageSummary";
import { Accounts } from "./Accounts";
import { Icon, type IconName } from "./Icon";

interface Props {
  readonly state: MenuState;
  readonly onClose: () => void;
  readonly setMenubar: (on: boolean) => void;
  readonly setAddresses: (on: boolean) => void;
  readonly setTheme: (t: Theme) => void;
  readonly setModifier: (m: "ctrl" | "super") => void;
  /** Every account, enabled or not — see [`Accounts`]. */
  readonly accounts: readonly AccountStatus[] | undefined;
  /** Re-read the store after the Accounts pane changes anything. */
  readonly onAccountsChanged: () => void;
  /** 10 §2.3's re-consent, owned by the shell because it opens a browser. */
  readonly onReconsent: (a: AccountStatus) => void;
  readonly initialTab?: SettingsTab;
  readonly aiEnabled: boolean;
  readonly onSetAiEnabled: (on: boolean) => void;
}

export type SettingsTab =
  | "general"
  | "accounts"
  | "composing"
  | "rules"
  | "ai"
  | "data"
  | "updates";

const NAV_ITEMS: readonly {
  readonly id: SettingsTab;
  readonly label: string;
  readonly icon: IconName;
}[] = [
  { id: "general", label: "General", icon: "gear" },
  { id: "accounts", label: "Accounts", icon: "contacts" },
  { id: "composing", label: "Composing", icon: "compose" },
  { id: "rules", label: "Rules", icon: "flag" },
  { id: "ai", label: "AI & MCP", icon: "sparkles" },
  { id: "data", label: "Import", icon: "archive" },
  { id: "updates", label: "Updates", icon: "download" },
];

/**
 * 03 §11's Settings, styled as a compact classic desktop Preferences window.
 *
 * This exists because of 03 §3.2 rule 1: *Settings is never only in the menu
 * bar*. `View ▸ Show Menu Bar` can hide the surface it lives on, so a build
 * where Settings is reachable only from the menus has a preference that can
 * hide its own undo. The toolbar gear and the shortcut both open this, which
 * is what makes hiding the bar recoverable.
 *
 * Focus is moved into the sheet on open and returned on close. Escape closes.
 * A modal that keeps focus behind it is a keyboard trap in the other
 * direction — the user tabs into a dialog they cannot see.
 */
export function Settings({
  state,
  onClose,
  setMenubar,
  setAddresses,
  setTheme,
  setModifier,
  accounts,
  onAccountsChanged,
  onReconsent,
  initialTab = "general",
  aiEnabled,
  onSetAiEnabled,
}: Props) {
  const sheet = useRef<HTMLDivElement | null>(null);
  const returnTo = useRef<Element | null>(null);
  const [tab, setTab] = useState<SettingsTab>(initialTab);
  const [undoSecs, setUndoSecs] = useState<number>(() => getUndoHoldSecs());
  const [recallUnit, setRecallUnit] = useState<"sec" | "min">(() => {
    const initial = getUndoHoldSecs();
    return initial >= 60 && initial % 60 === 0 ? "min" : "sec";
  });
  const [sigAccountId, setSigAccountId] = useState<string>("");
  const [sigText, setSigText] = useState<string>("");
  const [sigStatus, setSigStatus] = useState<string>("");
  const [rules, setRules] = useState<readonly Rule[]>([]);
  const [ruleName, setRuleName] = useState("");
  const [ruleField, setRuleField] = useState<"from" | "subject">("from");
  const [ruleMatch, setRuleMatch] = useState("");
  const [ruleAction, setRuleAction] = useState<"delete" | "markRead" | "flag" | "markJunk">("markRead");
  const [ruleStatus, setRuleStatus] = useState("");
  const [prevRecipients, setPrevRecipients] = useState<readonly PreviousRecipient[]>([]);
  const [aiSettings, setAiSettings] = useState<AiSettingsDraft>({
    enabled: false,
    egressMode: "configured",
    monthlyCapMicros: null,
    features: {
      summarise: false,
      draftReply: false,
      extract: false,
      semanticFind: false,
      nlFallback: false,
      triage: false,
      schedule: false,
    },
  });
  const [aiCapUsd, setAiCapUsd] = useState("");
  const [aiStatus, setAiStatus] = useState("");
  const [usage, setUsage] = useState<UsageSummary | null>(null);
  const [profiles, setProfiles] = useState<readonly ProviderProfileDto[]>([]);
  const [profName, setProfName] = useState("");
  const [profKind, setProfKind] = useState<"local" | "anthropic" | "openai-compatible">("local");
  const [profModel, setProfModel] = useState("qwen3-8b-instruct");
  const [profUrl, setProfUrl] = useState("");
  const [mcpServers, setMcpServers] = useState<readonly McpServerDto[]>([]);
  const [mcpName, setMcpName] = useState("");
  const [mcpCmd, setMcpCmd] = useState("");
  const [mcpStatus, setMcpStatus] = useState("");
  const [locale, setLocale] = useState<AppLocale>(() => getLocalePref());
  const [accent, setAccent] = useState<string>(() => getAccentPref());
  const [backdrop, setBackdrop] = useState<BackdropTint>(() => getBackdropPref());
  const [density, setDensity] = useState<ListDensity>(() => getDensityPref());
  const [desktopNotifs, setDesktopNotifs] = useState<boolean>(() => getNotificationsPref());
  const [notifStatus, setNotifStatus] = useState("");
  const [markReadDelay, setMarkReadDelay] = useState<number>(() => getMarkReadDelayMs());
  const [minimizeOnClose, setMinimizeOnClose] = useState<boolean>(() => getMinimizeOnClosePref());
  const [autostartOn, setAutostartOn] = useState<boolean>(false);
  const [mboxInput, setMboxInput] = useState("");
  const [tbInput, setTbInput] = useState("");
  const [vcardInput, setVcardInput] = useState("");
  const [importStatus, setImportStatus] = useState("");
  const [davUrl, setDavUrl] = useState("");
  const [davUser, setDavUser] = useState("");
  const [davPass, setDavPass] = useState("");
  const [davStatus, setDavStatus] = useState("");
  const [davBusy, setDavBusy] = useState(false);
  const [updateApplyStatus, setUpdateApplyStatus] = useState("");
  const [updateBusy, setUpdateBusy] = useState(false);
  const [desktopStatus, setDesktopStatus] = useState<DesktopIntegrationStatusDto | null>(null);
  const [updateResult, setUpdateResult] = useState<UpdateCheckResultDto | null>(null);
  const [updateErr, setUpdateErr] = useState("");

  useEffect(() => {
    const first = accounts?.[0];
    if (first && !sigAccountId) {
      setSigAccountId(String(first.id));
    }
  }, [accounts, sigAccountId]);

  useEffect(() => {
    if (!sigAccountId) return;
    let active = true;
    void callHost<string | null>("get_signature", {
      accountId: Number(sigAccountId),
    }).then((s) => {
      if (active) setSigText(s ?? "");
    });
    return () => {
      active = false;
    };
  }, [sigAccountId]);

  useEffect(() => {
    let active = true;
    void callHost<Rule[]>("list_rules").then((r) => {
      if (active && r) setRules(r);
    });
    void loadPreviousRecipients().then((p) => {
      if (active) setPrevRecipients(p);
    });
    void loadAiSettings().then((s) => {
      if (!active || !s) return;
      const cap = s.monthlyCapMicros === null ? null : Number(s.monthlyCapMicros);
      setAiSettings({
        enabled: s.enabled,
        egressMode: s.egressMode,
        monthlyCapMicros: cap,
        features: s.features,
      });
      setAiCapUsd(cap !== null ? String((cap / 1_000_000).toFixed(2)) : "");
    });
    void loadAiUsage().then((u) => {
      if (active) setUsage(u);
    });
    void loadProviderProfiles().then((ps) => {
      if (active) setProfiles(ps);
    });
    void loadMcpServers().then((ms) => {
      if (active) setMcpServers(ms);
    });
    void loadDesktopIntegrationStatus().then((ds) => {
      if (active) setDesktopStatus(ds);
    });
    void getAutostart().then((on) => {
      if (active) setAutostartOn(on);
    });
    return () => {
      active = false;
    };
  }, []);

  useEffect(() => {
    returnTo.current = document.activeElement;
    sheet.current?.querySelector<HTMLElement>(".settings-nav-item.active, button, input, select")?.focus();
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.stopPropagation();
        onClose();
      }
    };
    document.addEventListener("keydown", onKey);
    return () => {
      document.removeEventListener("keydown", onKey);
      (returnTo.current as HTMLElement | null)?.focus?.();
    };
  }, [onClose]);

  const activeNav = NAV_ITEMS.find((item) => item.id === tab) ?? NAV_ITEMS[0]!;

  return (
    <div className="sheet-scrim" onPointerDown={(e) => e.target === e.currentTarget && onClose()}>
      <div
        className="sheet settings-dialog"
        id="settings"
        ref={sheet}
        role="dialog"
        aria-modal="true"
        aria-label="Settings"
      >
        <div className="prefs-top">
          <div className="prefs-titlebar">
            <h2 className="settings-heading">{activeNav.label}</h2>
            <button
              type="button"
              className="settings-close"
              aria-label="Close Settings"
              onClick={onClose}
            >
              <Icon name="close" size={12} />
            </button>
          </div>
          <div className="settings-nav-list" role="tablist" aria-label="Settings sections">
            {NAV_ITEMS.map((item) => (
              <button
                key={item.id}
                type="button"
                role="tab"
                aria-selected={tab === item.id}
                className={`settings-nav-item${tab === item.id ? " active" : ""}`}
                onClick={() => setTab(item.id)}
              >
                <Icon name={item.icon} size={17} />
                <span>{item.label}</span>
              </button>
            ))}
          </div>
        </div>

        <div className="settings-scroll" role="tabpanel" aria-label={activeNav.label}>
          {tab === "general" && (
            <div className="prefs-form">
              <label className="prefs-label" htmlFor="pref-theme">
                Theme:
              </label>
              <div className="prefs-control">
                <select
                  id="pref-theme"
                  value={state.theme}
                  onChange={(e) => setTheme(e.target.value as Theme)}
                >
                  <option value="light">Light</option>
                  <option value="dark">Dark</option>
                  <option value="oled">OLED</option>
                </select>
              </div>

              <label className="prefs-label" htmlFor="pref-backdrop">
                Window tint:
              </label>
              <div className="prefs-control">
                <select
                  id="pref-backdrop"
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

              <span className="prefs-label">{t("settings-accent")}:</span>
              <div className="prefs-control">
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

              <label className="prefs-label" htmlFor="pref-density">
                {t("settings-density")}:
              </label>
              <div className="prefs-control">
                <select
                  id="pref-density"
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

              <label className="prefs-label" htmlFor="pref-lang">
                {t("settings-language")}:
              </label>
              <div className="prefs-control">
                <select
                  id="pref-lang"
                  value={locale}
                  onChange={(e) => {
                    const v = e.target.value as AppLocale;
                    setLocale(v);
                    setLocalePref(v);
                  }}
                >
                  {LOCALE_OPTIONS.map((opt) => (
                    <option key={opt.code} value={opt.code}>
                      {opt.label}
                    </option>
                  ))}
                </select>
              </div>

              <span className="prefs-label top">Interface:</span>
              <div className="prefs-control">
                <label className="prefs-check">
                  <input
                    type="checkbox"
                    checked={state.menubar}
                    onChange={(e) => setMenubar(e.target.checked)}
                  />
                  <span>Show menu bar in window</span>
                </label>
                <label className="prefs-check">
                  <input
                    type="checkbox"
                    checked={state.addresses}
                    onChange={(e) => setAddresses(e.target.checked)}
                  />
                  <span>Show email addresses in the reading pane</span>
                </label>
                <div className="prefs-inline-check">
                  <label className="prefs-check">
                    <input
                      type="checkbox"
                      checked={desktopNotifs}
                      onChange={(e) => {
                        setDesktopNotifs(e.target.checked);
                        setNotificationsPref(e.target.checked);
                      }}
                    />
                    <span>Desktop notifications for new mail</span>
                  </label>
                  <button
                    type="button"
                    className="btn"
                    onClick={() => {
                      setNotifStatus("");
                      void notifyDesktop("Lamb Mail", "Desktop notifications are active.")
                        .then((ok) =>
                          setNotifStatus(
                            ok
                              ? "Sent test notification."
                              : "No D-Bus notification daemon responded.",
                          ),
                        )
                        .catch((err) => setNotifStatus(String(err)));
                    }}
                  >
                    Test notification
                  </button>
                </div>
                {notifStatus && <p className="prefs-note">{notifStatus}</p>}
                <label className="prefs-check">
                  <input
                    type="checkbox"
                    checked={autostartOn}
                    onChange={(e) => {
                      const next = e.target.checked;
                      setAutostartOn(next);
                      void setAutostart(next).catch(() => setAutostartOn(!next));
                    }}
                  />
                  <span>Start Lamb Mail automatically on login</span>
                </label>
                <label className="prefs-check">
                  <input
                    type="checkbox"
                    checked={minimizeOnClose}
                    onChange={(e) => {
                      setMinimizeOnClose(e.target.checked);
                      setMinimizeOnClosePref(e.target.checked);
                    }}
                  />
                  <span>Minimize window instead of quitting on close</span>
                </label>
                <label className="prefs-check">
                  <input
                    type="checkbox"
                    id="pref-ai-toggle"
                    checked={aiEnabled}
                    onChange={(e) => {
                      const next = e.target.checked;
                      onSetAiEnabled(next);
                      const updated = { ...aiSettings, enabled: next };
                      setAiSettings(updated);
                      void saveAiSettings(updated).catch(() => undefined);
                    }}
                  />
                  <span>Enable AI Assistant</span>
                </label>
              </div>

              <label className="prefs-label" htmlFor="pref-mark-read">
                Mark read:
              </label>
              <div className="prefs-control">
                <select
                  id="pref-mark-read"
                  value={String(markReadDelay)}
                  onChange={(e) => {
                    const v = Number(e.target.value);
                    setMarkReadDelay(v);
                    setMarkReadDelayMs(v);
                  }}
                >
                  {MARK_READ_DELAY_OPTIONS.map((opt) => (
                    <option key={opt.ms} value={String(opt.ms)}>
                      {opt.label}
                    </option>
                  ))}
                </select>
              </div>

              <label className="prefs-label top" htmlFor="pref-mod">
                Shortcut key:
              </label>
              <div className="prefs-control">
                <select
                  id="pref-mod"
                  value={state.modifier}
                  onChange={(e) => setModifier(e.target.value as "ctrl" | "super")}
                >
                  <option value="ctrl">Ctrl</option>
                  <option value="super">Super</option>
                </select>
                {/* Not decoration. On a default Plasma session 11 of §12's 30 bindings
                    are KWin grabs the app never sees, so the default is Ctrl there and
                    Super elsewhere — and a user who switches this on KDE needs to know
                    why some of it will not work rather than filing it as broken. */}
                <p className="prefs-note">
                  Currently <strong>{modLabel(state.modifier)}</strong> (KDE Plasma reserves many{" "}
                  <code>Super</code> shortcuts).
                </p>
              </div>

              <label className="prefs-label top" htmlFor="pref-undo">
                Message recall:
              </label>
              <div className="prefs-control">
                <div className="prefs-recall-row">
                  <select
                    id="pref-undo"
                    value={
                      (UNDO_HOLD_OPTIONS as readonly number[]).includes(undoSecs)
                        ? String(undoSecs)
                        : "custom"
                    }
                    onChange={(e) => {
                      if (e.target.value === "custom") return;
                      const v = Number(e.target.value);
                      setUndoSecs(v);
                      setUndoHoldSecs(v);
                      setRecallUnit(v >= 60 && v % 60 === 0 ? "min" : "sec");
                    }}
                  >
                    {UNDO_HOLD_OPTIONS.map((sec) => (
                      <option key={sec} value={String(sec)}>
                        {sec === 0
                          ? "Off (0 s)"
                          : sec < 60
                            ? `${sec} seconds`
                            : `${sec / 60} ${sec === 60 ? "minute" : "minutes"}`}
                      </option>
                    ))}
                    {!(UNDO_HOLD_OPTIONS as readonly number[]).includes(undoSecs) && (
                      <option value="custom">Custom ({formatHoldDuration(undoSecs)})</option>
                    )}
                  </select>
                  <input
                    type="number"
                    className="prefs-recall-num"
                    aria-label="Custom recall duration"
                    min={0}
                    max={recallUnit === "min" ? Math.floor(MAX_UNDO_HOLD_SECS / 60) : MAX_UNDO_HOLD_SECS}
                    value={recallUnit === "min" ? Math.round(undoSecs / 60) : undoSecs}
                    onChange={(e) => {
                      const raw = Number(e.target.value);
                      if (!Number.isFinite(raw)) return;
                      const secs = Math.max(
                        0,
                        Math.min(MAX_UNDO_HOLD_SECS, Math.round(recallUnit === "min" ? raw * 60 : raw)),
                      );
                      setUndoSecs(secs);
                      setUndoHoldSecs(secs);
                    }}
                  />
                  <select
                    className="prefs-recall-unit"
                    aria-label="Recall duration unit"
                    value={recallUnit}
                    onChange={(e) => {
                      const next = e.target.value as "sec" | "min";
                      setRecallUnit(next);
                      if (next === "min" && undoSecs > 0 && undoSecs < 60) {
                        setUndoSecs(60);
                        setUndoHoldSecs(60);
                      }
                    }}
                  >
                    <option value="sec">sec</option>
                    <option value="min">min</option>
                  </select>
                </div>
                <p className="prefs-note">
                  Holds outgoing mail locally before SMTP delivery so you can recall it (up to 60 min).
                </p>
              </div>
            </div>
          )}

          {tab === "accounts" && (
            /* ⚠⚠ 03 §11's Accounts pane lives HERE rather than only in a menu,
               for the same reason Settings itself does: `View ▸ Show Menu Bar` can
               hide the menu surface, and an account you cannot reach is one you
               cannot pause when it is the thing going wrong. */
            <div className="settings-accounts-wrap">
              <Accounts
                accounts={accounts}
                onChanged={onAccountsChanged}
                onReconsent={onReconsent}
              />
            </div>
          )}

          {tab === "composing" && (
            <>
              <h3 className="prefs-subhead">Signature</h3>
              {accounts && accounts.length > 0 ? (
                <div className="prefs-form">
                  <label className="prefs-label" htmlFor="sig-acct">
                    Account:
                  </label>
                  <div className="prefs-control">
                    <select
                      id="sig-acct"
                      value={sigAccountId}
                      onChange={(e) => {
                        setSigAccountId(e.target.value);
                        setSigStatus("");
                      }}
                    >
                      {accounts.map((a) => (
                        <option key={String(a.id)} value={String(a.id)}>
                          {a.displayName} &lt;{a.email}&gt;
                        </option>
                      ))}
                    </select>
                  </div>

                  <label className="prefs-label top" htmlFor="sig-text">
                    Signature:
                  </label>
                  <div className="prefs-control full">
                    <textarea
                      id="sig-text"
                      className="s-sig"
                      rows={3}
                      placeholder="Signature appended to new messages"
                      value={sigText}
                      onChange={(e) => {
                        setSigText(e.target.value);
                        setSigStatus("");
                      }}
                    />
                    <div className="settings-form-actions">
                      <button
                        type="button"
                        className="btn primary"
                        onClick={() => {
                          if (!sigAccountId) return;
                          void callHost("save_signature", {
                            accountId: Number(sigAccountId),
                            signatureText: sigText,
                          }).then(() => setSigStatus("Saved"));
                        }}
                      >
                        Save signature
                      </button>
                      {sigStatus && <span className="settings-status">{sigStatus}</span>}
                    </div>
                  </div>
                </div>
              ) : (
                <p className="prefs-note">Add a mail account first to edit signatures.</p>
              )}

              <div className="prefs-divider" />

              <div className="prefs-subhead-row">
                <h3 className="prefs-subhead">Previous Recipients ({prevRecipients.length})</h3>
                {prevRecipients.length > 0 && (
                  <button
                    type="button"
                    className="btn danger"
                    onClick={() => {
                      void clearPreviousRecipients(null).then(() => setPrevRecipients([]));
                    }}
                  >
                    Clear All
                  </button>
                )}
              </div>
              {prevRecipients.length === 0 ? (
                <p className="prefs-note">No saved recipients yet.</p>
              ) : (
                prevRecipients.slice(0, 20).map((pr) => (
                  <div key={pr.addr} className="prefs-list-row">
                    <span>{pr.name ? `${pr.name} <${pr.addr}>` : pr.addr}</span>
                    <button
                      type="button"
                      className="btn"
                      onClick={() => {
                        void clearPreviousRecipients(pr.addr).then(() =>
                          setPrevRecipients((prev) => prev.filter((x) => x.addr !== pr.addr)),
                        );
                      }}
                    >
                      Remove
                    </button>
                  </div>
                ))
              )}
            </>
          )}

          {tab === "rules" && (
            <>
              <h3 className="prefs-subhead">Active Rules</h3>
              {rules.length === 0 ? (
                <p className="prefs-note">No mail rules yet.</p>
              ) : (
                rules.map((r) => (
                  <div key={String(r.id)} className="prefs-list-row">
                    <span>{r.name}</span>
                    <button
                      type="button"
                      className="btn danger"
                      onClick={() => {
                        void callHost<boolean>("delete_rule", {
                          ruleId: Number(r.id),
                        }).then((ok) => {
                          if (ok) {
                            setRules((prev) => prev.filter((x) => x.id !== r.id));
                          }
                        });
                      }}
                    >
                      Delete
                    </button>
                  </div>
                ))
              )}

              <div className="prefs-divider" />

              <h3 className="prefs-subhead">Add Rule</h3>
              <div className="settings-form-grid">
                <input
                  type="text"
                  placeholder="Rule name"
                  value={ruleName}
                  onChange={(e) => setRuleName(e.target.value)}
                />
                <select
                  value={ruleField}
                  onChange={(e) => setRuleField(e.target.value as "from" | "subject")}
                >
                  <option value="from">From contains</option>
                  <option value="subject">Subject contains</option>
                </select>
                <input
                  type="text"
                  placeholder="Match text"
                  value={ruleMatch}
                  onChange={(e) => setRuleMatch(e.target.value)}
                />
                <select
                  value={ruleAction}
                  onChange={(e) =>
                    setRuleAction(
                      e.target.value as "delete" | "markRead" | "flag" | "markJunk",
                    )
                  }
                >
                  <option value="markRead">Mark Read</option>
                  <option value="flag">Flag</option>
                  <option value="markJunk">Mark Junk</option>
                  <option value="delete">Move to Trash</option>
                </select>
                <div className="settings-form-actions">
                  <button
                    type="button"
                    className="btn primary"
                    onClick={() => {
                      if (!ruleName.trim() || !ruleMatch.trim()) {
                        setRuleStatus("Enter rule name and match text");
                        return;
                      }
                      const condition =
                        ruleField === "from"
                          ? ({ kind: "from", value: ruleMatch.trim() } as const)
                          : ({ kind: "subject", value: ruleMatch.trim() } as const);
                      const action = { kind: ruleAction } as const;
                      void callHost<number>("save_rule", {
                        rule: {
                          id: null,
                          name: ruleName.trim(),
                          enabled: true,
                          sortOrder: rules.length + 1,
                          matchMode: "all",
                          conditions: [condition],
                          actions: [action],
                        },
                      })
                        .then(() => callHost<Rule[]>("list_rules"))
                        .then((next) => {
                          if (next) setRules(next);
                          setRuleName("");
                          setRuleMatch("");
                          setRuleStatus("Rule saved");
                        })
                        .catch((e) => setRuleStatus(String(e)));
                    }}
                  >
                    Add rule
                  </button>
                  {ruleStatus && <span className="settings-status">{ruleStatus}</span>}
                </div>
              </div>
            </>
          )}

          {tab === "ai" && (
            <>
              <div className="prefs-form">
                <span className="prefs-label">AI Assistant:</span>
                <div className="prefs-control">
                  <label className="prefs-check">
                    <input
                      type="checkbox"
                      checked={aiSettings.enabled}
                      onChange={(e) => {
                        const next = e.target.checked;
                        onSetAiEnabled(next);
                        const updated = { ...aiSettings, enabled: next };
                        setAiSettings(updated);
                        void saveAiSettings(updated).catch(() => undefined);
                      }}
                    />
                    <span>Enable optional AI features</span>
                  </label>
                </div>

                <label className="prefs-label" htmlFor="ai-egress">
                  Egress policy:
                </label>
                <div className="prefs-control">
                  <select
                    id="ai-egress"
                    value={aiSettings.egressMode}
                    onChange={(e) => setAiSettings({ ...aiSettings, egressMode: e.target.value })}
                  >
                    <option value="local-only">local-only</option>
                    <option value="configured">configured</option>
                    <option value="open">open</option>
                  </select>
                </div>

                <label className="prefs-label" htmlFor="ai-cap">
                  Monthly cap (USD):
                </label>
                <div className="prefs-control">
                  <input
                    id="ai-cap"
                    type="text"
                    placeholder="Optional e.g. 25.00"
                    value={aiCapUsd}
                    onChange={(e) => setAiCapUsd(e.target.value)}
                  />
                </div>

                <span className="prefs-label top">Features:</span>
                <div className="prefs-control full">
                  <div className="s-feature-grid">
                    {(
                      [
                        ["summarise", "Summarise thread"],
                        ["draftReply", "Draft reply"],
                        ["extract", "Extract items"],
                        ["semanticFind", "Semantic find"],
                        ["triage", "Triage inbox"],
                        ["schedule", "Meeting schedule"],
                      ] as const
                    ).map(([k, label]) => (
                      <label key={k} className="prefs-check">
                        <input
                          type="checkbox"
                          checked={aiSettings.features[k]}
                          onChange={(e) =>
                            setAiSettings({
                              ...aiSettings,
                              features: { ...aiSettings.features, [k]: e.target.checked },
                            })
                          }
                        />
                        <span>{label}</span>
                      </label>
                    ))}
                  </div>
                  <div className="settings-form-actions">
                    <button
                      type="button"
                      className="btn primary"
                      onClick={() => {
                        const capMicros = aiCapUsd.trim()
                          ? Math.round(Number(aiCapUsd.trim()) * 1_000_000)
                          : null;
                        if (capMicros !== null && (!Number.isFinite(capMicros) || capMicros < 0)) {
                          setAiStatus("Invalid spend cap");
                          return;
                        }
                        const next: AiSettingsDraft = {
                          ...aiSettings,
                          monthlyCapMicros: capMicros,
                        };
                        void saveAiSettings(next)
                          .then(() => {
                            setAiSettings(next);
                            setAiStatus("AI settings saved");
                          })
                          .catch((e) => setAiStatus(String(e)));
                      }}
                    >
                      Save AI Settings
                    </button>
                    {aiStatus && <span className="settings-status">{aiStatus}</span>}
                  </div>
                  {usage && (
                    <p className="prefs-note">
                      30-day usage: {String(usage.requestCount)} requests ·{" "}
                      {String(usage.monthInputTokens)} in / {String(usage.monthOutputTokens)} out
                      tokens · ${(Number(usage.monthCostMicros) / 1_000_000).toFixed(4)}
                    </p>
                  )}
                </div>
              </div>

              <div className="prefs-divider" />

              <h3 className="prefs-subhead">Provider Profiles</h3>
              {profiles.map((p) => (
                <div key={String(p.id)} className="prefs-list-row">
                  <span>
                    {p.name} ({p.kind}: {p.model}) {p.isLocal ? "[local]" : "[hosted]"}
                  </span>
                  <button
                    type="button"
                    className="btn danger"
                    onClick={() => {
                      void deleteProviderProfile(Number(p.id)).then(() =>
                        setProfiles((prev) => prev.filter((x) => x.id !== p.id)),
                      );
                    }}
                  >
                    Delete
                  </button>
                </div>
              ))}
              <div className="settings-form-grid">
                <input
                  type="text"
                  placeholder="Profile name"
                  value={profName}
                  onChange={(e) => setProfName(e.target.value)}
                />
                <select
                  value={profKind}
                  onChange={(e) =>
                    setProfKind(e.target.value as "local" | "anthropic" | "openai-compatible")
                  }
                >
                  <option value="local">local</option>
                  <option value="anthropic">anthropic</option>
                  <option value="openai-compatible">openai-compatible</option>
                </select>
                <input
                  type="text"
                  placeholder="Model"
                  value={profModel}
                  onChange={(e) => setProfModel(e.target.value)}
                />
                <input
                  type="text"
                  placeholder="Base URL (optional)"
                  value={profUrl}
                  onChange={(e) => setProfUrl(e.target.value)}
                />
                <div className="settings-form-actions">
                  <button
                    type="button"
                    className="btn"
                    onClick={() => {
                      void saveProviderProfile({
                        id: null,
                        name: profName || "default",
                        kind: profKind,
                        model: profModel,
                        baseUrl: profUrl.trim() || null,
                        secretHandle: null,
                        isDefault: profiles.length === 0,
                      })
                        .then(() => loadProviderProfiles())
                        .then((next) => {
                          setProfiles(next);
                          setProfName("");
                          setProfUrl("");
                        })
                        .catch((e) => setAiStatus(String(e)));
                    }}
                  >
                    Add Profile
                  </button>
                </div>
              </div>

              <div className="prefs-divider" />

              <h3 className="prefs-subhead">MCP Servers</h3>
              {mcpServers.map((m) => (
                <div key={String(m.id)} className="prefs-list-row">
                  <span>
                    {m.name} ({m.transport}) — {m.state}
                  </span>
                  <button
                    type="button"
                    className="btn danger"
                    onClick={() => {
                      void deleteMcpServer(Number(m.id)).then(() =>
                        setMcpServers((prev) => prev.filter((x) => x.id !== m.id)),
                      );
                    }}
                  >
                    Remove
                  </button>
                </div>
              ))}
              <div className="settings-form-grid">
                <input
                  type="text"
                  placeholder="Server name (e.g. github)"
                  value={mcpName}
                  onChange={(e) => setMcpName(e.target.value)}
                />
                <input
                  type="text"
                  placeholder="Command (stdio)"
                  value={mcpCmd}
                  onChange={(e) => setMcpCmd(e.target.value)}
                />
                <div className="settings-form-actions">
                  <button
                    type="button"
                    className="btn"
                    onClick={() => {
                      void saveMcpServer({
                        id: null,
                        name: mcpName.trim(),
                        transport: "stdio",
                        configJson: JSON.stringify({
                          command: mcpCmd.trim(),
                          args: [],
                          env: {},
                        }),
                        enabled: true,
                      })
                        .then(() => loadMcpServers())
                        .then((next) => {
                          setMcpServers(next);
                          setMcpName("");
                          setMcpCmd("");
                          setMcpStatus("MCP server saved");
                        })
                        .catch((e) => setMcpStatus(String(e)));
                    }}
                  >
                    Add Server
                  </button>
                  {mcpStatus && <span className="settings-status">{mcpStatus}</span>}
                </div>
              </div>
            </>
          )}

          {tab === "data" && (
            <>
              <h3 className="prefs-subhead">{t("settings-import-export")}</h3>
              <div className="settings-stack">
                <div className="settings-inline-form">
                  <input
                    type="text"
                    placeholder="Local .mbox file or folder path"
                    value={mboxInput}
                    onChange={(e) => setMboxInput(e.target.value)}
                  />
                  <button
                    type="button"
                    className="btn"
                    onClick={() => {
                      void pickLocalPath("file", "Select .mbox archive or folder").then((p) => {
                        if (p) setMboxInput(p);
                      });
                    }}
                  >
                    Browse…
                  </button>
                  <button
                    type="button"
                    className="btn"
                    onClick={() => {
                      if (!mboxInput.trim()) return;
                      void importMboxPath(mboxInput.trim(), null)
                        .then((r) =>
                          setImportStatus(
                            `Imported ${String(r.imported)} message(s) into ${r.mailboxName} (${String(r.skippedDuplicates)} duplicates skipped).`,
                          ),
                        )
                        .catch((e) => setImportStatus(String(e)));
                    }}
                  >
                    Import .mbox
                  </button>
                </div>
                <div className="settings-inline-form">
                  <input
                    type="text"
                    placeholder="Thunderbird profile directory"
                    value={tbInput}
                    onChange={(e) => setTbInput(e.target.value)}
                  />
                  <button
                    type="button"
                    className="btn"
                    onClick={() => {
                      void pickLocalPath("dir", "Select Thunderbird profile folder").then((p) => {
                        if (p) setTbInput(p);
                      });
                    }}
                  >
                    Browse…
                  </button>
                  <button
                    type="button"
                    className="btn"
                    onClick={() => {
                      if (!tbInput.trim()) return;
                      void importThunderbirdProfile(tbInput.trim())
                        .then((r) =>
                          setImportStatus(
                            `Imported ${String(r.imported)} Thunderbird message(s) (${String(r.skippedDuplicates)} duplicates skipped).`,
                          ),
                        )
                        .catch((e) => setImportStatus(String(e)));
                    }}
                  >
                    Import Thunderbird
                  </button>
                </div>
              </div>

              <div className="prefs-divider" />

              <h3 className="prefs-subhead">Contacts (vCard 4.0)</h3>
              <div className="settings-stack">
                <div className="settings-form-actions">
                  <button
                    type="button"
                    className="btn"
                    onClick={() => {
                      void exportContactsVcard()
                        .then((vc) => {
                          setVcardInput(vc);
                          setImportStatus(
                            `Exported contacts as vCard 4.0 (${String(vc.length)} bytes).`,
                          );
                        })
                        .catch((e) => setImportStatus(String(e)));
                    }}
                  >
                    Export vCard 4.0
                  </button>
                  <button
                    type="button"
                    className="btn"
                    onClick={() => {
                      if (!vcardInput.trim()) return;
                      void importContactsVcard(vcardInput)
                        .then((n) => setImportStatus(`Imported ${String(n)} vCard contact(s).`))
                        .catch((e) => setImportStatus(String(e)));
                    }}
                  >
                    Import vCard text
                  </button>
                </div>
                <textarea
                  className="s-sig"
                  rows={3}
                  placeholder="Paste vCard (.vcf) content here or click Export vCard 4.0"
                  value={vcardInput}
                  onChange={(e) => setVcardInput(e.target.value)}
                />
                {importStatus && <p className="prefs-note">{importStatus}</p>}
              </div>

              <div className="prefs-divider" />

              <h3 className="prefs-subhead">CalDAV &amp; CardDAV Sync</h3>
              <div className="settings-stack">
                <div className="dav-presets">
                  {[
                    { label: "iCloud", url: "https://caldav.icloud.com/" },
                    { label: "Fastmail", url: "https://caldav.fastmail.com/" },
                    { label: "Nextcloud", url: "https://cloud.example.com/remote.php/dav/" },
                    { label: ".ics Feed", url: "https://example.com/calendar.ics" },
                  ].map((pr) => (
                    <button
                      key={pr.label}
                      type="button"
                      className="btn ob-provider-pill"
                      onClick={() => setDavUrl(pr.url)}
                    >
                      {pr.label}
                    </button>
                  ))}
                </div>
                <div className="settings-inline-form">
                  <input
                    type="text"
                    placeholder="CalDAV / CardDAV server or .ics URL"
                    value={davUrl}
                    onChange={(e) => setDavUrl(e.target.value)}
                  />
                </div>
                <div className="settings-inline-form">
                  <input
                    type="text"
                    placeholder="Username (email)"
                    value={davUser}
                    onChange={(e) => setDavUser(e.target.value)}
                  />
                  <input
                    type="password"
                    placeholder="App password"
                    value={davPass}
                    onChange={(e) => setDavPass(e.target.value)}
                  />
                </div>
                <div className="settings-form-actions">
                  <button
                    type="button"
                    className="btn"
                    disabled={davBusy || !davUrl.trim()}
                    onClick={() => {
                      setDavBusy(true);
                      setDavStatus("");
                      void syncCaldavSource(davUrl.trim(), davUser.trim(), davPass)
                        .then((msg) => setDavStatus(msg))
                        .catch((e) => setDavStatus(String(e)))
                        .finally(() => {
                          setDavPass("");
                          setDavBusy(false);
                        });
                    }}
                  >
                    Sync CalDAV / .ics
                  </button>
                  <button
                    type="button"
                    className="btn"
                    disabled={davBusy || !davUrl.trim()}
                    onClick={() => {
                      setDavBusy(true);
                      setDavStatus("");
                      void syncCarddavSource(davUrl.trim(), davUser.trim(), davPass)
                        .then((msg) => setDavStatus(msg))
                        .catch((e) => setDavStatus(String(e)))
                        .finally(() => {
                          setDavPass("");
                          setDavBusy(false);
                        });
                    }}
                  >
                    Sync CardDAV
                  </button>
                </div>
                {davStatus && <p className="prefs-note">{davStatus}</p>}
              </div>
            </>
          )}

          {tab === "updates" && (
            <div className="prefs-form">
              <span className="prefs-label">{t("settings-updates")}:</span>
              <div className="prefs-control">
                <button
                  type="button"
                  className="btn"
                  onClick={() => {
                    setUpdateErr("");
                    void checkForUpdates()
                      .then((r) => setUpdateResult(r))
                      .catch((e) => setUpdateErr(String(e)));
                  }}
                >
                  {t("settings-check-updates")}
                </button>
                {updateResult && (
                  <p className="prefs-note">
                    {updateResult.blockedReason
                      ? updateResult.blockedReason
                      : updateResult.updateAvailable
                        ? `Update ${updateResult.latestVersion ?? ""} available (${updateResult.mode})`
                        : `Up to date (v${updateResult.currentVersion}, mode: ${updateResult.mode})`}
                  </p>
                )}
                {updateResult?.updateAvailable && updateResult.latestVersion && (
                  <button
                    type="button"
                    className="btn primary"
                    disabled={updateBusy}
                    onClick={() => {
                      setUpdateBusy(true);
                      setUpdateApplyStatus("");
                      void applyAppimageUpdate(updateResult.latestVersion!)
                        .then((path) => setUpdateApplyStatus(`Verified & saved: ${path}`))
                        .catch((e) => setUpdateApplyStatus(String(e)))
                        .finally(() => setUpdateBusy(false));
                    }}
                  >
                    {updateBusy ? "Downloading…" : "Download & Verify Update"}
                  </button>
                )}
                {updateApplyStatus && <p className="prefs-note">{updateApplyStatus}</p>}
              </div>

              <span className="prefs-label">Desktop launcher:</span>
              <div className="prefs-control">
                <button
                  type="button"
                  className="btn"
                  onClick={() => {
                    void installDesktopIntegration()
                      .then((ds) => setDesktopStatus(ds))
                      .catch((e) => setUpdateErr(String(e)));
                  }}
                >
                  {desktopStatus?.integrated && desktopStatus.execMatchesCurrent
                    ? "Launcher installed"
                    : t("settings-install-desktop")}
                </button>
                {updateErr && <p className="prefs-note">{updateErr}</p>}
              </div>
            </div>
          )}
        </div>

        <footer className="settings-footer">
          <span className="settings-esc-hint">Esc closes</span>
          <button type="button" className="btn primary" onClick={onClose}>
            Done
          </button>
        </footer>
      </div>
    </div>
  );
}
