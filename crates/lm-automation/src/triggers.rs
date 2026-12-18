use std::collections::{BTreeSet, HashMap};

use serde::{Deserialize, Serialize};

pub const MIN_CRON_INTERVAL_MINUTES: u32 = 15;
pub const MAIL_BATCH_WINDOW_SECS: i64 = 30;
pub const MAIL_BATCH_MAX_MESSAGES: usize = 50;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum TriggerSpec {
    Mail { predicate: String },
    Schedule { cron: String },
    Manual,
    RuleAction { rule_id: i64 },
}

fn parse_cron_field(field: &str, min: u32, max: u32) -> Result<BTreeSet<u32>, String> {
    let mut out = BTreeSet::new();
    for part in field.split(',') {
        let part = part.trim();
        if part.is_empty() {
            return Err("empty cron field".into());
        }
        let (range_part, step) = if let Some((l, r)) = part.split_once('/') {
            let st: u32 = r.parse().map_err(|_| format!("invalid cron step `{r}`"))?;
            if st == 0 {
                return Err("cron step cannot be zero".into());
            }
            (l, st)
        } else {
            (part, 1)
        };

        let (start, end) = if range_part == "*" {
            (min, max)
        } else if let Some((a, b)) = range_part.split_once('-') {
            let s: u32 = a
                .parse()
                .map_err(|_| format!("invalid cron range start `{a}`"))?;
            let e: u32 = b
                .parse()
                .map_err(|_| format!("invalid cron range end `{b}`"))?;
            if s > e || s < min || e > max {
                return Err(format!("cron range out of bounds `{range_part}`"));
            }
            (s, e)
        } else {
            let v: u32 = range_part
                .parse()
                .map_err(|_| format!("invalid cron value `{range_part}`"))?;
            if v < min || v > max {
                return Err(format!("cron value out of bounds `{v}`"));
            }
            if step == 1 {
                (v, v)
            } else {
                (v, max)
            }
        };

        let mut v = start;
        while v <= end {
            out.insert(v);
            v = v.saturating_add(step);
        }
    }
    if out.is_empty() {
        return Err("cron field matched no values".into());
    }
    Ok(out)
}

/// Validate a 5-field cron expression (`min hour dom month dow`) and enforce the
/// `docs/09-automation.md` §2 minimum 15-minute schedule interval.
pub fn validate_cron_expression(cron: &str) -> Result<(), String> {
    let fields: Vec<&str> = cron.split_whitespace().collect();
    if fields.len() != 5 {
        return Err("cron expression must have 5 fields (min hour dom month dow)".into());
    }
    let mins = parse_cron_field(fields[0], 0, 59)?;
    let _hours = parse_cron_field(fields[1], 0, 23)?;
    let _dom = parse_cron_field(fields[2], 1, 31)?;
    let _month = parse_cron_field(fields[3], 1, 12)?;
    let _dow = parse_cron_field(fields[4], 0, 7)?;

    let vec_mins: Vec<u32> = mins.into_iter().collect();
    if vec_mins.len() > 1 {
        for pair in vec_mins.windows(2) {
            if pair[1] - pair[0] < MIN_CRON_INTERVAL_MINUTES {
                return Err(format!(
                    "cron schedule interval must be at least {MIN_CRON_INTERVAL_MINUTES} minutes"
                ));
            }
        }
        // Check wrap-around distance across the hour boundary (e.g. 55 to 05 = 10 min)
        let wrap = 60 - vec_mins[vec_mins.len() - 1] + vec_mins[0];
        if wrap < MIN_CRON_INTERVAL_MINUTES {
            return Err(format!(
                "cron schedule interval across hour boundary must be at least {MIN_CRON_INTERVAL_MINUTES} minutes"
            ));
        }
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingMailBatch {
    pub automation_id: i64,
    pub message_ids: Vec<i64>,
    pub first_seen_at: i64,
}

/// 09 §2: Debounces and batches mail-triggered automations over 30s or 50 messages.
#[derive(Debug, Default)]
pub struct MailBatcher {
    batches: HashMap<i64, PendingMailBatch>,
}

impl MailBatcher {
    pub fn push(
        &mut self,
        automation_id: i64,
        message_id: i64,
        now_secs: i64,
    ) -> Option<PendingMailBatch> {
        let entry = self
            .batches
            .entry(automation_id)
            .or_insert_with(|| PendingMailBatch {
                automation_id,
                message_ids: Vec::new(),
                first_seen_at: now_secs,
            });
        if !entry.message_ids.contains(&message_id) {
            entry.message_ids.push(message_id);
        }
        if entry.message_ids.len() >= MAIL_BATCH_MAX_MESSAGES {
            return self.batches.remove(&automation_id);
        }
        None
    }

    pub fn flush_ready(&mut self, now_secs: i64) -> Vec<PendingMailBatch> {
        let ready_ids: Vec<i64> = self
            .batches
            .iter()
            .filter_map(|(&id, b)| {
                if now_secs.saturating_sub(b.first_seen_at) >= MAIL_BATCH_WINDOW_SECS
                    || b.message_ids.len() >= MAIL_BATCH_MAX_MESSAGES
                {
                    Some(id)
                } else {
                    None
                }
            })
            .collect();
        ready_ids
            .into_iter()
            .filter_map(|id| self.batches.remove(&id))
            .collect()
    }

    pub fn pending_count(&self, automation_id: i64) -> usize {
        self.batches
            .get(&automation_id)
            .map(|b| b.message_ids.len())
            .unwrap_or(0)
    }
}
