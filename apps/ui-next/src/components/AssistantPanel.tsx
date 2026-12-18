import { useCallback, useEffect, useState } from "react";
import type { AiSettings } from "../ipc/AiSettings";
import type { AuditLogEntryDto } from "../ipc/AuditLogEntryDto";
import type { AutomationDto } from "../ipc/AutomationDto";
import type { AutomationRunDto } from "../ipc/AutomationRunDto";
import type { AutomationTemplateDto } from "../ipc/AutomationTemplateDto";
import type { DraftReplyResult } from "../ipc/DraftReplyResult";
import type { ExtractResult } from "../ipc/ExtractResult";
import type { PendingApprovalDto } from "../ipc/PendingApprovalDto";
import type { ScheduleProposalDto } from "../ipc/ScheduleProposalDto";
import type { SemanticSearchHit } from "../ipc/SemanticSearchHit";
import type { ThreadSummaryResult } from "../ipc/ThreadSummaryResult";
import type { TriageResultDto } from "../ipc/TriageResultDto";
import {
  aiDraftReply,
  aiExtractItems,
  aiProposeMeeting,
  aiSummariseThread,
  aiTriageMessages,
  decideApproval,
  deleteAutomation,
  exportAuditLog,
  installAutomationTemplate,
  loadAiSettings,
  loadAuditLog,
  loadAutomationRuns,
  loadAutomations,
  loadAutomationTemplates,
  loadPendingApprovals,
  runAutomationNow,
  saveAutomation,
  semanticSearchMessages,
  undoAutomationRun,
} from "../lib/store";
import { ApprovalCard } from "./ApprovalCard";
import { Icon } from "./Icon";

interface Props {
  readonly selectedMessageId: number | undefined;
  readonly onSelectMessage: (id: number) => void;
  readonly onOpenSettings: () => void;
  readonly onClose: () => void;
}

type Tab = "summarise" | "draft" | "extract" | "find" | "triage" | "schedule" | "automate" | "audit";

