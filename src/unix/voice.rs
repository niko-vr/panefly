//! Unix voice I/O: `say` on Mac, `espeak`/`spd-say` on Linux, plus the shared STT upload.

use anyhow::{anyhow, Result};
use serde::Serialize;
use std::path::Path;
use std::time::Duration;

use crate::config::Config;
use crate::safety::redact_secrets;

#[derive(Debug, Clone, Serialize)]
pub struct VoiceStatus {
    pub tts_backend: String,
    pub tts_voices: Vec<String>,
    pub tts_ok: bool,
    pub tts_error: Option<String>,
    pub stt_backend: String,
    pub stt_url: String,
    pub stt_model: String,
    pub stt_key_source: String,
    pub stt_configured: bool,
}

#[derive(Debug, Clone)]
pub struct SttConfig {
    pub url: String,
    pub model: String,
    api_key: Option<String>,
    pub key_source: String,
}

impl SttConfig {
    pub fn load(cfg: &Config) -> Self {
        let url = std::env::var("PANEFLY_STT_URL")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| {
                format!(
                    "{}/audio/transcriptions",
                    cfg.base_url.trim_end_matches('/')
                )
            });
        let model = std::env::var("PANEFLY_STT_MODEL")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "whisper-1".to_string());
        if let Ok(k) = std::env::var("PANEFLY_STT_API_KEY") {
            if !k.trim().is_empty() {
                return Self {
                    url,
                    model,
                    api_key: Some(k.trim().to_string()),
                    key_source: "env:PANEFLY_STT_API_KEY".to_string(),
                };
            }
        }
        if let Ok(k) = std::env::var("OPENAI_API_KEY") {
            if !k.trim().is_empty() {
                return Self {
                    url,
                    model,
                    api_key: Some(k.trim().to_string()),
                    key_source: "env:OPENAI_API_KEY".to_string(),
                };
            }
        }
        if let Some(k) = cfg.api_key() {
            return Self {
                url,
                model,
                api_key: Some(k.to_string()),
                key_source: cfg.key_source.clone(),
            };
        }
        Self {
            url,
            model,
            api_key: None,
            key_source: "missing".to_string(),
        }
    }

    pub fn api_key(&self) -> Option<&str> {
        self.api_key.as_deref()
    }
}

fn tts_command() -> Option<(&'static str, Vec<&'static str>)> {
    #[cfg(target_os = "macos")]
    {
        return Some(("say", vec![]));
    }
    #[cfg(not(target_os = "macos"))]
    {
        for (bin, args) in [
            ("spd-say", vec!["--wait"]),
            ("espeak", vec![]),
            ("espeak-ng", vec![]),
        ] {
            if which(bin) {
                return Some((bin, args));
            }
        }
        None
    }
}

fn which(name: &str) -> bool {
    std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).any(|d| d.join(name).is_file()))
        .unwrap_or(false)
}

pub fn list_voices() -> Result<Vec<String>> {
    match tts_command() {
        Some((bin, _)) => Ok(vec![bin.to_string()]),
        None => Err(anyhow!(
            "no TTS backend (install espeak/speech-dispatcher on Linux; Mac uses say)"
        )),
    }
}

pub fn voice_status(cfg: &Config) -> VoiceStatus {
    let stt = SttConfig::load(cfg);
    match list_voices() {
        Ok(voices) => VoiceStatus {
            tts_backend: voices.first().cloned().unwrap_or_else(|| "none".into()),
            tts_ok: true,
            tts_voices: voices,
            tts_error: None,
            stt_backend: "cli-mic + http-transcriptions".into(),
            stt_url: stt.url,
            stt_model: stt.model,
            stt_configured: stt.api_key.is_some(),
            stt_key_source: stt.key_source,
        },
        Err(e) => VoiceStatus {
            tts_backend: "none".into(),
            tts_voices: Vec::new(),
            tts_ok: false,
            tts_error: Some(e.to_string()),
            stt_backend: "cli-mic + http-transcriptions".into(),
            stt_url: stt.url,
            stt_model: stt.model,
            stt_configured: stt.api_key.is_some(),
            stt_key_source: stt.key_source,
        },
    }
}

pub fn speak_blocking(text: &str) -> Result<()> {
    let (bin, args) = tts_command().ok_or_else(|| anyhow!("no TTS backend"))?;
    let mut cmd = std::process::Command::new(bin);
    cmd.args(args).arg(text);
    let status = cmd.status()?;
    if status.success() {
        Ok(())
    } else {
        Err(anyhow!("{bin} failed"))
    }
}

pub fn speak_async(text: String) {
    std::thread::spawn(move || {
        let _ = speak_blocking(&text);
    });
}

