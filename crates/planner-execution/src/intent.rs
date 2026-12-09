//! Persistence acknowledgment before a six-room production intent can be submitted.
use crate::{Result, invalid, resources::hash};
use serde::{Deserialize, Serialize};
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct IntentRequest {
    pub attempt_id: String,
    pub query_id: String,
    pub intent_id: String,
    pub business_id: String,
}
pub fn validate(request: &IntentRequest, attempt: &str) -> Result<()> {
    if request.attempt_id != attempt
        || [
            &request.attempt_id,
            &request.intent_id,
            &request.business_id,
        ]
        .iter()
        .any(|s| s.is_empty() || s.len() > 200)
        || request.query_id.len() != 64
        || !request.query_id.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err(invalid("intent handshake identity differs"));
    }
    Ok(())
}
pub fn request(attempt: &str, intent: &str, business: &str) -> Result<IntentRequest> {
    let request = IntentRequest {
        attempt_id: attempt.into(),
        query_id: hash(&serde_json::to_vec(&(attempt, intent, business))?),
        intent_id: intent.into(),
        business_id: business.into(),
    };
    validate(&request, attempt)?;
    Ok(request)
}
