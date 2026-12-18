use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelSpec {
    pub id: &'static str,
    pub display_name: &'static str,
    pub quantisation: &'static str,
    pub params_billions: u32,
    pub layers: u32,
    pub file_size_bytes: u64,
    pub min_ram_bytes: u64,
    pub recommended_vram_bytes: u64,
    pub trained_context: u32,
    pub licence: &'static str,
    pub blake3_hex: &'static str,
}

const GIB: u64 = 1024 * 1024 * 1024;

/// Curated local model catalogue (metadata only — weights are never bundled, NFR-9 / 07 §5.2).
pub const MODEL_CATALOGUE: &[ModelSpec] = &[
    ModelSpec {
        id: "qwen3-8b-instruct-q4_k_m",
        display_name: "Qwen3 8B Instruct",
        quantisation: "Q4_K_M",
        params_billions: 8,
        layers: 36,
        file_size_bytes: 5_000_000_000,
        min_ram_bytes: 8 * GIB,
        recommended_vram_bytes: 6 * GIB,
        trained_context: 32_768,
        licence: "Apache-2.0",
        blake3_hex: "0000000000000000000000000000000000000000000000000000000000000000",
    },
    ModelSpec {
        id: "llama-3.2-3b-instruct-q4_k_m",
        display_name: "Llama 3.2 3B Instruct",
        quantisation: "Q4_K_M",
        params_billions: 3,
        layers: 28,
        file_size_bytes: 2_050_000_000,
        min_ram_bytes: 4 * GIB,
        recommended_vram_bytes: 3 * GIB,
        trained_context: 32_768,
        licence: "Llama-3.2-Community",
        blake3_hex: "0000000000000000000000000000000000000000000000000000000000000000",
    },
    ModelSpec {
        id: "gemma-3-12b-instruct-q4_k_m",
        display_name: "Gemma 3 12B Instruct",
        quantisation: "Q4_K_M",
        params_billions: 12,
        layers: 48,
        file_size_bytes: 7_400_000_000,
        min_ram_bytes: 12 * GIB,
        recommended_vram_bytes: 10 * GIB,
        trained_context: 32_768,
        licence: "Gemma-Terms",
        blake3_hex: "0000000000000000000000000000000000000000000000000000000000000000",
    },
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HardwareProfile {
    pub total_ram_bytes: u64,
    pub available_ram_bytes: u64,
    pub vram_bytes: u64,
    pub gpu_vendor: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FitTier {
    GpuFull,
    GpuPartial,
    CpuOnly,
    DoesNotFit,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FitVerdict {
    pub tier: FitTier,
    pub fitted_ctx: u32,
    pub gpu_layers: u32,
    pub total_layers: u32,
    pub estimated_tok_per_sec: f32,
    pub summary: String,
}

/// 07 §5.2–5.3 hardware fit estimator + context sizing.
pub fn estimate_fit(hw: &HardwareProfile, model: &ModelSpec) -> FitVerdict {
    let kv_budget = model.file_size_bytes / 4;
    let total_needed = model.file_size_bytes + kv_budget;

    if hw.available_ram_bytes < model.min_ram_bytes && hw.vram_bytes < model.recommended_vram_bytes
    {
        return FitVerdict {
            tier: FitTier::DoesNotFit,
            fitted_ctx: 0,
            gpu_layers: 0,
            total_layers: model.layers,
            estimated_tok_per_sec: 0.0,
            summary: format!(
                "{} needs at least {} GB RAM; only {:.1} GB available.",
                model.display_name,
                model.min_ram_bytes / GIB,
                hw.available_ram_bytes as f64 / GIB as f64
            ),
        };
    }

    let fitted_ctx = if hw.vram_bytes >= model.recommended_vram_bytes + 2 * GIB
        || hw.available_ram_bytes >= total_needed + 4 * GIB
    {
        model.trained_context
    } else if hw.available_ram_bytes >= total_needed {
        model.trained_context.min(16_384)
    } else {
        model.trained_context.min(8_192)
    };

    if hw.vram_bytes >= model.recommended_vram_bytes {
        let tok_s = 320.0 / (model.params_billions.max(1) as f32);
        return FitVerdict {
            tier: FitTier::GpuFull,
            fitted_ctx,
            gpu_layers: model.layers,
            total_layers: model.layers,
            estimated_tok_per_sec: tok_s,
            summary: format!(
                "Runs on your GPU ({}/{} layers offloaded). Expect ~{:.0} tok/s.",
                model.layers, model.layers, tok_s
            ),
        };
    }

    if hw.vram_bytes >= 2 * GIB && hw.available_ram_bytes >= model.min_ram_bytes {
        let ratio = (hw.vram_bytes as f64 / model.recommended_vram_bytes as f64).clamp(0.1, 0.9);
        let gpu_layers = ((model.layers as f64 * ratio).round() as u32).clamp(1, model.layers - 1);
        let tok_s = (160.0 / (model.params_billions.max(1) as f32)) * (ratio as f32 + 0.3);
        return FitVerdict {
            tier: FitTier::GpuPartial,
            fitted_ctx,
            gpu_layers,
            total_layers: model.layers,
            estimated_tok_per_sec: tok_s,
            summary: format!(
                "Partial GPU offload ({gpu_layers}/{} layers). Expect ~{:.0} tok/s.",
                model.layers, tok_s
            ),
        };
    }

    let tok_s = 60.0 / (model.params_billions.max(1) as f32);
    FitVerdict {
        tier: FitTier::CpuOnly,
        fitted_ctx,
        gpu_layers: 0,
        total_layers: model.layers,
        estimated_tok_per_sec: tok_s,
        summary: format!(
            "Runs on CPU only. Expect ~{:.0} tok/s — usable for summaries, slower for drafting.",
            tok_s
        ),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LlamaServerArgs {
    pub model_path: String,
    pub ctx_size: u32,
    pub gpu_layers: u32,
    pub port: u16,
    pub api_key: String,
}

impl LlamaServerArgs {
    /// 07 §5.1 argument vector: strictly binds `127.0.0.1` with a per-launch bearer token.
    pub fn to_argv(&self) -> Vec<String> {
        vec![
            "--model".into(),
            self.model_path.clone(),
            "--ctx-size".into(),
            self.ctx_size.to_string(),
            "--n-gpu-layers".into(),
            self.gpu_layers.to_string(),
            "--host".into(),
            "127.0.0.1".into(),
            "--port".into(),
            self.port.to_string(),
            "--api-key".into(),
            self.api_key.clone(),
            "--parallel".into(),
            "2".into(),
            "--cont-batching".into(),
            "--flash-attn".into(),
        ]
    }
}

pub fn verify_model_digest(bytes: &[u8], expected_blake3_hex: &str) -> bool {
    let actual = blake3::hash(bytes).to_hex();
    actual
        .as_str()
        .eq_ignore_ascii_case(expected_blake3_hex.trim())
}
