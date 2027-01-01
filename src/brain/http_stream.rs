use anyhow::{anyhow, Result};
use futures_util::StreamExt;
use serde_json::json;
use std::time::{Duration, Instant};

use crate::brain::{parse_action_line, ActionCmd, StepMetrics};
use crate::config::Config;
use crate::safety::redact_secrets;

const SYSTEM_PROMPT: &str = "\
You are panefly, a fast native Windows 11 desktop agent.
Respond ONLY with one action command per line (no prose, no markdown fences).
Available commands:
  press #N
  click X Y
  rclick X Y
  dclick X Y
  type \"text\"
  hotkey ctrl+c
  scroll down 5
  scroll up 5
  circle #N \"hint\"
  say \"short status\"
  wait 200
  done \"short result\"
Prefer `press #N` from the UIA element list over pixel coordinates when possible.
Coordinates X Y refer to the attached image's pixel dimensions (origin top-left).
When replying in Guide mode, emit `circle` and `say` instead of clicking.
Finish with a `done \"...\"` line.";

pub struct HttpStreamBrain {
    client: reqwest::Client,
    config: Config,
}

impl HttpStreamBrain {
    pub fn new(config: Config) -> Result<Self> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(45))
            .build()?;
        Ok(Self { client, config })
    }

    pub async fn probe_models(&self) -> Result<(u16, Vec<String>)> {
        let key = self
            .config
            .api_key()
            .ok_or_else(|| anyhow!("TEAMBUFF_API_KEY is missing"))?;
        let resp = self
            .client
            .get(self.config.models_url())
            .bearer_auth(key)
            .timeout(Duration::from_secs(10))
            .send()
            .await
            .map_err(|e| anyhow!("teambuff probe failed: {}", redact_secrets(&e.to_string())))?;
        let status = resp.status().as_u16();
        if !resp.status().is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(anyhow!(
                "teambuff /models HTTP {status}: {}",
                redact_secrets(&body.chars().take(200).collect::<String>())
            ));
        }
        let val: serde_json::Value = resp.json().await?;
        let mut ids: Vec<String> = val
            .get("data")
            .and_then(|d| d.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|m| {
                        m.get("id")
                            .and_then(|id| id.as_str())
                            .map(|s| s.to_string())
                    })
                    .collect()
            })
            .unwrap_or_default();
        ids.sort();
        Ok((status, ids))
    }

    pub async fn probe_realtime_paths(&self) -> Vec<serde_json::Value> {
        let Some(key) = self.config.api_key() else {
            return Vec::new();
        };
        let base = self.config.base_url.trim_end_matches('/');
        let mut out = Vec::new();
        for suffix in ["/realtime", "/live", "/audio/speech"] {
            let url = format!("{base}{suffix}");
            let res = self
                .client
                .get(&url)
                .bearer_auth(key)
                .timeout(Duration::from_secs(4))
                .send()
                .await;
            match res {
                Ok(r) => out.push(json!({ "path": suffix, "http_status": r.status().as_u16() })),
                Err(e) => {
                    out.push(json!({ "path": suffix, "error": redact_secrets(&e.to_string()) }))
                }
            }
        }
        out
    }

    /// Stream commands line-by-line from teambuff HTTP SSE.
    /// `on_command` fires immediately as each complete command line arrives (before the full response finishes).
    pub async fn stream_step<F>(
        &self,
        goal: &str,
        elements_text: &str,
        image_data_url: Option<&str>,
        img_size: Option<(u32, u32)>,
        guide_only: bool,
        model_override: Option<&str>,
        mut on_command: F,
    ) -> Result<(Vec<ActionCmd>, StepMetrics)>
    where
        F: FnMut(&ActionCmd),
    {
        let primary_model = model_override
            .unwrap_or(&self.config.fast_model)
            .to_string();
        match self
            .run_stream_once(
                &primary_model,
                goal,
                elements_text,
                image_data_url,
                img_size,
                guide_only,
                false,
                &mut on_command,
            )
            .await
        {
            Ok(res) => Ok(res),
            Err(err) => {
                let msg = err.to_string();
                let should_fallback = primary_model != self.config.fallback_model
                    && (msg.contains("HTTP 502")
                        || msg.contains("HTTP 503")
                        || msg.contains("HTTP 504"));
                if should_fallback {
                    self.run_stream_once(
                        &self.config.fallback_model,
                        goal,
                        elements_text,
                        image_data_url,
                        img_size,
                        guide_only,
                        true,
                        &mut on_command,
                    )
                    .await
                } else {
                    Err(err)
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_stream_once<F>(
        &self,
        model: &str,
        goal: &str,
        elements_text: &str,
        image_data_url: Option<&str>,
        img_size: Option<(u32, u32)>,
        guide_only: bool,
        used_fallback: bool,
        on_command: &mut F,
    ) -> Result<(Vec<ActionCmd>, StepMetrics)>
    where
        F: FnMut(&ActionCmd),
    {
        let key = self
            .config
            .api_key()
            .ok_or_else(|| anyhow!("TEAMBUFF_API_KEY is missing"))?;

        let mode_note = if guide_only {
            "MODE: GUIDE ONLY (do not click/type, only use `circle`, `say`, `done`)."
        } else {
            "MODE: ACT"
        };
        let size_note = match img_size {
            Some((w, h)) => format!("Image size: {w}x{h} px."),
            None => "No image attached.".to_string(),
        };
        let user_text = format!(
            "{mode_note}\n{size_note}\nGoal: {goal}\n\nUIA elements:\n{}",
            if elements_text.trim().is_empty() {
                "(none)"
            } else {
                elements_text
            }
        );

        let user_content = if let Some(url) = image_data_url {
            json!([
                { "type": "text", "text": user_text },
                { "type": "image_url", "image_url": { "url": url } }
            ])
        } else {
            json!(user_text)
        };

        let mut body = json!({
            "model": model,
            "stream": true,
            "max_tokens": 256,
            "temperature": 0.1,
            "messages": [
                { "role": "system", "content": SYSTEM_PROMPT },
                { "role": "user", "content": user_content }
            ]
        });

        if model.starts_with("gpt-6") {
            body["reasoning_effort"] = json!("none");
        }

        let t0 = Instant::now();
        let resp = self
            .client
            .post(self.config.chat_completions_url())
            .bearer_auth(key)
            .json(&body)
            .send()
            .await
            .map_err(|e| anyhow!("request failed: {}", redact_secrets(&e.to_string())))?;

        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            return Err(anyhow!(
                "HTTP {}: {}",
                status.as_u16(),
                redact_secrets(&text.chars().take(240).collect::<String>())
            ));
        }

        let mut stream = resp.bytes_stream();
        let mut sse_buf = String::new();
        let mut line_buf = String::new();
        let mut raw_output = String::new();
        let mut cmds: Vec<ActionCmd> = Vec::new();
        let mut ttft_ms: Option<f64> = None;
        let mut first_action_ms: Option<f64> = None;

        while let Some(chunk) = stream.next().await {
            let bytes =
                chunk.map_err(|e| anyhow!("stream error: {}", redact_secrets(&e.to_string())))?;
            sse_buf.push_str(&String::from_utf8_lossy(&bytes));

            while let Some(nl) = sse_buf.find('\n') {
                let line = sse_buf[..nl].trim().to_string();
                sse_buf.drain(..=nl);
                if !line.starts_with("data:") {
                    continue;
                }
                let payload = line[5..].trim();
                if payload == "[DONE]" {
                    continue;
                }
                let Ok(val) = serde_json::from_str::<serde_json::Value>(payload) else {
                    continue;
                };
                let delta = val
                    .get("choices")
                    .and_then(|c| c.get(0))
                    .and_then(|c| c.get("delta"))
                    .and_then(|d| d.get("content"))
                    .and_then(|t| t.as_str());
                if let Some(piece) = delta {
                    if ttft_ms.is_none() && !piece.is_empty() {
                        ttft_ms = Some(t0.elapsed().as_secs_f64() * 1000.0);
                    }
                    raw_output.push_str(piece);
                    line_buf.push_str(piece);

                    while let Some(cmd_nl) = line_buf.find('\n') {
                        let cmd_line = line_buf[..cmd_nl].to_string();
                        line_buf.drain(..=cmd_nl);
                        if let Some(cmd) = parse_action_line(&cmd_line) {
                            if first_action_ms.is_none() {
                                first_action_ms = Some(t0.elapsed().as_secs_f64() * 1000.0);
                            }
                            on_command(&cmd);
                            cmds.push(cmd);
                        }
                    }
                }
            }
        }

        if !line_buf.trim().is_empty() {
            if let Some(cmd) = parse_action_line(&line_buf) {
                if first_action_ms.is_none() {
                    first_action_ms = Some(t0.elapsed().as_secs_f64() * 1000.0);
                }
                on_command(&cmd);
                cmds.push(cmd);
            }
        }

        let metrics = StepMetrics {
            model: model.to_string(),
            used_fallback,
            ttft_ms: ttft_ms.unwrap_or_else(|| t0.elapsed().as_secs_f64() * 1000.0),
            first_action_ms,
            total_ms: t0.elapsed().as_secs_f64() * 1000.0,
            commands_count: cmds.len(),
            raw_output: redact_secrets(&raw_output),
        };
        Ok((cmds, metrics))
    }
}
