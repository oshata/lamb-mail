//! Deterministic rules engine — FR-9.1, FR-9.2, and 04 §9.

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::imap_ops::{self, ActionOutcome};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ts_rs::TS)]
#[ts(export, export_to = "../../../apps/ui-next/src/ipc/")]
#[serde(rename_all = "camelCase")]
pub enum MatchMode {
    All,
    Any,
}

impl MatchMode {
    fn as_str(self) -> &'static str {
        match self {
            MatchMode::All => "all",
            MatchMode::Any => "any",
        }
    }

    fn parse(raw: &str) -> Self {
        match raw {
            "any" => MatchMode::Any,
            _ => MatchMode::All,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ts_rs::TS)]
#[ts(export, export_to = "../../../apps/ui-next/src/ipc/")]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum RuleCondition {
    From { value: String },
    To { value: String },
    Cc { value: String },
    Subject { value: String },
    BodyContains { value: String },
    HeaderMatches { name: String, value: String },
    HasAttachment,
    Account { account_id: i64 },
    Mailbox { mailbox_id: i64 },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ts_rs::TS)]
#[ts(export, export_to = "../../../apps/ui-next/src/ipc/")]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum RuleAction {
    MoveTo { mailbox_id: i64 },
    Delete,
    MarkRead,
    MarkUnread,
    Flag,
    MarkJunk,
    RunAutomation { automation_id: i64 },
    StopEvaluating,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ts_rs::TS)]
#[ts(export, export_to = "../../../apps/ui-next/src/ipc/")]
#[serde(rename_all = "camelCase")]
pub struct Rule {
    pub id: i64,
    pub name: String,
    pub enabled: bool,
    pub sort_order: i32,
    pub match_mode: MatchMode,
    pub conditions: Vec<RuleCondition>,
    pub actions: Vec<RuleAction>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ts_rs::TS)]
#[ts(export, export_to = "../../../apps/ui-next/src/ipc/")]
#[serde(rename_all = "camelCase")]
pub struct RuleInput {
    pub id: Option<i64>,
    pub name: String,
    pub enabled: bool,
    pub sort_order: i32,
    pub match_mode: MatchMode,
    pub conditions: Vec<RuleCondition>,
    pub actions: Vec<RuleAction>,
}

#[derive(Debug, Clone, Default)]
pub struct MessageFacts {
    pub account_id: i64,
    pub mailbox_id: i64,
    pub from: String,
    pub to: String,
    pub cc: String,
    pub subject: String,
    pub body: String,
    pub has_attachments: bool,
    pub raw_headers: Vec<(String, String)>,
}

pub fn list_rules(conn: &Connection) -> Result<Vec<Rule>, String> {
    let mut stmt = conn
        .prepare(
            "SELECT id, name, enabled, sort_order, match_mode, conditions, actions
               FROM rules
              ORDER BY sort_order ASC, id ASC",
        )
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([], |r| {
            let cond_raw: String = r.get(5)?;
            let act_raw: String = r.get(6)?;
            let mode_raw: String = r.get(4)?;
            Ok(Rule {
                id: r.get(0)?,
                name: r.get(1)?,
                enabled: r.get::<_, i64>(2)? != 0,
                sort_order: r.get(3)?,
                match_mode: MatchMode::parse(&mode_raw),
                conditions: serde_json::from_str(&cond_raw).unwrap_or_default(),
                actions: serde_json::from_str(&act_raw).unwrap_or_default(),
            })
        })
        .map_err(|e| e.to_string())?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())
}

pub fn save_rule(conn: &Connection, input: &RuleInput) -> Result<i64, String> {
    let name = input.name.trim();
    if name.is_empty() {
        return Err("rule name cannot be empty".into());
    }
    let conds = serde_json::to_string(&input.conditions).map_err(|e| e.to_string())?;
    let acts = serde_json::to_string(&input.actions).map_err(|e| e.to_string())?;
    let enabled = i64::from(input.enabled);
    let mode = input.match_mode.as_str();

    if let Some(id) = input.id {
        let n = conn
            .execute(
                "UPDATE rules
                    SET name = ?2,
                        enabled = ?3,
                        sort_order = ?4,
                        match_mode = ?5,
                        conditions = ?6,
                        actions = ?7
                  WHERE id = ?1",
                params![id, name, enabled, input.sort_order, mode, conds, acts],
            )
            .map_err(|e| e.to_string())?;
        if n == 1 {
            return Ok(id);
        }
    }

    conn.execute(
        "INSERT INTO rules (name, enabled, sort_order, match_mode, conditions, actions)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![name, enabled, input.sort_order, mode, conds, acts],
    )
    .map_err(|e| e.to_string())?;
    Ok(conn.last_insert_rowid())
}

