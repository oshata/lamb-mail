-- 0015 — LLM providers, usage accounting, MCP servers/permissions, audit log,
-- local semantic embeddings, and opt-in AI settings (06 §3.7, §3.9, FR-7, FR-8, FR-9.5).

CREATE TABLE provider_profiles (
  id                INTEGER PRIMARY KEY,
  name              TEXT NOT NULL UNIQUE,
  kind              TEXT NOT NULL,        -- 'anthropic'|'openai-compatible'|'local'
  config            TEXT NOT NULL,        -- JSON: model id, base url, params (no secrets)
  secret_handle     TEXT,
  is_default        INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE llm_usage (
  id                INTEGER PRIMARY KEY,
  ts                INTEGER NOT NULL,
  profile_id        INTEGER REFERENCES provider_profiles(id) ON DELETE SET NULL,
  feature           TEXT NOT NULL,
  model             TEXT NOT NULL,
  input_tokens      INTEGER NOT NULL,
  output_tokens     INTEGER NOT NULL,
  cached_tokens     INTEGER NOT NULL DEFAULT 0,
  cost_micros       INTEGER NOT NULL DEFAULT 0,
  latency_ms        INTEGER,
  outcome           TEXT NOT NULL         -- 'ok'|'cancelled'|'error'|'refused'
);
CREATE INDEX idx_usage_ts ON llm_usage(ts DESC);

CREATE TABLE mcp_servers (
  id                INTEGER PRIMARY KEY,
  name              TEXT NOT NULL UNIQUE,
  transport         TEXT NOT NULL,        -- 'stdio'|'http'
  config            TEXT NOT NULL,        -- JSON: command+args+env (@secret: only), or url
  secret_handle     TEXT,
  enabled           INTEGER NOT NULL DEFAULT 0,
  protocol_version  TEXT,
  capabilities      TEXT,
  state             TEXT NOT NULL,        -- 'stopped'|'starting'|'ready'|'error'|'quarantined'
  last_error        TEXT
);

CREATE TABLE mcp_tool_permissions (
  server_name       TEXT NOT NULL,
  tool_name         TEXT NOT NULL,
  mode              TEXT NOT NULL,        -- 'auto'|'confirm'|'never'
  set_by            TEXT NOT NULL,        -- 'default'|'user'|'policy'
  updated_at        INTEGER NOT NULL,
  PRIMARY KEY (server_name, tool_name)
);

CREATE TABLE audit_log (
  id                INTEGER PRIMARY KEY,
  ts                INTEGER NOT NULL,
  run_id            INTEGER,
  actor             TEXT NOT NULL,        -- 'user'|'rule:<id>'|'automation:<id>'|'mcp:<server>'
  tool              TEXT NOT NULL,
  arguments         TEXT NOT NULL,
  approval          TEXT NOT NULL,        -- 'auto'|'approved'|'denied'|'not-required'
  outcome           TEXT NOT NULL,        -- 'ok'|'error'
  detail            TEXT,
  undo_token        TEXT,
  model             TEXT
);
CREATE INDEX idx_audit_ts ON audit_log(ts DESC);

CREATE TABLE message_embeddings (
  message_id        INTEGER PRIMARY KEY REFERENCES messages(id) ON DELETE CASCADE,
  model             TEXT NOT NULL,
  dim               INTEGER NOT NULL,
  vector            BLOB NOT NULL,
  updated_at        INTEGER NOT NULL
);

CREATE TABLE ai_settings (
  id                INTEGER PRIMARY KEY CHECK (id = 1),
  enabled           INTEGER NOT NULL DEFAULT 0,
  egress_mode       TEXT NOT NULL DEFAULT 'configured',
  monthly_cap_micros INTEGER,
  feature_flags     TEXT NOT NULL DEFAULT '{}'
);
INSERT OR IGNORE INTO ai_settings (id, enabled, egress_mode, feature_flags)
VALUES (1, 0, 'configured', '{}');
