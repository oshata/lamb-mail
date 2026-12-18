use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutomationTemplate {
    pub id: String,
    pub name: String,
    pub description: String,
    pub reads_summary: String,
    pub actions_summary: String,
    pub trigger_kind: String,
    pub trigger_json: String,
    pub objective: String,
    pub allowed_tools: Vec<String>,
    pub typical_cost_label: String,
    pub estimated_cost_micros: i64,
}

/// All 6 shipped automation templates from `docs/09-automation.md` §8 (opt-in, disabled by default).
pub fn shipped_templates() -> Vec<AutomationTemplate> {
    vec![
        AutomationTemplate {
            id: "triage".into(),
            name: "Triage".into(),
            description: "Classify inbound mail urgency and file or flag messages conservatively."
                .into(),
            reads_summary: "New message headers, thread messages, mailbox list".into(),
            actions_summary: "Can set flags and move messages (writes require approval when tainted)".into(),
            trigger_kind: "mail".into(),
            trigger_json: serde_json::json!({ "kind": "mail", "predicate": "in:inbox" })
                .to_string(),
            objective: "Classify incoming inbox messages as urgent, normal, low, or newsletter; flag urgent items and propose filing.".into(),
            allowed_tools: vec![
                "mail_get_thread".into(),
                "mail_get_message".into(),
                "mail_list_mailboxes".into(),
                "mail_set_flags".into(),
                "mail_move".into(),
            ],
            typical_cost_label: "~$0.002/message".into(),
            estimated_cost_micros: 2_000,
        },
        AutomationTemplate {
            id: "meeting_scheduler".into(),
            name: "Meeting scheduler".into(),
            description: "Propose conflict-free meeting slots from local free/busy and draft an invite.".into(),
            reads_summary: "Selected thread and local calendar availability".into(),
            actions_summary: "Can create calendar events and propose outbound invites (always confirms send)".into(),
            trigger_kind: "manual".into(),
            trigger_json: serde_json::json!({ "kind": "manual" }).to_string(),
            objective: "Inspect the selected thread, find open slots on local calendars, propose an event, and draft the reply.".into(),
            allowed_tools: vec![
                "mail_get_thread".into(),
                "calendar_list".into(),
                "calendar_find_events".into(),
                "calendar_check_conflicts".into(),
                "calendar_create_event".into(),
                "mail_send".into(),
            ],
            typical_cost_label: "~$0.05/run".into(),
            estimated_cost_micros: 50_000,
        },
        AutomationTemplate {
            id: "weekly_review".into(),
            name: "Weekly review".into(),
            description: "Generate a read-only Sunday digest of unread priorities and upcoming events.".into(),
            reads_summary: "Recent unread messages, active threads, next week's calendar".into(),
            actions_summary: "Read-only summary; modifies nothing".into(),
            trigger_kind: "schedule".into(),
            trigger_json: serde_json::json!({ "kind": "schedule", "cron": "0 18 * * 0" }).to_string(),
            objective: "Produce a concise weekly review of unread urgent threads and next week's calendar.".into(),
            allowed_tools: vec![
                "mail_search".into(),
                "mail_list_unread".into(),
                "mail_get_thread".into(),
                "calendar_find_events".into(),
            ],
            typical_cost_label: "~$0.10/run".into(),
            estimated_cost_micros: 100_000,
        },
        AutomationTemplate {
            id: "newsletter_filing".into(),
            name: "Newsletter filing".into(),
            description: "Move matching newsletters and mailing-list updates out of Inbox.".into(),
            reads_summary: "Matching message metadata and mailbox list".into(),
            actions_summary: "Moves matching messages to a target folder".into(),
            trigger_kind: "mail".into(),
            trigger_json: serde_json::json!({ "kind": "mail", "predicate": "list:* OR unsubscribe" })
                .to_string(),
            objective: "Identify bulk newsletters matching the predicate and move them to the Newsletters mailbox.".into(),
            allowed_tools: vec![
                "mail_get_message".into(),
                "mail_list_mailboxes".into(),
                "mail_move".into(),
            ],
            typical_cost_label: "~$0.001/message".into(),
            estimated_cost_micros: 1_000,
        },
        AutomationTemplate {
            id: "follow_up_detector".into(),
            name: "Follow-up detector".into(),
            description: "Spot unanswered sent questions each morning and prepare local follow-up drafts.".into(),
            reads_summary: "Recent sent and thread history".into(),
            actions_summary: "Creates local drafts only; never sends".into(),
            trigger_kind: "schedule".into(),
            trigger_json: serde_json::json!({ "kind": "schedule", "cron": "0 9 * * *" }).to_string(),
            objective: "Find recent threads awaiting a response and create a local follow-up draft for review.".into(),
            allowed_tools: vec![
                "mail_search".into(),
                "mail_get_thread".into(),
                "mail_create_draft".into(),
            ],
            typical_cost_label: "~$0.05/run".into(),
            estimated_cost_micros: 50_000,
        },
        AutomationTemplate {
            id: "invoice_extraction".into(),
            name: "Invoice extraction".into(),
            description: "Extract amounts, due dates, and vendor references from incoming invoices.".into(),
            reads_summary: "Messages with attachments matching invoice criteria".into(),
            actions_summary: "Flags processed invoice messages and summarizes fields".into(),
            trigger_kind: "mail".into(),
            trigger_json: serde_json::json!({ "kind": "mail", "predicate": "has:attachment invoice" })
                .to_string(),
            objective: "Extract invoice vendor, total, and due date and flag the message for bookkeeping.".into(),
            allowed_tools: vec![
                "mail_get_message".into(),
                "mail_set_flags".into(),
            ],
            typical_cost_label: "~$0.01/message".into(),
            estimated_cost_micros: 10_000,
        },
    ]
}

/// 09 §8: Recompute estimated cost from actual `llm_usage` runs once >= 3 observations exist.
pub fn recompute_cost_micros(default_micros: i64, observed_runs: &[i64]) -> (i64, bool) {
    if observed_runs.len() < 3 {
        return (default_micros, false);
    }
    let sum: i128 = observed_runs.iter().map(|&v| i128::from(v.max(0))).sum();
    let avg = (sum / (observed_runs.len() as i128)) as i64;
    (avg, true)
}