pub fn delete_rule(conn: &Connection, rule_id: i64) -> Result<bool, String> {
    let n = conn
        .execute("DELETE FROM rules WHERE id = ?1", [rule_id])
        .map_err(|e| e.to_string())?;
    Ok(n > 0)
}

fn contains_ci(haystack: &str, needle: &str) -> bool {
    let n = needle.trim();
    !n.is_empty()
        && haystack
            .to_ascii_lowercase()
            .contains(&n.to_ascii_lowercase())
}

pub fn evaluate_rule(rule: &Rule, facts: &MessageFacts) -> bool {
    if rule.conditions.is_empty() {
        return false;
    }
    let check = |c: &RuleCondition| match c {
        RuleCondition::From { value } => contains_ci(&facts.from, value),
        RuleCondition::To { value } => contains_ci(&facts.to, value),
        RuleCondition::Cc { value } => contains_ci(&facts.cc, value),
        RuleCondition::Subject { value } => contains_ci(&facts.subject, value),
        RuleCondition::BodyContains { value } => contains_ci(&facts.body, value),
        RuleCondition::HeaderMatches { name, value } => {
            facts.raw_headers.iter().any(|(hname, hval)| {
                hname.eq_ignore_ascii_case(name.trim()) && contains_ci(hval, value)
            })
        }
        RuleCondition::HasAttachment => facts.has_attachments,
        RuleCondition::Account { account_id } => facts.account_id == *account_id,
        RuleCondition::Mailbox { mailbox_id } => facts.mailbox_id == *mailbox_id,
    };
    match rule.match_mode {
        MatchMode::All => rule.conditions.iter().all(check),
        MatchMode::Any => rule.conditions.iter().any(check),
    }
}

pub fn load_facts(
    conn: &Connection,
    blobs: &lm_blob::Blobs,
    message_id: i64,
    mailbox_id: i64,
) -> Result<Option<MessageFacts>, String> {
    let row = conn
        .query_row(
            "SELECT account_id, sender_name, sender_addr, to_addrs, cc_addrs,
                    subject, COALESCE(fts_body, preview, ''), has_attachments, raw_blob
               FROM messages
              WHERE id = ?1",
            [message_id],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, Option<String>>(4)?,
                    r.get::<_, Option<String>>(5)?,
                    r.get::<_, String>(6)?,
                    r.get::<_, i64>(7)? != 0,
                    r.get::<_, Option<String>>(8)?,
                ))
            },
        )
        .optional()
        .map_err(|e| e.to_string())?;

    let Some((
        account_id,
        sender_name,
        sender_addr,
        to_addrs,
        cc_addrs,
        subject,
        body,
        has_attachments,
        raw_blob,
    )) = row
    else {
        return Ok(None);
    };

    let from = match (sender_name, sender_addr) {
        (Some(n), Some(a)) if !n.is_empty() => format!("{n} <{a}>"),
        (_, Some(a)) => a,
        (Some(n), None) => n,
        (None, None) => String::new(),
    };

    let raw_headers = raw_blob
        .and_then(|h| blobs.get(&h).ok())
        .map(|bytes| {
            lm_mime::parse_headers(&bytes, lm_mime::Limits::default())
                .headers
                .into_iter()
                .map(|h| {
                    let (decoded, _) = lm_mime::decode_words(&h.value);
                    (h.name, decoded)
                })
                .collect()
        })
        .unwrap_or_default();

    Ok(Some(MessageFacts {
        account_id,
        mailbox_id,
        from,
        to: to_addrs.unwrap_or_default(),
        cc: cc_addrs.unwrap_or_default(),
        subject: subject.unwrap_or_default(),
        body,
        has_attachments,
        raw_headers,
    }))
}

fn push_outcome(out: &mut Vec<(i64, i64)>, outcome: ActionOutcome) {
    if let ActionOutcome::Queued {
        account_id,
        mailbox_id,
        ..
    } = outcome
    {
        let pair = (account_id, mailbox_id);
        if !out.contains(&pair) {
            out.push(pair);
        }
    }
}