pub fn speak_to_wav(text: &str, out_path: &Path) -> Result<u64> {
    #[cfg(target_os = "macos")]
    {
        let status = std::process::Command::new("say")
            .args(["-o", &out_path.to_string_lossy(), "--data-format=LEI16@22050"])
            .arg(text)
            .status()?;
        if !status.success() {
            return Err(anyhow!("say --wav failed"));
        }
        return Ok(std::fs::metadata(out_path)?.len());
    }
    #[cfg(not(target_os = "macos"))]
    {
        if which("espeak") || which("espeak-ng") {
            let bin = if which("espeak-ng") { "espeak-ng" } else { "espeak" };
            let status = std::process::Command::new(bin)
                .args(["-w", &out_path.to_string_lossy()])
                .arg(text)
                .status()?;
            if !status.success() {
                return Err(anyhow!("{bin} wav failed"));
            }
            return Ok(std::fs::metadata(out_path)?.len());
        }
        Err(anyhow!("speak --wav needs espeak or espeak-ng"))
    }
}

pub fn encode_wav_pcm16(samples: &[i16], sample_rate: u32) -> Vec<u8> {
    let data_bytes = (samples.len() * 2) as u32;
    let byte_rate = sample_rate * 2;
    let mut out = Vec::with_capacity(44 + data_bytes as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_bytes.to_le_bytes());
    for s in samples {
        out.extend_from_slice(&s.to_le_bytes());
    }
    out
}

pub fn rms_energy(samples: &[i16]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum_sq: f64 = samples
        .iter()
        .map(|&s| {
            let v = s as f64 / 32768.0;
            v * v
        })
        .sum();
    (sum_sq / samples.len() as f64).sqrt() as f32
}

pub fn mic_device_count() -> u32 {
    if which("arecord") || which("ffmpeg") || cfg!(target_os = "macos") {
        1
    } else {
        0
    }
}

pub fn record_mic_pcm16(duration: Duration) -> Result<Vec<i16>> {
    let secs = duration.as_secs_f64().clamp(0.5, 30.0);
    let tmp = std::env::temp_dir().join(format!("panefly-mic-{}.wav", std::process::id()));
    #[cfg(target_os = "macos")]
    {
        let status = std::process::Command::new("ffmpeg")
            .args([
                "-y",
                "-f",
                "avfoundation",
                "-i",
                ":0",
                "-t",
                &format!("{secs:.1}"),
                "-ac",
                "1",
                "-ar",
                "16000",
            ])
            .arg(&tmp)
            .status();
        if !matches!(status, Ok(s) if s.success()) {
            return Err(anyhow!(
                "mic capture needs ffmpeg with avfoundation; WinMM has no Mac equivalent in-process"
            ));
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let status = std::process::Command::new("arecord")
            .args([
                "-q",
                "-f",
                "S16_LE",
                "-c",
                "1",
                "-r",
                "16000",
                "-d",
                &format!("{}", secs.ceil() as u32),
            ])
            .arg(&tmp)
            .status();
        if !matches!(status, Ok(s) if s.success()) {
            return Err(anyhow!("mic capture needs arecord (alsa-utils)"));
        }
    }
    let bytes = std::fs::read(&tmp)?;
    let _ = std::fs::remove_file(&tmp);
    if bytes.len() < 44 {
        return Err(anyhow!("short wav"));
    }
    let mut samples = Vec::new();
    for chunk in bytes[44..].chunks_exact(2) {
        samples.push(i16::from_le_bytes([chunk[0], chunk[1]]));
    }
    Ok(samples)
}

pub async fn transcribe_wav(cfg: &Config, wav_bytes: &[u8], language: Option<&str>) -> Result<String> {
    let stt = SttConfig::load(cfg);
    let key = stt
        .api_key()
        .ok_or_else(|| anyhow!("STT API key missing (set PANEFLY_STT_API_KEY or OPENAI_API_KEY)"))?;

    let boundary = "----PaneflyBoundary7MA4YWxkTrZu0gW";
    let mut body = Vec::with_capacity(wav_bytes.len() + 512);
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\n{}\r\n",
            stt.model
        )
        .as_bytes(),
    );
    if let Some(lang) = language {
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"language\"\r\n\r\n{lang}\r\n"
            )
            .as_bytes(),
        );
    }
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"audio.wav\"\r\nContent-Type: audio/wav\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(wav_bytes);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()?;
    let resp = client
        .post(&stt.url)
        .bearer_auth(key)
        .header(
            reqwest::header::CONTENT_TYPE,
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(body)
        .send()
        .await
        .map_err(|e| anyhow!("STT request failed: {}", redact_secrets(&e.to_string())))?;

    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(anyhow!(
            "STT HTTP {}: {}",
            status.as_u16(),
            redact_secrets(&text.chars().take(200).collect::<String>())
        ));
    }
    let val: serde_json::Value =
        serde_json::from_str(&text).map_err(|e| anyhow!("STT bad JSON: {e}"))?;
    Ok(val
        .get("text")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_wav_header_and_rms() {
        let samples = vec![0i16, 16384, 0, -16384];
        let wav = encode_wav_pcm16(&samples, 16_000);
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(wav.len(), 44 + samples.len() * 2);
        let e = rms_energy(&samples);
        assert!(e > 0.3 && e < 0.4, "unexpected rms: {e}");
    }
}
