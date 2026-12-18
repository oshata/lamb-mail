use std::collections::HashMap;

use serde::{Deserialize, Serialize};

/// 05 §8.2: 60-day half-life in seconds.
pub const RECENCY_HALF_LIFE_SECS: f64 = 60.0 * 24.0 * 3600.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RecipientSource {
    Contact,
    PreviousRecipient,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CandidateInput {
    pub addr: String,
    pub name: Option<String>,
    pub organization: Option<String>,
    pub source: RecipientSource,
    pub is_vip: bool,
    pub in_same_thread: bool,
    pub send_count: i64,
    pub last_used_utc: Option<i64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RankedRecipient {
    pub addr: String,
    pub name: Option<String>,
    pub source: RecipientSource,
    pub is_vip: bool,
    pub in_same_thread: bool,
    pub score: f64,
}

/// Exact 05 §8.2 scoring formula:
/// `0.5 * recency(60d half-life) + 0.3 * log_freq + 0.2 * source_weight + bonuses`
pub fn score_candidate(cand: &CandidateInput, now_utc: i64) -> f64 {
    let recency = match cand.last_used_utc {
        Some(ts) => {
            let age_secs = (now_utc - ts).max(0) as f64;
            0.5_f64.powf(age_secs / RECENCY_HALF_LIFE_SECS)
        }
        None => 0.0,
    };

    let freq = if cand.send_count <= 0 {
        0.0
    } else {
        // Scaled smoothly via ln(send_count + 1) / ln(100), capped at 1.0 for weight hygiene
        (((cand.send_count as f64) + 1.0).ln() / 100.0_f64.ln()).min(1.0)
    };

    let source_weight = match cand.source {
        RecipientSource::Contact => 1.0,
        RecipientSource::PreviousRecipient => 0.6,
    };

    let mut bonus = 0.0;
    if cand.is_vip {
        bonus += 0.5;
    }
    if cand.in_same_thread {
        bonus += 1.0;
    }

    0.5 * recency + 0.3 * freq + 0.2 * source_weight + bonus
}

/// Deduplicate by lowercase email address (merging Contact precedence + PreviousRecipient recency/freq + thread bonus),
/// filter by substring match against `query`, and sort descending by score (then alphabetically).
pub fn rank_recipients(
    candidates: Vec<CandidateInput>,
    query: &str,
    now_utc: i64,
    limit: usize,
) -> Vec<RankedRecipient> {
    let q = query.trim().to_ascii_lowercase();
    let mut merged: HashMap<String, CandidateInput> = HashMap::new();

    for cand in candidates {
        let key = cand.addr.trim().to_ascii_lowercase();
        if key.is_empty() {
            continue;
        }
        merged
            .entry(key)
            .and_modify(|existing| {
                if cand.source == RecipientSource::Contact {
                    existing.source = RecipientSource::Contact;
                }
                if cand.name.is_some()
                    && (existing.name.is_none() || cand.source == RecipientSource::Contact)
                {
                    existing.name = cand.name.clone();
                }
                if existing.organization.is_none() && cand.organization.is_some() {
                    existing.organization = cand.organization.clone();
                }
                existing.is_vip = existing.is_vip || cand.is_vip;
                existing.in_same_thread = existing.in_same_thread || cand.in_same_thread;
                existing.send_count = existing.send_count.max(cand.send_count);
                existing.last_used_utc = match (existing.last_used_utc, cand.last_used_utc) {
                    (Some(a), Some(b)) => Some(a.max(b)),
                    (Some(a), None) => Some(a),
                    (None, Some(b)) => Some(b),
                    (None, None) => None,
                };
            })
            .or_insert(cand);
    }

    let mut ranked: Vec<RankedRecipient> = merged
        .into_values()
        .filter(|c| {
            if q.is_empty() {
                return true;
            }
            c.addr.to_ascii_lowercase().contains(&q)
                || c.name
                    .as_ref()
                    .is_some_and(|n| n.to_ascii_lowercase().contains(&q))
                || c.organization
                    .as_ref()
                    .is_some_and(|o| o.to_ascii_lowercase().contains(&q))
        })
        .map(|c| {
            let score = score_candidate(&c, now_utc);
            RankedRecipient {
                addr: c.addr,
                name: c.name,
                source: c.source,
                is_vip: c.is_vip,
                in_same_thread: c.in_same_thread,
                score,
            }
        })
        .collect();

    ranked.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| {
                a.addr
                    .to_ascii_lowercase()
                    .cmp(&b.addr.to_ascii_lowercase())
            })
    });
    ranked.truncate(limit);
    ranked
}