/// Apply all enabled rules in priority order to `message_id` in `mailbox_id`.
/// Returns queued `(account_id, mailbox_id)` pairs to notify.
pub fn apply_rules_to_message(
    conn: &Connection,
    blobs: &lm_blob::Blobs,
    message_id: i64,
    mailbox_id: i64,
    now: i64,
) -> Result<Vec<(i64, i64)>, String> {
    let rules = list_rules(conn)?;
    if !rules.iter().any(|r| r.enabled) {
        return Ok(Vec::new());
    }
    let Some(facts) = load_facts(conn, blobs, message_id, mailbox_id)? else {
        return Ok(Vec::new());
    };

    let mut notify = Vec::new();
    let mut current_mailbox = Some(mailbox_id);
    let mut stop = false;

    for rule in rules {
        if !rule.enabled {
            continue;
        }
        let Some(mb) = current_mailbox else {
            break;
        };
        let mut scoped_facts = facts.clone();
        scoped_facts.mailbox_id = mb;
        if !evaluate_rule(&rule, &scoped_facts) {
            continue;
        }

        for action in &rule.actions {
            let Some(active_mb) = current_mailbox else {
                break;
            };
            match action {
                RuleAction::MoveTo { mailbox_id: dest } => {
                    if let Ok(outcome) =
                        imap_ops::move_message_to(conn, message_id, Some(active_mb), *dest, now)
                    {
                        push_outcome(&mut notify, outcome);
                        current_mailbox = Some(*dest);
                    }
                }
                RuleAction::Delete => {
                    let outcome = imap_ops::delete_message(conn, message_id, Some(active_mb), now)
                        .map_err(|e| e.to_string())?;
                    push_outcome(&mut notify, outcome);
                    current_mailbox = conn
                        .query_row(
                            "SELECT mailbox_id FROM message_mailboxes WHERE message_id = ?1 LIMIT 1",
                            [message_id],
                            |r| r.get(0),
                        )
                        .optional()
                        .map_err(|e| e.to_string())?;
                }
                RuleAction::MarkRead => {
                    let outcome = imap_ops::set_message_flags(
                        conn,
                        message_id,
                        Some(active_mb),
                        Some(true),
                        None,
                        now,
                    )
                    .map_err(|e| e.to_string())?;
                    push_outcome(&mut notify, outcome);
                }
                RuleAction::MarkUnread => {
                    let outcome = imap_ops::set_message_flags(
                        conn,
                        message_id,
                        Some(active_mb),
                        Some(false),
                        None,
                        now,
                    )
                    .map_err(|e| e.to_string())?;
                    push_outcome(&mut notify, outcome);
                }
                RuleAction::Flag => {
                    let outcome = imap_ops::set_message_flags(
                        conn,
                        message_id,
                        Some(active_mb),
                        None,
                        Some(true),
                        now,
                    )
                    .map_err(|e| e.to_string())?;
                    push_outcome(&mut notify, outcome);
                }
                RuleAction::MarkJunk => {
                    if let Ok(outcome) =
                        imap_ops::mark_junk_message(conn, message_id, Some(active_mb), true, now)
                    {
                        push_outcome(&mut notify, outcome);
                        current_mailbox = conn
                            .query_row(
                                "SELECT mailbox_id FROM message_mailboxes WHERE message_id = ?1 LIMIT 1",
                                [message_id],
                                |r| r.get(0),
                            )
                            .optional()
                            .map_err(|e| e.to_string())?;
                    }
                }
                RuleAction::RunAutomation { automation_id } => {
                    let _ = crate::automation::enqueue_rule_triggered_run(
                        conn,
                        *automation_id,
                        message_id,
                        now,
                    );
                }
                RuleAction::StopEvaluating => {
                    stop = true;
                    break;
                }
            }
        }

        if stop || current_mailbox.is_none() {
            break;
        }
    }

    Ok(notify)
}

#[cfg(test)]
mod tests {
    use super::*;
    use lm_store::Store;
    use tempfile::TempDir;

    const NOW: i64 = 1_788_500_000;

