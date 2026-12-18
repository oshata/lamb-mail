import { useEffect, useRef, useState } from "react";
import { LOCALE_OPTIONS, t, type AppLocale } from "../i18n";
import { modLabel, type MenuState, type Theme } from "../lib/menus";
import {
  ACCENT_SWATCHES,
  getAccentPref,
  getDensityPref,
  getLocalePref,
  getUndoHoldSecs,
  setAccentPref,
  setDensityPref,
  setLocalePref,
  setUndoHoldSecs,
  UNDO_HOLD_OPTIONS,
  type ListDensity,
} from "../lib/prefs";
import { callHost } from "../lib/host";
import {
  checkForUpdates,
  clearPreviousRecipients,
  deleteMcpServer,
  deleteProviderProfile,
  exportContactsVcard,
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
  saveAiSettings,
  saveMcpServer,
  saveProviderProfile,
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
}

/**
 * 03 §11's Settings, as a sheet.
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
}: Props) {
  const sheet = useRef<HTMLDivElement | null>(null);
  const returnTo = useRef<Element | null>(null);
  const [undoSecs, setUndoSecs] = useState<number>(() => getUndoHoldSecs());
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
  const [density, setDensity] = useState<ListDensity>(() => getDensityPref());
  const [mboxInput, setMboxInput] = useState("");
  const [tbInput, setTbInput] = useState("");
  const [vcardInput, setVcardInput] = useState("");
  const [importStatus, setImportStatus] = useState("");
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
    return () => {
      active = false;
    };
  }, []);

  useEffect(() => {
    returnTo.current = document.activeElement;
    sheet.current?.querySelector<HTMLElement>("input, select, button")?.focus();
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

  return (
    <div className="sheet-scrim" onPointerDown={(e) => e.target === e.currentTarget && onClose()}>
      <div
        className="sheet"
        id="settings"
        ref={sheet}
        role="dialog"
        aria-modal="true"
        aria-label="Settings"
      >
        <h2 className="sheet-title">General</h2>

        <label className="srow">
          <input
            type="checkbox"
            checked={state.menubar}
            onChange={(e) => setMenubar(e.target.checked)}
          />
          <span>Show menu bar in window</span>
        </label>

        <label className="srow">
          <input
            type="checkbox"
            checked={state.addresses}
            onChange={(e) => setAddresses(e.target.checked)}
          />
          <span>Show email addresses in the reading pane</span>
        </label>

        <label className="srow">
          <span className="slabel">Appearance</span>
          <select value={state.theme} onChange={(e) => setTheme(e.target.value as Theme)}>
            <option value="light">Light</option>
            <option value="dark">Dark</option>
            <option value="oled">OLED</option>
          </select>
        </label>

        <label className="srow">
          <span className="slabel">Shortcut modifier</span>
          <select
            value={state.modifier}
            onChange={(e) => setModifier(e.target.value as "ctrl" | "super")}
          >
            <option value="ctrl">Ctrl</option>
            <option value="super">Super</option>
          </select>
        </label>

        {/* Not decoration. On a default Plasma session 11 of §12's 30 bindings
            are KWin grabs the app never sees, so the default is Ctrl there and
            Super elsewhere — and a user who switches this on KDE needs to know
            why some of it will not work rather than filing it as broken. */}
        <p className="shint">
          Currently <strong>{modLabel(state.modifier)}</strong>. On KDE Plasma the compositor
          claims many <code>Super</code> combinations before any application sees them, which is
          why <code>Ctrl</code> is the default there.
        </p>

        <label className="srow">
          <span className="slabel">Undo Send</span>
          <select
            value={String(undoSecs)}
            onChange={(e) => {
              const v = Number(e.target.value);
              setUndoSecs(v);
              setUndoHoldSecs(v);
            }}
          >
            {UNDO_HOLD_OPTIONS.map((sec) => (
              <option key={sec} value={String(sec)}>
                {sec === 0 ? "Off (0 s)" : `${sec} seconds`}
              </option>
            ))}
          </select>
        </label>

        <label className="srow">
          <span className="slabel">{t("settings-language")}</span>
          <select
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
        </label>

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

        <label className="srow">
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
        </label>

        {/* ⚠⚠ 03 §11's Accounts pane lives HERE rather than only in a menu,
            for the same reason Settings itself does: `View ▸ Show Menu Bar` can
            hide the menu surface, and an account you cannot reach is one you
            cannot pause when it is the thing going wrong. */}
        <Accounts
          accounts={accounts}
          onChanged={onAccountsChanged}
          onReconsent={onReconsent}
        />

        {accounts && accounts.length > 0 && (
          <div className="sblock">
            <h3 className="sheet-sub">Signature</h3>
            <label className="srow">
              <span className="slabel">Account</span>
              <select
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
            </label>
            <textarea
              className="s-sig"
              rows={3}
              placeholder="Signature appended to new messages"
              value={sigText}
              onChange={(e) => {
                setSigText(e.target.value);
                setSigStatus("");
              }}
            />
            <div className="srow">
              <button
                type="button"
                className="btn"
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
              {sigStatus && <span className="shint">{sigStatus}</span>}
            </div>
          </div>
        )}

        <div className="sblock">
          <h3 className="sheet-sub">Rules</h3>
          {rules.map((r) => (
            <div key={String(r.id)} className="srow srule-row">
              <span className="slabel">{r.name}</span>
              <button
                type="button"
                className="btn"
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
          ))}
          <div className="srule-add">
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
            <button
              type="button"
              className="btn"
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
          </div>
          {ruleStatus && <p className="shint">{ruleStatus}</p>}
        </div>

        <div className="sblock">
          <div className="srow">
            <h3 className="sheet-sub">Previous Recipients ({prevRecipients.length})</h3>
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
          {prevRecipients.slice(0, 20).map((pr) => (
            <div key={pr.addr} className="srow srule-row">
              <span className="slabel">
                {pr.name ? `${pr.name} <${pr.addr}>` : pr.addr}
              </span>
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
          ))}
        </div>

        <div className="sblock">
          <h3 className="sheet-sub">AI &amp; Assistant (Opt-In)</h3>
          <label className="srow">
            <span className="slabel">Enable AI features</span>
            <input
              type="checkbox"
              checked={aiSettings.enabled}
              onChange={(e) => setAiSettings({ ...aiSettings, enabled: e.target.checked })}
            />
          </label>
          <label className="srow">
            <span className="slabel">Egress policy mode</span>
            <select
              value={aiSettings.egressMode}
              onChange={(e) => setAiSettings({ ...aiSettings, egressMode: e.target.value })}
            >
              <option value="local-only">local-only</option>
              <option value="configured">configured</option>
              <option value="open">open</option>
            </select>
          </label>
          <label className="srow">
            <span className="slabel">Monthly spend cap (USD)</span>
            <input
              type="text"
              placeholder="Optional e.g. 25.00"
              value={aiCapUsd}
              onChange={(e) => setAiCapUsd(e.target.value)}
            />
          </label>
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
              <label key={k} className="cal-vip-chk">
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
                {label}
              </label>
            ))}
          </div>
          <div className="srow">
            <button
              type="button"
              className="btn"
              onClick={() => {
                const capMicros = aiCapUsd.trim()
                  ? Math.round(Number(aiCapUsd.trim()) * 1_000_000)
                  : null;
                if (capMicros !== null && (!Number.isFinite(capMicros) || capMicros < 0)) {
                  setAiStatus("Invalid spend cap");
                  return;
                }
                const next: AiSettingsDraft = { ...aiSettings, monthlyCapMicros: capMicros };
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
            {aiStatus && <span className="shint">{aiStatus}</span>}
          </div>

          {usage && (
            <p className="shint">
              30-day usage: {String(usage.requestCount)} requests · {String(usage.monthInputTokens)} in /{" "}
              {String(usage.monthOutputTokens)} out tokens · \${(Number(usage.monthCostMicros) / 1_000_000).toFixed(4)}
            </p>
          )}

          <div className="srule-add">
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
          {profiles.map((p) => (
            <div key={String(p.id)} className="srow srule-row">
              <span className="slabel">
                {p.name} ({p.kind}: {p.model}) {p.isLocal ? "[local]" : "[hosted]"}
              </span>
              <button
                type="button"
                className="btn"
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
        </div>

        <div className="sblock">
          <h3 className="sheet-sub">MCP Servers</h3>
          <div className="srule-add">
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
            <button
              type="button"
              className="btn"
              onClick={() => {
                void saveMcpServer({
                  id: null,
                  name: mcpName.trim(),
                  transport: "stdio",
                  configJson: JSON.stringify({ command: mcpCmd.trim(), args: [], env: {} }),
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
          </div>
          {mcpStatus && <p className="shint">{mcpStatus}</p>}
          {mcpServers.map((m) => (
            <div key={String(m.id)} className="srow srule-row">
              <span className="slabel">
                {m.name} ({m.transport}) — {m.state}
              </span>
              <button
                type="button"
                className="btn"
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
        </div>

        <div className="sblock">
          <h3 className="sheet-sub">{t("settings-import-export")}</h3>
          <div className="srule-add">
            <input
              type="text"
              placeholder="Apple Mail .mbox file or bundle path"
              value={mboxInput}
              onChange={(e) => setMboxInput(e.target.value)}
            />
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
          <div className="srule-add">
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
          <div className="srow">
            <button
              type="button"
              className="btn"
              onClick={() => {
                void exportContactsVcard()
                  .then((vc) => {
                    setVcardInput(vc);
                    setImportStatus(`Exported contacts as vCard 4.0 (${String(vc.length)} bytes).`);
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
            rows={2}
            placeholder="Paste vCard (.vcf) content here or click Export vCard 4.0"
            value={vcardInput}
            onChange={(e) => setVcardInput(e.target.value)}
          />
          {importStatus && <p className="shint">{importStatus}</p>}
        </div>

        <div className="sblock">
          <h3 className="sheet-sub">{t("settings-updates")}</h3>
          <div className="srow">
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
          </div>
          {updateResult && (
            <p className="shint">
              {updateResult.blockedReason
                ? updateResult.blockedReason
                : updateResult.updateAvailable
                  ? `Update ${updateResult.latestVersion ?? ""} available (${updateResult.mode})`
                  : `Up to date (v${updateResult.currentVersion}, mode: ${updateResult.mode})`}
            </p>
          )}
          {updateErr && <p className="shint">{updateErr}</p>}
        </div>

        <div className="sheet-actions">
          <button type="button" className="btn primary" onClick={onClose}>
            Done
          </button>
        </div>
      </div>
    </div>
  );
}
