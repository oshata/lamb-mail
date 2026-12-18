//! LLM abstraction, SSE conformance, context construction, structural redaction,
//! and local hybrid retrieval embeddings — [07](../../../docs/07-llm-integration.md).

#![forbid(unsafe_code)]

pub mod anthropic;
pub mod context;
pub mod embeddings;
pub mod local;
pub mod null;
pub mod openai;
pub mod pricing;
pub mod sse;
pub mod types;

use tokio_util::sync::CancellationToken;

pub use types::{
    CostModel, Effort, FeatureId, GenerateOutcome, GenerateRequest, ProviderCapabilities,
    ProviderError, ProviderHealth, Role, StopReason, StreamEvent, SystemBlock, ThinkingMode,
    ToolCall, ToolDef, Turn, Usage,
};

/// Provider-agnostic LLM interface (07 §2).
///
/// Synchronous by design so callers run it inside `tokio::task::spawn_blocking`
/// over [`lm_policy::HttpClient`], matching `lm-policy`, `lm-store`, and
/// `lm-sync`.
pub trait Provider: Send + Sync {
    fn id(&self) -> &str;
    fn capabilities(&self) -> ProviderCapabilities;

    fn generate(
        &self,
        req: &GenerateRequest,
        on_event: &mut dyn FnMut(StreamEvent),
        cancel: &CancellationToken,
    ) -> Result<GenerateOutcome, ProviderError>;

    fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, ProviderError>;

    fn health(&self) -> ProviderHealth;
}
