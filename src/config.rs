use serde::{Deserialize, Serialize};
use std::path::PathBuf;

pub const DEFAULT_BASE_URL: &str = "https://teambuff.nixrunner.dev/v1";
pub const DEFAULT_FAST_MODEL: &str = "gpt-6.1-terra";
pub const DEFAULT_FALLBACK_MODEL: &str = "gpt-6-luna";
pub const DEFAULT_DEEP_MODEL: &str = "glm-5.4";
pub const DEFAULT_DECIDER_MODEL: &str = "gpt-6-luna";
pub const DEFAULT_LIVE_MODEL: &str = "google/gemini-live-1";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    pub base_url: String,
    #[serde(skip_serializing)]
    api_key: Option<String>,
    pub key_source: String,
    pub fast_model: String,
    pub fallback_model: String,
    pub deep_model: String,
    pub decider_model: String,
    pub live_model: String,
}

impl Config {
    pub fn load() -> Self {
        let mut base_url = std::env::var("TEAMBUFF_BASE_URL")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_BASE_URL.to_string());
        let mut api_key = std::env::var("TEAMBUFF_API_KEY")
            .ok()
            .filter(|s| !s.trim().is_empty());
        let mut key_source = if api_key.is_some() {
            "env:TEAMBUFF_API_KEY".to_string()
        } else {
            "missing".to_string()
        };

        if let Some(oc_path) = opencode_config_path() {
            if let Ok(raw) = std::fs::read_to_string(&oc_path) {
                if let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) {
                    let tb = val
                        .get("providers")
                        .and_then(|p| p.get("teambuff"))
                        .or_else(|| val.get("provider").and_then(|p| p.get("teambuff")));
                    if let Some(tb) = tb {
                        let settings = tb.get("settings").or_else(|| tb.get("options"));
                        if let Some(s) = settings {
                            if let Some(u) = s.get("baseURL").and_then(|v| v.as_str()) {
                                if !u.trim().is_empty()
                                    && std::env::var("TEAMBUFF_BASE_URL").is_err()
                                {
                                    base_url = u.trim_end_matches('/').to_string();
                                }
                            }
                            if api_key.is_none() {
                                if let Some(k) = s.get("apiKey").and_then(|v| v.as_str()) {
                                    let trimmed = k.trim();
                                    if !trimmed.is_empty() {
                                        if let Some(env_name) = extract_env_ref(trimmed) {
                                            if let Ok(ev) = std::env::var(env_name) {
                                                if !ev.trim().is_empty() {
                                                    api_key = Some(ev.trim().to_string());
                                                    key_source =
                                                        format!("opencode.json->env:{env_name}");
                                                }
                                            }
                                        } else {
                                            api_key = Some(trimmed.to_string());
                                            key_source =
                                                format!("opencode.json ({})", oc_path.display());
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        // Normalize base_url to end with /v1 if it points at teambuff root.
        let base_url = normalize_base_url(&base_url);

        Self {
            base_url,
            api_key,
            key_source,
            fast_model: std::env::var("PANEFLY_FAST_MODEL")
                .ok()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| DEFAULT_FAST_MODEL.to_string()),
            fallback_model: DEFAULT_FALLBACK_MODEL.to_string(),
            deep_model: std::env::var("PANEFLY_DEEP_MODEL")
                .ok()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| DEFAULT_DEEP_MODEL.to_string()),
            decider_model: DEFAULT_DECIDER_MODEL.to_string(),
            live_model: DEFAULT_LIVE_MODEL.to_string(),
        }
    }

    pub fn api_key(&self) -> Option<&str> {
        self.api_key.as_deref()
    }

    pub fn has_api_key(&self) -> bool {
        self.api_key.as_ref().is_some_and(|k| !k.is_empty())
    }

    pub fn masked_key_status(&self) -> String {
        match &self.api_key {
            Some(k) if k.len() >= 8 => {
                format!("present (len={}, src={})", k.len(), self.key_source)
            }
            Some(k) => format!("present (len={}, src={})", k.len(), self.key_source),
            None => "missing".to_string(),
        }
    }

    pub fn chat_completions_url(&self) -> String {
        format!("{}/chat/completions", self.base_url.trim_end_matches('/'))
    }

    pub fn models_url(&self) -> String {
        format!("{}/models", self.base_url.trim_end_matches('/'))
    }
}

fn extract_env_ref(raw: &str) -> Option<&str> {
    raw.strip_prefix("{env:")
        .and_then(|s| s.strip_suffix('}'))
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
}

fn normalize_base_url(raw: &str) -> String {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.ends_with("/v1") {
        trimmed.to_string()
    } else if trimmed.contains("teambuff.nixrunner.dev") && !trimmed.contains("/v") {
        format!("{trimmed}/v1")
    } else {
        trimmed.to_string()
    }
}

pub fn opencode_config_path() -> Option<PathBuf> {
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)?;
    Some(home.join(".config").join("opencode").join("opencode.json"))
}

pub fn app_data_dir() -> PathBuf {
    #[cfg(windows)]
    {
        let base = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| {
                std::env::var_os("USERPROFILE")
                    .map(PathBuf::from)
                    .map(|h| h.join("AppData").join("Local"))
            })
            .unwrap_or_else(std::env::temp_dir);
        return base.join("panefly");
    }
    #[cfg(target_os = "macos")]
    {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        return home
            .join("Library")
            .join("Application Support")
            .join("panefly");
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if let Some(xdg) = std::env::var_os("XDG_DATA_HOME") {
            let p = PathBuf::from(xdg);
            if p.is_absolute() {
                return p.join("panefly");
            }
        }
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        home.join(".local").join("share").join("panefly")
    }
}
