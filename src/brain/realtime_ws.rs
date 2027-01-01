//! Layer 2 realtime WebSocket brain for Gemini Live (`google/gemini-live-1` / `BidiGenerateContent`)
//! and compatible WS endpoints (custom `PANEFLY_REALTIME_WS_URL`, Gemini API, or OpenRouter Alpha).
//!
//! Supports `setup`, `contextWindowCompression` (sliding window), `sessionResumption`,
//! `realtimeInput` (16 kHz PCM16 audio / JPEG screen frames), `clientContent` (text turns),
//! `toolCall` / `toolResponse`, and graceful interruption handling.

use anyhow::{anyhow, Result};
use base64::Engine;
use futures_util::{SinkExt, StreamExt};
use serde::Serialize;
use serde_json::{json, Value};
use std::time::Duration;
use tokio_tungstenite::tungstenite::Message;

use crate::safety::redact_secrets;

const GEMINI_LIVE_WS_BASE: &str =
    "wss://generativelanguage.googleapis.com/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent";
const OPENROUTER_REALTIME_WS: &str = "wss://openrouter.ai/api/alpha/realtime";

#[derive(Debug, Clone, Serialize)]
pub struct RealtimeStatus {
    pub model: String,
    pub configured: bool,
    pub provider: String,
    pub endpoint_masked: Option<String>,
    pub key_source: String,
    pub note: String,
}

#[derive(Debug, Clone)]
pub struct RealtimeConfig {
    pub model: String,
    pub ws_url: String,
    api_key: Option<String>,
    pub provider: String,
    pub key_source: String,
    pub use_query_key: bool,
}

impl RealtimeConfig {
    pub fn load(default_model: &str) -> Self {
        let model = std::env::var("PANEFLY_REALTIME_MODEL")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| default_model.to_string());

        if let Ok(url) = std::env::var("PANEFLY_REALTIME_WS_URL") {
            let trimmed = url.trim().to_string();
            if !trimmed.is_empty() {
                let key = std::env::var("PANEFLY_REALTIME_API_KEY")
                    .ok()
                    .filter(|s| !s.trim().is_empty());
                let key_source = if key.is_some() {
                    "env:PANEFLY_REALTIME_API_KEY"
                } else {
                    "none"
                }
                .to_string();
                return Self {
                    model,
                    ws_url: trimmed,
                    api_key: key,
                    provider: "custom-ws".to_string(),
                    key_source,
                    use_query_key: false,
                };
            }
        }

        if let Ok(key) = std::env::var("GEMINI_API_KEY") {
            if !key.trim().is_empty() {
                let gm_model = if model.starts_with("models/") {
                    model.clone()
                } else {
                    format!("models/{}", model.trim_start_matches("google/"))
                };
                return Self {
                    model: gm_model,
                    ws_url: GEMINI_LIVE_WS_BASE.to_string(),
                    api_key: Some(key.trim().to_string()),
                    provider: "gemini-live".to_string(),
                    key_source: "env:GEMINI_API_KEY".to_string(),
                    use_query_key: true,
                };
            }
        }

        if let Ok(key) = std::env::var("OPENROUTER_API_KEY") {
            if !key.trim().is_empty() {
                return Self {
                    model,
                    ws_url: OPENROUTER_REALTIME_WS.to_string(),
                    api_key: Some(key.trim().to_string()),
                    provider: "openrouter-realtime".to_string(),
                    key_source: "env:OPENROUTER_API_KEY".to_string(),
                    use_query_key: false,
                };
            }
        }

        Self {
            model,
            ws_url: String::new(),
            api_key: None,
            provider: "unconfigured".to_string(),
            key_source: "missing".to_string(),
            use_query_key: false,
        }
    }

    pub fn is_configured(&self) -> bool {
        !self.ws_url.is_empty()
    }

    pub fn full_connect_url(&self) -> Result<String> {
        if self.ws_url.is_empty() {
            return Err(anyhow!(
                "realtime WS endpoint not configured (set PANEFLY_REALTIME_WS_URL, GEMINI_API_KEY, or OPENROUTER_API_KEY)"
            ));
        }
        if self.use_query_key {
            if let Some(ref k) = self.api_key {
                let sep = if self.ws_url.contains('?') { '&' } else { '?' };
                return Ok(format!("{}{}key={}", self.ws_url, sep, k));
            }
        }
        Ok(self.ws_url.clone())
    }

    pub fn bearer_key(&self) -> Option<&str> {
        if self.use_query_key {
            None
        } else {
            self.api_key.as_deref()
        }
    }

    pub fn status(&self) -> RealtimeStatus {
        let masked = if self.ws_url.is_empty() {
            None
        } else {
            Some(redact_secrets(
                self.ws_url.split('?').next().unwrap_or(&self.ws_url),
            ))
        };
        let note = if self.is_configured() {
            format!(
                "Layer 2 WS client ready via {} (model={}).",
                self.provider, self.model
            )
        } else {
            "Layer 2 WS client implemented; set PANEFLY_REALTIME_WS_URL, GEMINI_API_KEY, or OPENROUTER_API_KEY to enable."
                .to_string()
        };
        RealtimeStatus {
            model: self.model.clone(),
            configured: self.is_configured(),
            provider: self.provider.clone(),
            endpoint_masked: masked,
            key_source: self.key_source.clone(),
            note,
        }
    }
}

