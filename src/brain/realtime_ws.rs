//! Layer 2 pluggable realtime WebSocket brain placeholder for `google/gemini-live-1`.
//! Ready to be enabled once teambuff exposes a WS route (or an OpenRouter Realtime key is provided).
//! Complex multi-step planning is designed to delegate back to `HttpStreamBrain`.

use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct RealtimeStatus {
    pub model: String,
    pub configured: bool,
    pub endpoint: Option<String>,
    pub note: String,
}

pub fn status(default_model: &str) -> RealtimeStatus {
    let ws_url = std::env::var("PANEFLY_REALTIME_WS_URL")
        .ok()
        .filter(|s| !s.trim().is_empty());
    RealtimeStatus {
        model: default_model.to_string(),
        configured: ws_url.is_some(),
        endpoint: ws_url,
        note: "Layer 2 WS module stub ready; teambuff currently runs HTTP streaming (Layer 1)."
            .to_string(),
    }
}
