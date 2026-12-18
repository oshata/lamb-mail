use std::collections::HashMap;

use serde::{Deserialize, Serialize};

/// 08 §3.5 / RFC 9728 protected-resource metadata document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProtectedResourceMetadata {
    pub resource: String,
    pub authorization_servers: Vec<String>,
    pub scopes_supported: Vec<String>,
    pub bearer_methods_supported: Vec<String>,
}

pub fn protected_resource_metadata(
    resource_url: &str,
    auth_server_url: &str,
) -> ProtectedResourceMetadata {
    ProtectedResourceMetadata {
        resource: resource_url.trim_end_matches('/').to_string(),
        authorization_servers: vec![auth_server_url.trim_end_matches('/').to_string()],
        scopes_supported: vec![
            "mail:read".into(),
            "mail:write".into(),
            "calendar:read".into(),
            "calendar:write".into(),
            "contacts:read".into(),
        ],
        bearer_methods_supported: vec!["header".into()],
    }
}

pub fn www_authenticate_header(resource_metadata_url: &str) -> String {
    format!("Bearer resource_metadata=\"{resource_metadata_url}\"")
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssuedToken {
    pub token: String,
    pub audience: String,
    pub scopes: Vec<String>,
    pub expires_at_utc: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthError {
    MissingToken,
    InvalidToken,
    Expired,
    AudienceMismatch { expected: String, actual: String },
}

#[derive(Debug, Clone, Default)]
pub struct ResourceTokenValidator {
    pub expected_resource: String,
    tokens: HashMap<String, IssuedToken>,
}

impl ResourceTokenValidator {
    pub fn new(expected_resource: impl Into<String>) -> Self {
        Self {
            expected_resource: expected_resource.into().trim_end_matches('/').to_string(),
            tokens: HashMap::new(),
        }
    }

    pub fn register(&mut self, issued: IssuedToken) {
        self.tokens.insert(issued.token.clone(), issued);
    }

    pub fn validate(
        &self,
        auth_header: Option<&str>,
        now_utc: i64,
    ) -> Result<Vec<String>, AuthError> {
        let raw = auth_header
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or(AuthError::MissingToken)?;
        let token_str = raw
            .strip_prefix("Bearer ")
            .or_else(|| raw.strip_prefix("bearer "))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or(AuthError::InvalidToken)?;

        let rec = self.tokens.get(token_str).ok_or(AuthError::InvalidToken)?;
        if now_utc >= rec.expires_at_utc {
            return Err(AuthError::Expired);
        }
        let norm_aud = rec.audience.trim_end_matches('/');
        if norm_aud != self.expected_resource {
            return Err(AuthError::AudienceMismatch {
                expected: self.expected_resource.clone(),
                actual: norm_aud.to_string(),
            });
        }
        Ok(rec.scopes.clone())
    }
}