pub fn status(default_model: &str) -> RealtimeStatus {
    RealtimeConfig::load(default_model).status()
}

// ---------------------------------------------------------------------------
// Gemini Live BidiGenerateContent JSON protocol builders & parser
// ---------------------------------------------------------------------------

pub fn build_setup_msg(
    model: &str,
    system_prompt: &str,
    resume_handle: Option<&str>,
    tools: Option<Value>,
) -> Value {
    let mut setup = json!({
        "model": model,
        "generationConfig": {
            "responseModalities": ["TEXT"]
        },
        "systemInstruction": {
            "parts": [{ "text": system_prompt }]
        },
        "contextWindowCompression": {
            "slidingWindow": {}
        },
        "sessionResumption": match resume_handle {
            Some(h) if !h.is_empty() => json!({ "handle": h }),
            _ => json!({}),
        }
    });
    if let Some(t) = tools {
        setup["tools"] = t;
    }
    json!({ "setup": setup })
}

pub fn build_client_text_msg(text: &str) -> Value {
    json!({
        "clientContent": {
            "turns": [{
                "role": "user",
                "parts": [{ "text": text }]
            }],
            "turnComplete": true
        }
    })
}

#[allow(dead_code)]
pub fn build_realtime_image_msg(jpeg_bytes: &[u8]) -> Value {
    let b64 = base64::engine::general_purpose::STANDARD.encode(jpeg_bytes);
    json!({
        "realtimeInput": {
            "video": {
                "mimeType": "image/jpeg",
                "data": b64
            }
        }
    })
}

#[allow(dead_code)]
pub fn build_realtime_audio_msg(pcm16_16khz: &[u8]) -> Value {
    let b64 = base64::engine::general_purpose::STANDARD.encode(pcm16_16khz);
    json!({
        "realtimeInput": {
            "audio": {
                "mimeType": "audio/pcm;rate=16000",
                "data": b64
            }
        }
    })
}

pub fn build_tool_response_msg(id: &str, name: &str, response: Value) -> Value {
    json!({
        "toolResponse": {
            "functionResponses": [{
                "id": id,
                "name": name,
                "response": response
            }]
        }
    })
}

#[derive(Debug, Clone, PartialEq)]
pub struct ToolCallItem {
    pub id: String,
    pub name: String,
    pub args: Value,
}

#[derive(Debug, Clone, PartialEq)]
pub enum LiveEvent {
    SetupComplete,
    Text(String),
    AudioPcmBase64(String),
    ToolCalls(Vec<ToolCallItem>),
    Interrupted,
    TurnComplete,
    SessionResumptionUpdate(Option<String>),
    GoAway(Option<String>),
    Unknown,
}

