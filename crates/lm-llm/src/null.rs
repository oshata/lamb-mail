use tokio_util::sync::CancellationToken;

use crate::types::{
    GenerateOutcome, GenerateRequest, ProviderCapabilities, ProviderError, ProviderHealth,
    StreamEvent,
};
use crate::Provider;

/// Default provider when AI features are disabled (07 §2): exercises the disabled
/// path directly rather than hiding an untested branch.
#[derive(Debug, Default, Clone, Copy)]
pub struct NullProvider;

impl Provider for NullProvider {
    fn id(&self) -> &str {
        "null"
    }

    fn capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities {
            streaming: false,
            tools: false,
            structured_output: false,
            vision: false,
            prompt_caching: false,
            context_window: 0,
            max_output: 0,
            is_local: true,
            cost: None,
        }
    }

    fn generate(
        &self,
        _req: &GenerateRequest,
        _on_event: &mut dyn FnMut(StreamEvent),
        _cancel: &CancellationToken,
    ) -> Result<GenerateOutcome, ProviderError> {
        Err(ProviderError::Disabled)
    }

    fn embed(&self, _texts: &[String]) -> Result<Vec<Vec<f32>>, ProviderError> {
        Err(ProviderError::Disabled)
    }

    fn health(&self) -> ProviderHealth {
        ProviderHealth {
            ok: false,
            detail: "AI features are disabled".into(),
        }
    }
}
