//! Bridge between `lm_mcp::server::McpServer` and Lamb Mail's SQLite store.

use lm_mcp::server::{McpBackend, PromptMessage, ToolOutput};
use lm_store::Store;
use rusqlite::{params, Connection};
use serde_json::{json, Value};

pub struct StoreMcpBackend<'a> {
    store: &'a Store,
}

impl<'a> StoreMcpBackend<'a> {
    pub fn new(store: &'a Store) -> Self {
        Self { store }
    }

    fn conn(&self) -> &Connection {
        self.store.conn()
    }

    fn log_audit(
        &self,
        tool: &str,
        args: &Value,
        approval: &str,
        outcome: &str,
        detail: Option<&str>,
    ) {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        let args_str = serde_json::to_string(args).unwrap_or_else(|_| "{}".into());
        let _ = self.conn().execute(
            "INSERT INTO audit_log (ts, actor, tool, arguments, approval, outcome, detail)
             VALUES (?1, 'mcp:server', ?2, ?3, ?4, ?5, ?6)",
            params![now, tool, args_str, approval, outcome, detail],
        );
    }
}

impl<'a> McpBackend for StoreMcpBackend<'a> {
    fn call_tool(&mut self, name: &str, args: Value) -> Result<ToolOutput, String> {
        let conn = self.conn();
        match name {
            "mail_search" => {
                let query = args
                    .get("query")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "mail_search requires string `query`".to_string())?;
                let limit = args
                    .get("limit")
                    .and_then(Value::as_i64)
                    .unwrap_or(20)
                    .clamp(1, 50);
                let page = crate::search::page(conn, query, limit, 0).map_err(|e| e.to_string())?;
                let rows: Vec<Value> = page
                    .page
                    .rows
                    .iter()
                    .map(|r| {
                        json!({
                            "id": r.id,
                            "subject": r.subject,
                            "sender": r.sender_display,
                            "date_received": r.date_received,
                            "preview": r.preview
                        })
                    })
                    .collect();
                let text = serde_json::to_string_pretty(&rows).unwrap_or_default();
                self.log_audit(name, &args, "not-required", "ok", None);
                Ok(ToolOutput {
                    text,
                    structured: Some(json!({ "total": page.page.total, "messages": rows })),
                })
            }
            "mail_list_mailboxes" => {
                let mut stmt = conn
                    .prepare("SELECT id, account_id, name, path, role, total_count, unread_count FROM mailboxes ORDER BY id")
                    .map_err(|e| e.to_string())?;
                let rows: Vec<Value> = stmt
                    .query_map([], |r| {
                        Ok(json!({
                            "id": r.get::<_, i64>(0)?,
                            "accountId": r.get::<_, i64>(1)?,
                            "name": r.get::<_, String>(2)?,
                            "path": r.get::<_, String>(3)?,
                            "role": r.get::<_, Option<String>>(4)?,
                            "total": r.get::<_, i64>(5)?,
                            "unread": r.get::<_, i64>(6)?
                        }))
                    })
                    .map_err(|e| e.to_string())?
                    .filter_map(Result::ok)
                    .collect();
                self.log_audit(name, &args, "not-required", "ok", None);
                Ok(ToolOutput {
                    text: serde_json::to_string_pretty(&rows).unwrap_or_default(),
                    structured: Some(json!({ "mailboxes": rows })),
                })
            }
            "mail_list_unread" => {
                let limit = args
                    .get("limit")
                    .and_then(Value::as_i64)
                    .unwrap_or(20)
                    .clamp(1, 50);
                let mut stmt = conn
                    .prepare(
                        "SELECT id, COALESCE(subject, ''), COALESCE(sender_display, ''), date_received
                           FROM messages WHERE (flags & 1) = 0 ORDER BY date_received DESC LIMIT ?1",
                    )
                    .map_err(|e| e.to_string())?;
                let rows: Vec<Value> = stmt
                    .query_map([limit], |r| {
                        Ok(json!({
                            "id": r.get::<_, i64>(0)?,
                            "subject": r.get::<_, String>(1)?,
                            "sender": r.get::<_, String>(2)?,
                            "dateReceived": r.get::<_, i64>(3)?
                        }))
                    })
                    .map_err(|e| e.to_string())?
                    .filter_map(Result::ok)
                    .collect();
                self.log_audit(name, &args, "not-required", "ok", None);
                Ok(ToolOutput {
                    text: serde_json::to_string_pretty(&rows).unwrap_or_default(),
                    structured: Some(json!({ "messages": rows })),
                })
            }
            "mail_get_message" | "mail_get_thread" => {
                let key = if name == "mail_get_message" {
                    "message_id"
                } else {
                    "thread_id"
                };
                let id = args
                    .get(key)
                    .and_then(Value::as_i64)
                    .ok_or_else(|| format!("{name} requires integer `{key}`"))?;
                let query = if name == "mail_get_message" {
                    "SELECT id, COALESCE(sender_display, ''), COALESCE(subject, ''), COALESCE(fts_body, preview, '') FROM messages WHERE id = ?1"
                } else {
                    "SELECT id, COALESCE(sender_display, ''), COALESCE(subject, ''), COALESCE(fts_body, preview, '') FROM messages WHERE thread_id = ?1 ORDER BY date_received ASC LIMIT 25"
                };
                let mut stmt = conn.prepare(query).map_err(|e| e.to_string())?;
                let rows: Vec<Value> = stmt
                    .query_map([id], |r| {
                        Ok(json!({
                            "id": r.get::<_, i64>(0)?,
                            "sender": r.get::<_, String>(1)?,
                            "subject": r.get::<_, String>(2)?,
                            "body": r.get::<_, String>(3)?
                        }))
                    })
                    .map_err(|e| e.to_string())?
                    .filter_map(Result::ok)
                    .collect();
                self.log_audit(name, &args, "not-required", "ok", None);
                Ok(ToolOutput {
                    text: serde_json::to_string_pretty(&rows).unwrap_or_default(),
                    structured: Some(json!({ "messages": rows })),
                })
            }
            "calendar_list" => {
                let cals = crate::calendar::list_calendars(conn).map_err(|e| e.to_string())?;
                self.log_audit(name, &args, "not-required", "ok", None);
                Ok(ToolOutput {
                    text: serde_json::to_string_pretty(&cals).unwrap_or_default(),
                    structured: Some(json!({ "calendars": cals })),
                })
            }
            "calendar_find_events" | "calendar_check_conflicts" => {
                let start = args
                    .get("start")
                    .and_then(Value::as_i64)
                    .ok_or_else(|| "requires integer `start`".to_string())?;
                let end = args
                    .get("end")
                    .and_then(Value::as_i64)
                    .ok_or_else(|| "requires integer `end`".to_string())?;
                let occs = crate::calendar::list_occurrences(conn, start, end)?;
                self.log_audit(name, &args, "not-required", "ok", None);
                Ok(ToolOutput {
                    text: serde_json::to_string_pretty(&occs).unwrap_or_default(),
                    structured: Some(json!({ "occurrences": occs })),
                })
            }
            "contacts_search" => {
                let q = args
                    .get("query")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs() as i64)
                    .unwrap_or(0);
                let hits = crate::contacts::suggest_recipients(conn, q, None, now, 20)
                    .map_err(|e| e.to_string())?;
                self.log_audit(name, &args, "not-required", "ok", None);
                Ok(ToolOutput {
                    text: serde_json::to_string_pretty(&hits).unwrap_or_default(),
                    structured: Some(json!({ "contacts": hits })),
                })
            }
            // Write tools require explicit UI confirmation per FR-9.4 / 08 §3.2.
            "mail_send"
            | "mail_create_draft"
            | "mail_move"
            | "mail_set_flags"
            | "mail_mark_read"
            | "mail_delete"
            | "mail_create_smart_mailbox"
            | "calendar_create_event"
            | "calendar_update_event"
            | "calendar_delete_event"
            | "calendar_respond_to_invitation" => {
                let detail = "write tool blocked pending explicit user approval in Lamb Mail UI";
                self.log_audit(name, &args, "denied", "error", Some(detail));
                Err(detail.into())
            }
            other => Err(format!("tool `{other}` is not implemented in this backend")),
        }
    }

    fn read_resource(&mut self, uri: &str) -> Result<String, String> {
        let conn = self.conn();
        if uri == "lmmail://accounts" {
            let mut stmt = conn
                .prepare("SELECT id, display_name, email, kind, enabled FROM accounts ORDER BY id")
                .map_err(|e| e.to_string())?;
            let list: Vec<Value> = stmt
                .query_map([], |r| {
                    Ok(json!({
                        "id": r.get::<_, i64>(0)?,
                        "displayName": r.get::<_, String>(1)?,
                        "email": r.get::<_, String>(2)?,
                        "kind": r.get::<_, String>(3)?,
                        "enabled": r.get::<_, i64>(4)? != 0
                    }))
                })
                .map_err(|e| e.to_string())?
                .filter_map(Result::ok)
                .collect();
            return Ok(serde_json::to_string_pretty(&list).unwrap_or_default());
        }
        if let Some(id_str) = uri.strip_prefix("lmmail://message/") {
            let id: i64 = id_str
                .parse()
                .map_err(|_| "invalid message id".to_string())?;
            let text: String = conn
                .query_row(
                    "SELECT COALESCE(subject, '') || '\n\n' || COALESCE(fts_body, preview, '') FROM messages WHERE id = ?1",
                    [id],
                    |r| r.get(0),
                )
                .map_err(|_| "message not found".to_string())?;
            return Ok(text);
        }
        Err(format!("unknown resource URI `{uri}`"))
    }

    fn get_prompt(
        &mut self,
        name: &str,
        args: &serde_json::Map<String, Value>,
    ) -> Result<Vec<PromptMessage>, String> {
        Ok(vec![PromptMessage {
            role: "user".into(),
            text: format!("Execute Lamb Mail prompt `{name}` with args: {args:?}"),
        }])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lm_mcp::protocol::{JsonRpcResponse, LATEST_VERSION};
    use lm_mcp::server::McpServer;

    #[test]
    fn mcp_bridge_serves_initialize_tools_and_resources_over_real_store() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("store.db")).unwrap();
        let mut srv = McpServer::new(StoreMcpBackend::new(&store));

        let init = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": LATEST_VERSION,
                "capabilities": {},
                "clientInfo": { "name": "test", "version": "1.0" }
            }
        })
        .to_string();
        assert!(srv.handle_raw(&init).is_some());
        assert!(srv
            .handle_raw(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#)
            .is_none());

        let cal_resp_raw = srv
            .handle_raw(
                r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"calendar_list","arguments":{}}}"#,
            )
            .unwrap();
        let cal_resp: JsonRpcResponse = serde_json::from_str(&cal_resp_raw).unwrap();
        assert_eq!(cal_resp.result.unwrap()["isError"], false);

        // Write tools require confirmation and write an append-only audit_log row
        let write_raw = srv
            .handle_raw(
                r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"mail_send","arguments":{"to":["a@b.test"],"subject":"x","body":"y"}}}"#,
            )
            .unwrap();
        let write_resp: JsonRpcResponse = serde_json::from_str(&write_raw).unwrap();
        assert_eq!(write_resp.result.unwrap()["isError"], true);

        let audit_count: i64 = store
            .conn()
            .query_row("SELECT COUNT(*) FROM audit_log", [], |r| r.get(0))
            .unwrap();
        assert_eq!(audit_count, 2);

        let res_raw = srv
            .handle_raw(r#"{"jsonrpc":"2.0","id":4,"method":"resources/read","params":{"uri":"lmmail://accounts"}}"#)
            .unwrap();
        let res_resp: JsonRpcResponse = serde_json::from_str(&res_raw).unwrap();
        assert!(res_resp.error.is_none());
    }
}
