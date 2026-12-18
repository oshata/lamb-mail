use crate::types::{CostModel, ProviderError, Usage};

/// Exact 07 §3.5 rate table in micro-dollars (1 USD = 1_000_000 micros) per million tokens.
/// Note: 1 MTok = 1_000_000 tokens, so `(tokens * rate_micros) / 1_000_000` (rounded up)
/// yields micro-dollars cleanly in integer arithmetic.
pub fn cost_model_for_model(model: &str, is_local: bool) -> Option<CostModel> {
    if is_local {
        return None;
    }
    let m = model.trim().to_ascii_lowercase();
    if m.starts_with("claude-opus-5") || m.contains("opus") {
        Some(CostModel {
            input_per_mtok_micros: 5_000_000,
            output_per_mtok_micros: 25_000_000,
            cache_read_per_mtok_micros: 500_000,
            cache_write_per_mtok_micros: 6_250_000,
        })
    } else if m.starts_with("claude-sonnet-5") || m.contains("sonnet") {
        Some(CostModel {
            input_per_mtok_micros: 3_000_000,
            output_per_mtok_micros: 15_000_000,
            cache_read_per_mtok_micros: 300_000,
            cache_write_per_mtok_micros: 3_750_000,
        })
    } else if m.starts_with("claude-haiku-4-5") || m.contains("haiku") {
        Some(CostModel {
            input_per_mtok_micros: 1_000_000,
            output_per_mtok_micros: 5_000_000,
            cache_read_per_mtok_micros: 100_000,
            cache_write_per_mtok_micros: 1_250_000,
        })
    } else {
        // Default hosted fallback rate if custom hosted model has no explicit pricing
        Some(CostModel {
            input_per_mtok_micros: 3_000_000,
            output_per_mtok_micros: 15_000_000,
            cache_read_per_mtok_micros: 300_000,
            cache_write_per_mtok_micros: 3_750_000,
        })
    }
}

pub fn compute_cost_micros(model: &str, usage: &Usage, is_local: bool) -> i64 {
    let Some(rates) = cost_model_for_model(model, is_local) else {
        return 0;
    };
    let part = |tokens: u64, rate_per_mtok: i64| -> i128 {
        if tokens == 0 || rate_per_mtok <= 0 {
            0
        } else {
            ((tokens as i128 * rate_per_mtok as i128) + 999_999) / 1_000_000
        }
    };
    let total = part(usage.input_tokens, rates.input_per_mtok_micros)
        + part(usage.output_tokens, rates.output_per_mtok_micros)
        + part(usage.cache_read_tokens, rates.cache_read_per_mtok_micros)
        + part(
            usage.cache_creation_tokens,
            rates.cache_write_per_mtok_micros,
        );
    total.min(i64::MAX as i128) as i64
}

/// 07 §3.5 & §9: Monthly caps are enforced pre-request for hosted providers;
/// local providers are exempt.
pub fn check_monthly_cap(
    spent_micros: i64,
    estimated_micros: i64,
    cap_micros: Option<i64>,
    is_local: bool,
) -> Result<(), ProviderError> {
    if is_local {
        return Ok(());
    }
    let Some(cap) = cap_micros else {
        return Ok(());
    };
    if cap <= 0 || spent_micros.saturating_add(estimated_micros) > cap {
        return Err(ProviderError::BudgetExceeded {
            cap_micros: cap.max(0),
            spent_micros: spent_micros.max(0),
        });
    }
    Ok(())
}