pub fn parse_server_event(raw: &str) -> LiveEvent {
    let Ok(v) = serde_json::from_str::<Value>(raw) else {
        return LiveEvent::Unknown;
    };
    if v.get("setupComplete").is_some() {
        return LiveEvent::SetupComplete;
    }
    if let Some(upd) = v.get("sessionResumptionUpdate") {
        let handle = upd
            .get("newHandle")
            .and_then(|x| x.as_str())
            .map(|s| s.to_string());
        return LiveEvent::SessionResumptionUpdate(handle);
    }
    if let Some(ga) = v.get("goAway") {
        let left = ga
            .get("timeLeft")
            .and_then(|x| x.as_str())
            .map(|s| s.to_string());
        return LiveEvent::GoAway(left);
    }
    if let Some(tc) = v.get("toolCall") {
        if let Some(calls) = tc.get("functionCalls").and_then(|x| x.as_array()) {
            let parsed = calls
                .iter()
                .map(|c| ToolCallItem {
                    id: c
                        .get("id")
                        .and_then(|x| x.as_str())
                        .unwrap_or("")
                        .to_string(),
                    name: c
                        .get("name")
                        .and_then(|x| x.as_str())
                        .unwrap_or("")
                        .to_string(),
                    args: c.get("args").cloned().unwrap_or(json!({})),
                })
                .collect();
            return LiveEvent::ToolCalls(parsed);
        }
    }
    if let Some(sc) = v.get("serverContent") {
        if sc.get("interrupted").and_then(|x| x.as_bool()) == Some(true) {
            return LiveEvent::Interrupted;
        }
        if let Some(parts) = sc
            .get("modelTurn")
            .and_then(|mt| mt.get("parts"))
            .and_then(|p| p.as_array())
        {
            for p in parts {
                if let Some(txt) = p.get("text").and_then(|x| x.as_str()) {
                    return LiveEvent::Text(txt.to_string());
                }
                if let Some(inline) = p.get("inlineData") {
                    if let Some(data) = inline.get("data").and_then(|x| x.as_str()) {
                        return LiveEvent::AudioPcmBase64(data.to_string());
                    }
                }
            }
        }
        if sc.get("turnComplete").and_then(|x| x.as_bool()) == Some(true) {
            return LiveEvent::TurnComplete;
        }
    }
    LiveEvent::Unknown
}

#[derive(Debug, Clone, Serialize)]
pub struct LiveTurnResult {
    pub model: String,
    pub provider: String,
    pub text: String,
    pub resume_handle: Option<String>,
    pub tool_calls_seen: usize,
    pub setup_ok: bool,
}