    fn seed() -> (TempDir, Store, lm_blob::Blobs) {
        let dir = TempDir::new().expect("tempdir");
        let store = Store::open(dir.path().join("store.db")).expect("open");
        let blobs = lm_blob::Blobs::open(dir.path().join("blobs")).expect("blobs");
        store
            .conn()
            .execute_batch(
                "INSERT INTO accounts (id, uuid, display_name, email, kind, protocol_config,
                    secret_handle, sync_policy, state, created_at, updated_at)
                 VALUES (1, 'u1', 'Me', 'me@e.test', 'imap', '{}', 'h', '{}', '{}', 0, 0);
                 INSERT INTO mailboxes (id, account_id, name, path, role, delimiter) VALUES
                   (1, 1, 'INBOX', 'INBOX', 'inbox', '/'),
                   (2, 1, 'News', 'News', NULL, '/'),
                   (3, 1, 'Trash', 'Trash', 'trash', '/');
                 INSERT INTO threads (id, root_message_id, base_subject, message_count, unread_count, has_flagged, participants, last_date)
                 VALUES (1, 1, 'newsletter', 1, 1, 0, '[]', 100);
                 INSERT INTO messages
                   (id, account_id, thread_id, subject, base_subject, sender_display, sender_name, sender_addr,
                    to_addrs, date_received, size_bytes, flags, has_attachments, preview, body_state,
                    created_at, updated_at, fts_body)
                 VALUES
                   (1, 1, 1, 'Weekly Receipt', 'weekly receipt', 'Store', 'Store', 'receipts@shop.test',
                    '[{\"name\":\"Me\",\"addr\":\"me@e.test\"}]', 100, 200, 0, 0, 'Your receipt is ready', 'full',
                    0, 0, 'Your receipt is ready');
                 INSERT INTO message_mailboxes (message_id, mailbox_id, date_received, sender_display)
                 VALUES (1, 1, 100, 'Store');
                 INSERT INTO message_remote_ids (message_id, mailbox_id, uid) VALUES (1, 1, 77);",
            )
            .expect("seed");
        (dir, store, blobs)
    }

    #[test]
    fn rule_crud_and_all_any_evaluation() {
        let (_d, store, _blobs) = seed();
        let conn = store.conn();

        let id = save_rule(
            conn,
            &RuleInput {
                id: None,
                name: "Receipts".into(),
                enabled: true,
                sort_order: 1,
                match_mode: MatchMode::All,
                conditions: vec![
                    RuleCondition::From {
                        value: "shop.test".into(),
                    },
                    RuleCondition::Subject {
                        value: "receipt".into(),
                    },
                ],
                actions: vec![RuleAction::Flag],
            },
        )
        .expect("save rule");

        let rules = list_rules(conn).expect("list");
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].id, id);

        let facts = MessageFacts {
            account_id: 1,
            mailbox_id: 1,
            from: "receipts@shop.test".into(),
            subject: "Weekly Receipt".into(),
            ..Default::default()
        };
        assert!(evaluate_rule(&rules[0], &facts));

        let mismatch = MessageFacts {
            from: "other@example.test".into(),
            ..facts.clone()
        };
        assert!(!evaluate_rule(&rules[0], &mismatch));

        let any_rule = Rule {
            match_mode: MatchMode::Any,
            ..rules[0].clone()
        };
        assert!(evaluate_rule(&any_rule, &mismatch));

        assert!(delete_rule(conn, id).expect("delete"));
        assert!(list_rules(conn).expect("list").is_empty());
    }

    #[test]
    fn stop_evaluating_halts_subsequent_rules() {
        let (_d, store, blobs) = seed();
        let conn = store.conn();

        save_rule(
            conn,
            &RuleInput {
                id: None,
                name: "Rule 1 mark read and stop".into(),
                enabled: true,
                sort_order: 1,
                match_mode: MatchMode::All,
                conditions: vec![RuleCondition::Subject {
                    value: "Receipt".into(),
                }],
                actions: vec![RuleAction::MarkRead, RuleAction::StopEvaluating],
            },
        )
        .expect("rule 1");

        save_rule(
            conn,
            &RuleInput {
                id: None,
                name: "Rule 2 flag".into(),
                enabled: true,
                sort_order: 2,
                match_mode: MatchMode::All,
                conditions: vec![RuleCondition::Subject {
                    value: "Receipt".into(),
                }],
                actions: vec![RuleAction::Flag],
            },
        )
        .expect("rule 2");

        apply_rules_to_message(conn, &blobs, 1, 1, NOW).expect("apply");
        let flags: i64 = conn
            .query_row("SELECT flags FROM messages WHERE id = 1", [], |r| r.get(0))
            .expect("flags");
        assert_ne!(flags & 1, 0, "rule 1 should mark message read");
        assert_eq!(
            flags & 4,
            0,
            "StopEvaluating must prevent later rules from running"
        );
    }

    #[test]
    fn rule_actions_move_mark_read_and_flag() {
        let (_d, store, blobs) = seed();
        let conn = store.conn();

        save_rule(
            conn,
            &RuleInput {
                id: None,
                name: "File News".into(),
                enabled: true,
                sort_order: 1,
                match_mode: MatchMode::All,
                conditions: vec![RuleCondition::BodyContains {
                    value: "receipt is ready".into(),
                }],
                actions: vec![
                    RuleAction::MarkRead,
                    RuleAction::Flag,
                    RuleAction::MoveTo { mailbox_id: 2 },
                ],
            },
        )
        .expect("save rule");

        let notify = apply_rules_to_message(conn, &blobs, 1, 1, NOW).expect("apply");
        assert!(!notify.is_empty());

        let mb_id: i64 = conn
            .query_row(
                "SELECT mailbox_id FROM message_mailboxes WHERE message_id = 1",
                [],
                |r| r.get(0),
            )
            .expect("moved mailbox");
        assert_eq!(mb_id, 2);

        let flags: i64 = conn
            .query_row("SELECT flags FROM messages WHERE id = 1", [], |r| r.get(0))
            .expect("flags");
        assert_ne!(flags & 1, 0);
        assert_ne!(flags & 4, 0);
    }
}