export function AssistantPanel({
  selectedMessageId,
  onSelectMessage,
  onOpenSettings,
  onClose,
}: Props) {
  const [tab, setTab] = useState<Tab>("summarise");
  const [settings, setSettings] = useState<AiSettings | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);

  const [summary, setSummary] = useState<ThreadSummaryResult | null>(null);
  const [intent, setIntent] = useState("");
  const [draft, setDraft] = useState<DraftReplyResult | null>(null);
  const [extract, setExtract] = useState<ExtractResult | null>(null);
  const [findQuery, setFindQuery] = useState("");
  const [hits, setHits] = useState<readonly SemanticSearchHit[]>([]);
  const [triage, setTriage] = useState<TriageResultDto | null>(null);
  const [durationMins, setDurationMins] = useState(30);
  const [schedule, setSchedule] = useState<ScheduleProposalDto | null>(null);

  const [templates, setTemplates] = useState<readonly AutomationTemplateDto[]>([]);
  const [automations, setAutomations] = useState<readonly AutomationDto[]>([]);
  const [runs, setRuns] = useState<readonly AutomationRunDto[]>([]);
  const [approvals, setApprovals] = useState<readonly PendingApprovalDto[]>([]);
  const [newName, setNewName] = useState("");
  const [newObjective, setNewObjective] = useState("");

  const [auditRows, setAuditRows] = useState<readonly AuditLogEntryDto[]>([]);
  const [auditFilter, setAuditFilter] = useState("");
  const [expandedAuditId, setExpandedAuditId] = useState<number | null>(null);
  const [exportedAudit, setExportedAudit] = useState<string | null>(null);

  const refreshAutomationState = useCallback(async () => {
    const [tpls, autos, rns, aprs] = await Promise.all([
      loadAutomationTemplates(),
      loadAutomations(),
      loadAutomationRuns(null, 20),
      loadPendingApprovals(),
    ]);
    setTemplates(tpls);
    setAutomations(autos);
    setRuns(rns);
    setApprovals(aprs);
  }, []);

  const refreshAudit = useCallback(async () => {
    const rows = await loadAuditLog(null, auditFilter.trim() || null, 150);
    setAuditRows(rows);
  }, [auditFilter]);

  useEffect(() => {
    void loadAiSettings().then((s) => setSettings(s));
  }, []);

  useEffect(() => {
    if (tab === "automate") void refreshAutomationState();
    if (tab === "audit") void refreshAudit();
  }, [tab, refreshAutomationState, refreshAudit]);

  const provenanceModel =
    summary?.model ??
    draft?.model ??
    extract?.model ??
    triage?.model ??
    schedule?.model ??
    "Local / Configured";
  const provenanceRemote =
    summary?.dataLeftMachine ??
    draft?.dataLeftMachine ??
    extract?.dataLeftMachine ??
    triage?.dataLeftMachine ??
    schedule?.dataLeftMachine ??
    false;

  const runSummarise = () => {
    if (selectedMessageId === undefined) return;
    setBusy(true);
    setError(null);
    void aiSummariseThread(selectedMessageId)
      .then((res) => setSummary(res))
      .catch((e) => setError(String(e)))
      .finally(() => setBusy(false));
  };

  const runDraft = () => {
    if (selectedMessageId === undefined) return;
    setBusy(true);
    setError(null);
    void aiDraftReply(selectedMessageId, intent)
      .then((res) => setDraft(res))
      .catch((e) => setError(String(e)))
      .finally(() => setBusy(false));
  };

  const runExtract = () => {
    if (selectedMessageId === undefined) return;
    setBusy(true);
    setError(null);
    void aiExtractItems(selectedMessageId)
      .then((res) => setExtract(res))
      .catch((e) => setError(String(e)))
      .finally(() => setBusy(false));
  };

  const runSemanticFind = () => {
    if (!findQuery.trim()) return;
    setBusy(true);
    setError(null);
    void semanticSearchMessages(findQuery, 20)
      .then((res) => setHits(res))
      .catch((e) => setError(String(e)))
      .finally(() => setBusy(false));
  };

  const runTriage = () => {
    if (selectedMessageId === undefined) return;
    setBusy(true);
    setError(null);
    void aiTriageMessages([selectedMessageId])
      .then((res) => setTriage(res))
      .catch((e) => setError(String(e)))
      .finally(() => setBusy(false));
  };

  const runSchedule = () => {
    if (selectedMessageId === undefined) return;
    setBusy(true);
    setError(null);
    void aiProposeMeeting(selectedMessageId, durationMins, 5)
      .then((res) => setSchedule(res))
      .catch((e) => setError(String(e)))
      .finally(() => setBusy(false));
  };

  const handleApproval = (approvalId: string, decision: "deny" | "approve" | "always_allow") => {
    setBusy(true);
    setError(null);
    void decideApproval(approvalId, decision)
      .then(() => refreshAutomationState())
      .catch((e) => setError(String(e)))
      .finally(() => setBusy(false));
  };

  const handleCreateAutomation = () => {
    if (!newName.trim() || !newObjective.trim()) return;
    setBusy(true);
    setError(null);
    void saveAutomation({
      id: null,
      name: newName.trim(),
      enabled: false,
      triggerJson: JSON.stringify({ kind: "manual" }),
      objective: newObjective.trim(),
      allowedTools: ["mail_get_message", "mail_set_flags", "mail_move"],
      maxSteps: 8,
      providerProfile: null,
      approvalMode: "dry-run",
      templateId: null,
    })
      .then(() => {
        setNewName("");
        setNewObjective("");
        return refreshAutomationState();
      })
      .catch((e) => setError(String(e)))
      .finally(() => setBusy(false));
  };

  const handleRunAutomation = (autoId: number, dryRun: boolean) => {
    setBusy(true);
    setError(null);
    setNotice(null);
    void runAutomationNow(
      autoId,
      "manual",
      selectedMessageId !== undefined ? [selectedMessageId] : [],
      dryRun,
    )
      .then((r) => {
        setNotice(`Run #${String(r.id)}: ${r.state}`);
        return refreshAutomationState();
      })
      .catch((e) => setError(String(e)))
      .finally(() => setBusy(false));
  };

  return (
    <aside className="asst-panel" aria-label="AI Assistant">
      <div className="asst-hdr">
        <div className="asst-title">
          <Icon name="sparkles" size={14} />
          <strong>Assistant</strong>
        </div>
        <button type="button" className="btn" onClick={onClose} aria-label="Close Assistant">
          <Icon name="close" size={12} />
        </button>
      </div>

      {/* 10 §6: At-point-of-use privacy & egress disclosure */}
      <div className="asst-privacy">
        {!settings || !settings.enabled ? (
          <div className="asst-disabled">
            <span>AI is off by default (FR-7.2).</span>
            <button type="button" className="btn" onClick={onOpenSettings}>
              Enable in Settings
            </button>
          </div>
        ) : (
          <div className="asst-badge-row">
            <span className="asst-badge">{provenanceModel}</span>
            <span className={`asst-badge${provenanceRemote ? " remote" : ""}`}>
              {provenanceRemote ? "Leaves machine" : "On-device"}
            </span>
          </div>
        )}
      </div>

      <div className="asst-tabs" role="tablist">
        {(
          [
            ["summarise", "Summarise"],
            ["draft", "Draft"],
            ["extract", "Extract"],
            ["find", "Find"],
            ["triage", "Triage"],
            ["schedule", "Schedule"],
            ["automate", "Automate"],
            ["audit", "Audit"],
          ] as const
        ).map(([k, label]) => (
          <button
            key={k}
            type="button"
            role="tab"
            aria-selected={tab === k}
            className={`cal-view-btn${tab === k ? " active" : ""}`}
            onClick={() => {
              setTab(k);
              setError(null);
              setNotice(null);
            }}
          >
            {label}
          </button>
        ))}
      </div>

      {error && (
        <div className="imip-warn" role="alert">
          {error}
        </div>
      )}
      {notice && <div className="asst-sub">{notice}</div>}

      <div className="asst-body" role="tabpanel" aria-live="polite">
        {tab === "summarise" && (
          <>
            <button
              type="button"
              className="btn primary"
              disabled={busy || selectedMessageId === undefined}
              onClick={runSummarise}
            >
              {busy ? "Summarising…" : "Summarise Thread"}
            </button>
            {summary && (
              <div className="asst-card">
                <p>{summary.gist}</p>
                <ul className="asst-list">
                  {summary.bullets.map((b, idx) => (
                    <li key={idx}>
                      <button
                        type="button"
                        className="asst-bullet"
                        onClick={() => onSelectMessage(Number(b.messageId))}
                      >
                        [#{String(b.messageId)}] {b.text}
                      </button>
                    </li>
                  ))}
                </ul>
                {summary.openQuestions.length > 0 && (
                  <div className="asst-sub">
                    <strong>Open questions:</strong> {summary.openQuestions.join(" · ")}
                  </div>
                )}
                {summary.askedOfYou.length > 0 && (
                  <div className="asst-sub">
                    <strong>Asked of you:</strong> {summary.askedOfYou.join(" · ")}
                  </div>
                )}
              </div>
            )}
          </>
        )}

        {tab === "draft" && (
          <>
            <input
              type="text"
              className="cal-nl-input"
              placeholder="Reply intent (e.g. approve for next week)"
              value={intent}
              onChange={(e) => setIntent(e.target.value)}
            />
            <button
              type="button"
              className="btn primary"
              disabled={busy || selectedMessageId === undefined}
              onClick={runDraft}
            >
              {busy ? "Drafting…" : "Generate Draft (Never Auto-Sent)"}
            </button>
            {draft && (
              <div className="asst-card">
                <div>
                  <strong>Subject:</strong> {draft.subject}
                </div>
                <pre className="asst-pre">{draft.body}</pre>
              </div>
            )}
          </>
        )}

        {tab === "extract" && (
          <>
            <button
              type="button"
              className="btn primary"
              disabled={busy || selectedMessageId === undefined}
              onClick={runExtract}
            >
              {busy ? "Extracting…" : "Extract Action Items"}
            </button>
            {extract && (
              <div className="asst-card">
                <div>
                  <strong>Action items ({extract.actionItems.length})</strong>
                </div>
                <ul className="asst-list">
                  {extract.actionItems.map((it, i) => (
                    <li key={i}>
                      <button
                        type="button"
                        className="asst-bullet"
                        onClick={() => onSelectMessage(Number(it.messageId))}
                      >
                        [#{String(it.messageId)}] {it.text}
                      </button>
                    </li>
                  ))}
                </ul>
                {extract.dates.length > 0 && (
                  <div className="asst-sub">
                    <strong>Dates:</strong> {extract.dates.join(", ")}
                  </div>
                )}
                {extract.commitments.length > 0 && (
                  <div className="asst-sub">
                    <strong>Commitments:</strong> {extract.commitments.join(" · ")}
                  </div>
                )}
              </div>
            )}
          </>
        )}

        {tab === "find" && (
          <>
            <div className="srow">
              <input
                type="text"
                className="cal-nl-input"
                placeholder="Hybrid semantic search (works local-only)"
                value={findQuery}
                onChange={(e) => setFindQuery(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === "Enter") runSemanticFind();
                }}
              />
              <button type="button" className="btn" onClick={runSemanticFind}>
                Find
              </button>
            </div>
            <ul className="asst-list">
              {hits.map((h) => (
                <li key={String(h.messageId)} className="asst-card">
                  <button
                    type="button"
                    className="asst-bullet"
                    onClick={() => onSelectMessage(Number(h.messageId))}
                  >
                    <strong>{h.subject || "(No subject)"}</strong> — {h.sender}
                  </button>
                  <div className="asst-sub">{h.snippet}</div>
                  <div className="asst-badge-row">
                    {h.matchedLexical && <span className="asst-badge">lexical</span>}
                    {h.matchedSemantic && <span className="asst-badge">semantic</span>}
                  </div>
                </li>
              ))}
            </ul>
          </>
        )}

        {tab === "triage" && (
          <>
            <button
              type="button"
              className="btn primary"
              disabled={busy || selectedMessageId === undefined}
              onClick={runTriage}
            >
              {busy ? "Triaging…" : "Classify Selected Message"}
            </button>
            {triage && (
              <div className="asst-list">
                {triage.items.map((item) => (
                  <div key={String(item.messageId)} className="asst-card">
                    <div className="asst-badge-row">
                      <span className={`triage-badge ${item.urgency}`}>{item.urgency}</span>
                      <strong>{item.subject || "(No subject)"}</strong>
                    </div>
                    <div className="asst-sub">{item.reason}</div>
                    <div className="asst-sub">
                      <strong>Proposed:</strong> {item.proposedAction}
                    </div>
                  </div>
                ))}
              </div>
            )}
          </>
        )}

        {tab === "schedule" && (
          <>
            <div className="srow">
              <label className="slabel">Duration</label>
              <select
                value={durationMins}
                onChange={(e) => setDurationMins(Number(e.target.value))}
              >
                <option value={30}>30 min</option>
                <option value={45}>45 min</option>
                <option value={60}>60 min</option>
              </select>
              <button
                type="button"
                className="btn primary"
                disabled={busy || selectedMessageId === undefined}
                onClick={runSchedule}
              >
                {busy ? "Checking…" : "Propose Times"}
              </button>
            </div>
            {schedule && (
              <div className="asst-card">
                <strong>Available Free/Busy Slots ({schedule.slots.length})</strong>
                {schedule.slots.map((s, idx) => (
                  <div key={idx} className="slot-card">
                    {s.label}
                  </div>
                ))}
                <pre className="asst-pre">{schedule.draftInviteBody}</pre>
              </div>
            )}
          </>
        )}

        {tab === "automate" && (
          <>
            {approvals.map((c) => (
              <ApprovalCard key={c.id} card={c} busy={busy} onDecide={handleApproval} />
            ))}

            <div className="asst-card">
              <strong>New Automation (starts Dry-Run)</strong>
              <input
                type="text"
                className="cal-nl-input"
                placeholder="Name"
                value={newName}
                onChange={(e) => setNewName(e.target.value)}
              />
              <input
                type="text"
                className="cal-nl-input"
                placeholder="Objective (e.g. Move newsletters to Archive)"
                value={newObjective}
                onChange={(e) => setNewObjective(e.target.value)}
              />
              <button type="button" className="btn" disabled={busy} onClick={handleCreateAutomation}>
                Create
              </button>
            </div>

            {automations.map((a) => (
              <div key={String(a.id)} className="auto-card">
                <div className="asst-badge-row">
                  <strong>{a.name}</strong>
                  <span className="asst-badge">{a.enabled ? "Enabled" : "Disabled"}</span>
                  <span className="asst-badge">{a.approvalMode}</span>
                </div>
                <div className="asst-sub">{a.objective}</div>
                <div className="approval-actions">
                  <button
                    type="button"
                    className="btn primary"
                    disabled={busy}
                    onClick={() => handleRunAutomation(Number(a.id), true)}
                  >
                    Dry Run
                  </button>
                  <button
                    type="button"
                    className="btn"
                    disabled={busy}
                    onClick={() => handleRunAutomation(Number(a.id), false)}
                  >
                    Run
                  </button>
                  <button
                    type="button"
                    className="btn"
                    disabled={busy}
                    onClick={() => {
                      void saveAutomation({
                        id: Number(a.id),
                        name: a.name,
                        enabled: !a.enabled,
                        triggerJson: a.triggerJson,
                        objective: a.objective,
                        allowedTools: a.allowedTools,
                        maxSteps: Number(a.maxSteps),
                        providerProfile: a.providerProfile,
                        approvalMode: a.enabled ? "dry-run" : "confirm",
                        templateId: a.templateId,
                      }).then(() => refreshAutomationState());
                    }}
                  >
                    {a.enabled ? "Disable" : "Enable"}
                  </button>
                  <button
                    type="button"
                    className="btn"
                    disabled={busy}
                    onClick={() =>
                      void deleteAutomation(Number(a.id)).then(() => refreshAutomationState())
                    }
                  >
                    Delete
                  </button>
                </div>
              </div>
            ))}

            <div className="asst-card">
              <strong>Templates ({templates.length})</strong>
              {templates.map((t) => (
                <div key={t.id} className="auto-tpl-row">
                  <div>
                    <strong>{t.name}</strong>{" "}
                    <span className="asst-badge">{t.typicalCostLabel}</span>
                    <div className="asst-sub">{t.description}</div>
                  </div>
                  <button
                    type="button"
                    className="btn"
                    disabled={busy}
                    onClick={() => {
                      void installAutomationTemplate(t.id)
                        .then(() => refreshAutomationState())
                        .catch((e) => setError(String(e)));
                    }}
                  >
                    Install
                  </button>
                </div>
              ))}
            </div>

            {runs.length > 0 && (
              <div className="asst-card">
                <strong>Recent Runs</strong>
                {runs.map((r) => (
                  <div key={String(r.id)} className="audit-row">
                    <div className="asst-badge-row">
                      <span>#{String(r.id)} {r.automationName}</span>
                      <span className="asst-badge">{r.state}</span>
                    </div>
                    {r.summary && <div className="asst-sub">{r.summary}</div>}
                    {r.error && <div className="approval-warn">{r.error}</div>}
                    {r.dryRunActions.length > 0 && (
                      <ul className="asst-list">
                        {r.dryRunActions.map((d, i) => (
                          <li key={i} className="asst-sub">
                            {d.outcome}: {d.toolName} {d.argumentsJson}
                          </li>
                        ))}
                      </ul>
                    )}
                    {r.state === "succeeded" && r.dryRunActions.length === 0 && (
                      <button
                        type="button"
                        className="btn"
                        disabled={busy}
                        onClick={() => {
                          void undoAutomationRun(Number(r.id))
                            .then((rep) => {
                              setNotice(`Undid ${String(rep.undoneCount)} action(s)`);
                              return refreshAutomationState();
                            })
                            .catch((e) => setError(String(e)));
                        }}
                      >
                        Undo all
                      </button>
                    )}
                  </div>
                ))}
              </div>
            )}
          </>
        )}

        {tab === "audit" && (
          <>
            <div className="srow">
              <input
                type="text"
                className="cal-nl-input"
                placeholder="Filter by actor (e.g. automation:)"
                value={auditFilter}
                onChange={(e) => setAuditFilter(e.target.value)}
              />
              <button type="button" className="btn" onClick={() => void refreshAudit()}>
                Filter
              </button>
            </div>
            <div className="approval-actions">
              <button
                type="button"
                className="btn"
                onClick={() => void exportAuditLog("jsonl").then((txt) => setExportedAudit(txt))}
              >
                Export JSONL
              </button>
              <button
                type="button"
                className="btn"
                onClick={() => void exportAuditLog("csv").then((txt) => setExportedAudit(txt))}
              >
                Export CSV
              </button>
            </div>
            {exportedAudit !== null && (
              <pre className="approval-pre">{exportedAudit || "(empty audit log)"}</pre>
            )}
            <div className="asst-list">
              {auditRows.map((row) => (
                <div key={String(row.id)} className="audit-row">
                  <button
                    type="button"
                    className="asst-bullet"
                    aria-expanded={expandedAuditId === Number(row.id)}
                    onClick={() =>
                      setExpandedAuditId(
                        expandedAuditId === Number(row.id) ? null : Number(row.id),
                      )
                    }
                  >
                    <strong>{row.tool}</strong> · {row.actor} · [{row.approval}/{row.outcome}]
                  </button>
                  {expandedAuditId === Number(row.id) && (
                    <pre className="approval-pre">
                      {row.argumentsJson}
                      {row.detail ? `\n\n${row.detail}` : ""}
                      {row.model ? `\nModel: ${row.model}` : ""}
                    </pre>
                  )}
                </div>
              ))}
            </div>
          </>
        )}
      </div>
    </aside>
  );
}