/// Open a Gemini Live-compatible WebSocket session, complete `setup`, send one text turn,
/// optionally handle tool callbacks, and return the collected reply.
pub async fn ask_once(
    cfg: &RealtimeConfig,
    system_prompt: &str,
    user_text: &str,
    resume_handle: Option<&str>,
    timeout: Duration,
) -> Result<LiveTurnResult> {
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;

    let url = cfg.full_connect_url()?;
    let mut req = url.into_client_request().map_err(|e| {
        anyhow!(
            "invalid realtime WS URL: {}",
            redact_secrets(&e.to_string())
        )
    })?;
    if let Some(bearer) = cfg.bearer_key() {
        let hv = format!("Bearer {bearer}")
            .parse()
            .map_err(|_| anyhow!("bad auth header"))?;
        req.headers_mut().insert("Authorization", hv);
    }

    let (ws, _) = tokio::time::timeout(timeout, tokio_tungstenite::connect_async(req))
        .await
        .map_err(|_| anyhow!("realtime WS connect timed out"))?
        .map_err(|e| {
            anyhow!(
                "realtime WS connect failed: {}",
                redact_secrets(&e.to_string())
            )
        })?;

    let (mut write, mut read) = ws.split();
    let setup = build_setup_msg(&cfg.model, system_prompt, resume_handle, None);
    write.send(Message::Text(setup.to_string().into())).await?;

    let mut setup_ok = false;
    let mut sent_turn = false;
    let mut text_out = String::new();
    let mut new_handle = resume_handle.map(|s| s.to_string());
    let mut tool_calls_seen = 0usize;

    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            break;
        }
        let next = tokio::time::timeout(remaining, read.next()).await;
        let msg = match next {
            Ok(Some(Ok(m))) => m,
            Ok(Some(Err(e))) => {
                return Err(anyhow!("WS read error: {}", redact_secrets(&e.to_string())));
            }
            Ok(None) | Err(_) => break,
        };
        let raw = match msg {
            Message::Text(t) => t.to_string(),
            Message::Binary(b) => String::from_utf8_lossy(&b).to_string(),
            Message::Close(_) => break,
            _ => continue,
        };
        match parse_server_event(&raw) {
            LiveEvent::SetupComplete => {
                setup_ok = true;
                if !sent_turn {
                    let turn = build_client_text_msg(user_text);
                    write.send(Message::Text(turn.to_string().into())).await?;
                    sent_turn = true;
                }
            }
            LiveEvent::Text(chunk) => text_out.push_str(&chunk),
            LiveEvent::ToolCalls(calls) => {
                tool_calls_seen += calls.len();
                for c in calls {
                    let ack = build_tool_response_msg(
                        &c.id,
                        &c.name,
                        json!({ "ok": false, "error": "delegated tool execution disabled in ask_once" }),
                    );
                    write.send(Message::Text(ack.to_string().into())).await?;
                }
            }
            LiveEvent::SessionResumptionUpdate(h) => {
                if h.is_some() {
                    new_handle = h;
                }
            }
            LiveEvent::TurnComplete => break,
            LiveEvent::GoAway(_) => break,
            LiveEvent::Interrupted | LiveEvent::AudioPcmBase64(_) | LiveEvent::Unknown => {}
        }
    }

    let _ = write.close().await;
    Ok(LiveTurnResult {
        model: cfg.model.clone(),
        provider: cfg.provider.clone(),
        text: text_out,
        resume_handle: new_handle,
        tool_calls_seen,
        setup_ok,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    #[test]
    fn test_protocol_builders_and_parser() {
        let setup = build_setup_msg("models/gemini-live-1", "hi", Some("h123"), None);
        assert_eq!(setup["setup"]["sessionResumption"]["handle"], "h123");
        assert!(setup["setup"]["contextWindowCompression"]["slidingWindow"].is_object());

        let img = build_realtime_image_msg(&[1, 2, 3]);
        assert_eq!(img["realtimeInput"]["video"]["mimeType"], "image/jpeg");

        let aud = build_realtime_audio_msg(&[0, 0, 1, 0]);
        assert_eq!(
            aud["realtimeInput"]["audio"]["mimeType"],
            "audio/pcm;rate=16000"
        );

        assert_eq!(
            parse_server_event(r#"{"setupComplete":{}}"#),
            LiveEvent::SetupComplete
        );
        assert_eq!(
            parse_server_event(r#"{"serverContent":{"modelTurn":{"parts":[{"text":"Привет"}]}}}"#),
            LiveEvent::Text("Привет".to_string())
        );
        assert_eq!(
            parse_server_event(r#"{"sessionResumptionUpdate":{"newHandle":"tok2"}}"#),
            LiveEvent::SessionResumptionUpdate(Some("tok2".to_string()))
        );
        assert_eq!(
            parse_server_event(r#"{"serverContent":{"interrupted":true}}"#),
            LiveEvent::Interrupted
        );
        assert_eq!(
            parse_server_event(r#"{"serverContent":{"turnComplete":true}}"#),
            LiveEvent::TurnComplete
        );
    }

    #[tokio::test]
    async fn test_mock_ws_roundtrip() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            let ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
            let (mut w, mut r) = ws.split();

            // Expect setup
            let setup_msg = r.next().await.unwrap().unwrap();
            let setup_json: Value = serde_json::from_str(&setup_msg.into_text().unwrap()).unwrap();
            assert!(setup_json.get("setup").is_some());
            w.send(Message::Text(r#"{"setupComplete":{}}"#.into()))
                .await
                .unwrap();

            // Expect user turn
            let turn_msg = r.next().await.unwrap().unwrap();
            let turn_json: Value = serde_json::from_str(&turn_msg.into_text().unwrap()).unwrap();
            assert_eq!(
                turn_json["clientContent"]["turns"][0]["parts"][0]["text"],
                "ping live"
            );

            // Send resumption update + tool call + expect response + reply
            w.send(Message::Text(
                r#"{"sessionResumptionUpdate":{"newHandle":"res-42"}}"#.into(),
            ))
            .await
            .unwrap();
            w.send(Message::Text(
                r#"{"toolCall":{"functionCalls":[{"id":"c1","name":"click","args":{"x":10}}]}}"#
                    .into(),
            ))
            .await
            .unwrap();
            let tool_resp = r.next().await.unwrap().unwrap();
            let tool_json: Value = serde_json::from_str(&tool_resp.into_text().unwrap()).unwrap();
            assert_eq!(
                tool_json["toolResponse"]["functionResponses"][0]["id"],
                "c1"
            );

            w.send(Message::Text(
                r#"{"serverContent":{"modelTurn":{"parts":[{"text":"pong Ё₽"}]}}}"#.into(),
            ))
            .await
            .unwrap();
            w.send(Message::Text(
                r#"{"serverContent":{"turnComplete":true}}"#.into(),
            ))
            .await
            .unwrap();
        });

        let cfg = RealtimeConfig {
            model: "models/gemini-live-1".to_string(),
            ws_url: format!("ws://{addr}"),
            api_key: None,
            provider: "mock".to_string(),
            key_source: "test".to_string(),
            use_query_key: false,
        };
        let res = ask_once(&cfg, "system", "ping live", None, Duration::from_secs(5))
            .await
            .unwrap();
        server.await.unwrap();

        assert!(res.setup_ok);
        assert_eq!(res.text, "pong Ё₽");
        assert_eq!(res.resume_handle.as_deref(), Some("res-42"));
        assert_eq!(res.tool_calls_seen, 1);
    }
}
