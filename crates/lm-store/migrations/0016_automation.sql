-- 0016 — Agentic automations, bounded runs, and persistent approval cards (06 §3.7, 09 §§3–7, FR-9.3–FR-9.7).

CREATE TABLE automations (
  id                INTEGER PRIMARY KEY,
  name              TEXT    NOT NULL,
  enabled           INTEGER NOT NULL DEFAULT 0,     -- opt-in
  trigger           TEXT    NOT NULL,               -- JSON: {kind: 'mail'|'schedule'|'manual'|'rule_action', ...}
  objective         TEXT    NOT NULL,
  allowed_tools     TEXT    NOT NULL,               -- JSON array of tool names
  max_steps         INTEGER NOT NULL DEFAULT 8,
  provider_profile  TEXT,
  approval_mode     TEXT    NOT NULL DEFAULT 'dry-run', -- 'auto'|'confirm'|'dry-run'
  template_id       TEXT,
  created_at        INTEGER NOT NULL
);

CREATE TABLE automation_runs (
  id                INTEGER PRIMARY KEY,
  automation_id     INTEGER REFERENCES automations(id) ON DELETE SET NULL,
  trigger_detail    TEXT    NOT NULL,
  started_at        INTEGER NOT NULL,
  finished_at       INTEGER,
  state             TEXT    NOT NULL,               -- 'running'|'awaiting_approval'|'succeeded'|'failed'|'denied'|'cancelled'
  steps             INTEGER NOT NULL DEFAULT 0,
  input_tokens      INTEGER NOT NULL DEFAULT 0,
  output_tokens     INTEGER NOT NULL DEFAULT 0,
  cost_micros       INTEGER NOT NULL DEFAULT 0,
  dry_run_actions   TEXT    NOT NULL DEFAULT '[]',
  summary           TEXT,
  error             TEXT
);
CREATE INDEX idx_runs_automation ON automation_runs(automation_id, started_at DESC);

CREATE TABLE pending_approvals (
  id                TEXT    PRIMARY KEY,
  run_id            INTEGER NOT NULL REFERENCES automation_runs(id) ON DELETE CASCADE,
  automation_id     INTEGER REFERENCES automations(id) ON DELETE SET NULL,
  automation_name   TEXT    NOT NULL,
  server_name       TEXT    NOT NULL,
  tool_name         TEXT    NOT NULL,
  arguments         TEXT    NOT NULL,               -- full raw JSON arguments (09 §4.1)
  irreversible      INTEGER NOT NULL,
  tainted           INTEGER NOT NULL,
  state             TEXT    NOT NULL DEFAULT 'pending', -- 'pending'|'approved'|'denied'|'expired'
  created_at        INTEGER NOT NULL,
  expires_at        INTEGER NOT NULL,
  decided_at        INTEGER,
  model             TEXT
);
CREATE INDEX idx_approvals_pending ON pending_approvals(state, expires_at);
