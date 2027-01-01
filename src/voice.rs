//! Native Windows voice I/O in pure Rust (zero Python, zero bundled models):
//! - TTS via built-in SAPI5 (`SAPI.SpVoice` COM IDispatch) — works offline immediately.
//! - Mic recording via `winmm.dll` (`waveIn*`, 16 kHz mono PCM16 WAV).
//! - Pluggable STT via OpenAI-compatible `/v1/audio/transcriptions` endpoint.

use anyhow::{anyhow, Result};
use serde::Serialize;
use std::ffi::c_void;
use std::path::Path;
use std::ptr;
use std::time::{Duration, Instant};
use windows::core::{Interface, BSTR, GUID, PCWSTR, VARIANT};
use windows::Win32::System::Com::{
    CLSIDFromProgID, CoCreateInstance, CoInitializeEx, CoUninitialize, IDispatch, CLSCTX_ALL,
    COINIT_APARTMENTTHREADED, DISPATCH_METHOD, DISPATCH_PROPERTYGET, DISPATCH_PROPERTYPUT,
    DISPATCH_PROPERTYPUTREF, DISPPARAMS,
};

use crate::config::Config;
use crate::safety::redact_secrets;

const DISPID_PROPERTYPUT: i32 = -3;
const SSFM_CREATE_FOR_WRITE: i32 = 3;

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

pub fn voice_status(cfg: &Config) -> VoiceStatus {
    let stt = SttConfig::load(cfg);
    match list_voices() {
        Ok(voices) => VoiceStatus {
            tts_backend: "windows-sapi5".to_string(),
            tts_ok: !voices.is_empty(),
            tts_voices: voices,
            tts_error: None,
            stt_backend: "winmm-pcm16 + http-transcriptions".to_string(),
            stt_url: stt.url,
            stt_model: stt.model,
            stt_configured: stt.api_key.is_some(),
            stt_key_source: stt.key_source,
        },
        Err(e) => VoiceStatus {
            tts_backend: "windows-sapi5".to_string(),
            tts_voices: Vec::new(),
            tts_ok: false,
            tts_error: Some(redact_secrets(&e.to_string())),
            stt_backend: "winmm-pcm16 + http-transcriptions".to_string(),
            stt_url: stt.url,
            stt_model: stt.model,
            stt_configured: stt.api_key.is_some(),
            stt_key_source: stt.key_source,
        },
    }
}

// ---------------------------------------------------------------------------
// SAPI5 COM IDispatch helpers
// ---------------------------------------------------------------------------

struct ComGuard(bool);

impl ComGuard {
    fn init() -> Self {
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        Self(hr.is_ok())
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

fn wide_nul(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

unsafe fn create_dispatch(prog_id: &str) -> Result<IDispatch> {
    let pid = wide_nul(prog_id);
    let clsid = CLSIDFromProgID(PCWSTR(pid.as_ptr()))
        .map_err(|e| anyhow!("CLSIDFromProgID({prog_id}): {e}"))?;
    let disp: IDispatch = CoCreateInstance(&clsid, None, CLSCTX_ALL)
        .map_err(|e| anyhow!("CoCreateInstance({prog_id}): {e}"))?;
    Ok(disp)
}

unsafe fn disp_id(disp: &IDispatch, name: &str) -> Result<i32> {
    let w = wide_nul(name);
    let ptrs = [PCWSTR(w.as_ptr())];
    let mut id = 0i32;
    disp.GetIDsOfNames(&GUID::zeroed(), ptrs.as_ptr(), 1, 0x0409, &mut id)
        .map_err(|e| anyhow!("GetIDsOfNames({name}): {e}"))?;
    Ok(id)
}

fn make_var_bstr(s: &str) -> VARIANT {
    VARIANT::from(BSTR::from(s))
}

fn make_var_i4(n: i32) -> VARIANT {
    VARIANT::from(n)
}

fn make_var_dispatch(d: IDispatch) -> VARIANT {
    let unk: windows::core::IUnknown = d.cast().expect("IDispatch casts to IUnknown");
    VARIANT::from(unk)
}

fn extract_bstr(v: &VARIANT) -> Option<String> {
    BSTR::try_from(v).ok().map(|b| b.to_string())
}

fn extract_i4(v: &VARIANT) -> Option<i32> {
    i32::try_from(v).ok()
}

fn extract_dispatch(v: &VARIANT) -> Option<IDispatch> {
    IDispatch::try_from(v).ok().or_else(|| {
        unsafe {
            let raw = v.as_raw();
            let anon = &raw.Anonymous.Anonymous;
            if anon.vt == 9 {
                let p = anon.Anonymous.pdispVal;
                if !p.is_null() {
                    let borrowed: &IDispatch = std::mem::transmute(&p);
                    return Some(borrowed.clone());
                }
            }
        }
        None
    })
}

unsafe fn invoke_method(
    disp: &IDispatch,
    name: &str,
    mut args_rev: Vec<VARIANT>,
) -> Result<VARIANT> {
    let id = disp_id(disp, name)?;
    let dp = DISPPARAMS {
        rgvarg: if args_rev.is_empty() {
            ptr::null_mut()
        } else {
            args_rev.as_mut_ptr()
        },
        rgdispidNamedArgs: ptr::null_mut(),
        cArgs: args_rev.len() as u32,
        cNamedArgs: 0,
    };
    let mut result = VARIANT::default();
    disp.Invoke(
        id,
        &GUID::zeroed(),
        0x0409,
        DISPATCH_METHOD,
        &dp,
        Some(&mut result),
        None,
        None,
    )
    .map_err(|e| anyhow!("Invoke({name}): {e}"))?;
    Ok(result)
}

unsafe fn get_prop(disp: &IDispatch, name: &str) -> Result<VARIANT> {
    let id = disp_id(disp, name)?;
    let dp = DISPPARAMS::default();
    let mut result = VARIANT::default();
    disp.Invoke(
        id,
        &GUID::zeroed(),
        0x0409,
        DISPATCH_PROPERTYGET,
        &dp,
        Some(&mut result),
        None,
        None,
    )
    .map_err(|e| anyhow!("get_prop({name}): {e}"))?;
    Ok(result)
}

unsafe fn put_prop_ref(disp: &IDispatch, name: &str, val: VARIANT) -> Result<()> {
    let id = disp_id(disp, name)?;
    let mut args = [val];
    let mut named = [DISPID_PROPERTYPUT];
    let dp = DISPPARAMS {
        rgvarg: args.as_mut_ptr(),
        rgdispidNamedArgs: named.as_mut_ptr(),
        cArgs: 1,
        cNamedArgs: 1,
    };
    disp.Invoke(
        id,
        &GUID::zeroed(),
        0x0409,
        DISPATCH_PROPERTYPUT | DISPATCH_PROPERTYPUTREF,
        &dp,
        None,
        None,
        None,
    )
    .map_err(|e| anyhow!("put_prop({name}): {e}"))?;
    Ok(())
}

/// Enumerate installed Windows SAPI5 TTS voices.
pub fn list_voices() -> Result<Vec<String>> {
    let _com = ComGuard::init();
    unsafe {
        let voice = create_dispatch("SAPI.SpVoice")?;
        let tokens_var = invoke_method(&voice, "GetVoices", vec![])?;
        let tokens = extract_dispatch(&tokens_var)
            .ok_or_else(|| anyhow!("GetVoices did not return a collection"))?;

        let count_var = get_prop(&tokens, "Count")?;
        let count = extract_i4(&count_var).unwrap_or(0);

        let mut out = Vec::new();
        for i in 0..count {
            let item_var = invoke_method(&tokens, "Item", vec![make_var_i4(i)])?;
            if let Some(item) = extract_dispatch(&item_var) {
                if let Ok(desc_var) = invoke_method(&item, "GetDescription", vec![]) {
                    if let Some(s) = extract_bstr(&desc_var) {
                        out.push(s);
                    }
                }
            }
        }
        Ok(out)
    }
}

/// Speak text via Windows SAPI5 on the default audio output device.
pub fn speak_blocking(text: &str) -> Result<()> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(());
    }
    let _com = ComGuard::init();
    unsafe {
        let voice = create_dispatch("SAPI.SpVoice")?;
        // COM DISPPARAMS arguments are passed in reverse order: (Flags, Text)
        let _res = invoke_method(&voice, "Speak", vec![make_var_i4(0), make_var_bstr(text)])?;
    }
    Ok(())
}

/// Fire-and-forget background speech so UI threads never block.
pub fn speak_async(text: String) {
    let trimmed = text.trim().to_string();
    if trimmed.is_empty() {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("panefly-tts".to_string())
        .spawn(move || {
            let _ = speak_blocking(&trimmed);
        });
}

/// Synthesize speech into a WAV file via `SAPI.SpFileStream` (headless, zero speaker audio).
pub fn speak_to_wav(text: &str, out_path: &Path) -> Result<u64> {
    let text = text.trim();
    if text.is_empty() {
        return Err(anyhow!("empty text"));
    }
    if let Some(parent) = out_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _com = ComGuard::init();
    unsafe {
        let voice = create_dispatch("SAPI.SpVoice")?;
        let stream = create_dispatch("SAPI.SpFileStream")?;
        let path_str = out_path.to_string_lossy().to_string();
        // Open(FileName, FileMode, DoEvents) in reverse order
        let _open = invoke_method(
            &stream,
            "Open",
            vec![
                make_var_i4(0),
                make_var_i4(SSFM_CREATE_FOR_WRITE),
                make_var_bstr(&path_str),
            ],
        )?;

        put_prop_ref(
            &voice,
            "AudioOutputStream",
            make_var_dispatch(stream.clone()),
        )?;
        let _res = invoke_method(&voice, "Speak", vec![make_var_i4(0), make_var_bstr(text)])?;
        let _close_res = invoke_method(&stream, "Close", vec![])?;
    }
    let size = std::fs::metadata(out_path)?.len();
    Ok(size)
}

// ---------------------------------------------------------------------------
// Pure-Rust WAV encoder + VAD energy helper
// ---------------------------------------------------------------------------

pub fn encode_wav_pcm16(samples: &[i16], sample_rate: u32) -> Vec<u8> {
    let data_bytes = (samples.len() * 2) as u32;
    let byte_rate = sample_rate * 2;
    let mut out = Vec::with_capacity(44 + data_bytes as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes()); // PCM chunk size
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM format
    out.extend_from_slice(&1u16.to_le_bytes()); // mono
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes()); // block align
    out.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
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

// ---------------------------------------------------------------------------
// WinMM (`winmm.dll`) 16 kHz mono PCM16 microphone capture
// ---------------------------------------------------------------------------

#[repr(C)]
struct WaveFormatEx {
    w_format_tag: u16,
    n_channels: u16,
    n_samples_per_sec: u32,
    n_avg_bytes_per_sec: u32,
    n_block_align: u16,
    w_bits_per_sample: u16,
    cb_size: u16,
}

#[repr(C)]
struct WaveHdr {
    lp_data: *mut u8,
    dw_buffer_length: u32,
    dw_bytes_recorded: u32,
    dw_user: usize,
    dw_flags: u32,
    dw_loops: u32,
    lp_next: *mut WaveHdr,
    reserved: usize,
}

const WAVE_FORMAT_PCM: u16 = 1;
const WAVE_MAPPER: u32 = u32::MAX;
const WHDR_DONE: u32 = 0x0000_0001;

#[link(name = "winmm")]
extern "system" {
    fn waveInGetNumDevs() -> u32;
    fn waveInOpen(
        phwi: *mut *mut c_void,
        u_device_id: u32,
        pwfx: *const WaveFormatEx,
        dw_callback: usize,
        dw_instance: usize,
        fdw_open: u32,
    ) -> u32;
    fn waveInPrepareHeader(hwi: *mut c_void, pwh: *mut WaveHdr, cbwh: u32) -> u32;
    fn waveInAddBuffer(hwi: *mut c_void, pwh: *mut WaveHdr, cbwh: u32) -> u32;
    fn waveInStart(hwi: *mut c_void) -> u32;
    fn waveInStop(hwi: *mut c_void) -> u32;
    fn waveInReset(hwi: *mut c_void) -> u32;
    fn waveInUnprepareHeader(hwi: *mut c_void, pwh: *mut WaveHdr, cbwh: u32) -> u32;
    fn waveInClose(hwi: *mut c_void) -> u32;
}

pub fn mic_device_count() -> u32 {
    unsafe { waveInGetNumDevs() }
}

/// Record 16 kHz mono PCM16 audio from the default microphone for `duration`.
pub fn record_mic_pcm16(duration: Duration) -> Result<Vec<i16>> {
    if mic_device_count() == 0 {
        return Err(anyhow!("no microphone input devices found"));
    }
    let sample_rate = 16_000u32;
    let total_samples = (sample_rate as f64 * duration.as_secs_f64())
        .round()
        .max(1600.0) as usize;
    let mut pcm_bytes = vec![0u8; total_samples * 2];

    let fmt = WaveFormatEx {
        w_format_tag: WAVE_FORMAT_PCM,
        n_channels: 1,
        n_samples_per_sec: sample_rate,
        n_avg_bytes_per_sec: sample_rate * 2,
        n_block_align: 2,
        w_bits_per_sample: 16,
        cb_size: 0,
    };

    unsafe {
        let mut hwi: *mut c_void = ptr::null_mut();
        let rc = waveInOpen(&mut hwi, WAVE_MAPPER, &fmt, 0, 0, 0);
        if rc != 0 || hwi.is_null() {
            return Err(anyhow!("waveInOpen failed (mmresult={rc})"));
        }

        let mut hdr = WaveHdr {
            lp_data: pcm_bytes.as_mut_ptr(),
            dw_buffer_length: pcm_bytes.len() as u32,
            dw_bytes_recorded: 0,
            dw_user: 0,
            dw_flags: 0,
            dw_loops: 0,
            lp_next: ptr::null_mut(),
            reserved: 0,
        };
        let hdr_size = std::mem::size_of::<WaveHdr>() as u32;

        let rc = waveInPrepareHeader(hwi, &mut hdr, hdr_size);
        if rc != 0 {
            let _ = waveInClose(hwi);
            return Err(anyhow!("waveInPrepareHeader failed (mmresult={rc})"));
        }
        let rc = waveInAddBuffer(hwi, &mut hdr, hdr_size);
        if rc != 0 {
            let _ = waveInUnprepareHeader(hwi, &mut hdr, hdr_size);
            let _ = waveInClose(hwi);
            return Err(anyhow!("waveInAddBuffer failed (mmresult={rc})"));
        }
        let rc = waveInStart(hwi);
        if rc != 0 {
            let _ = waveInReset(hwi);
            let _ = waveInUnprepareHeader(hwi, &mut hdr, hdr_size);
            let _ = waveInClose(hwi);
            return Err(anyhow!("waveInStart failed (mmresult={rc})"));
        }

        let deadline = Instant::now() + duration + Duration::from_millis(500);
        while (hdr.dw_flags & WHDR_DONE) == 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }

        let _ = waveInStop(hwi);
        let _ = waveInReset(hwi);
        let recorded = (hdr.dw_bytes_recorded as usize).min(pcm_bytes.len()) & !1;
        let _ = waveInUnprepareHeader(hwi, &mut hdr, hdr_size);
        let _ = waveInClose(hwi);

        let mut samples = Vec::with_capacity(recorded / 2);
        for chunk in pcm_bytes[..recorded].chunks_exact(2) {
            samples.push(i16::from_le_bytes([chunk[0], chunk[1]]));
        }
        Ok(samples)
    }
}

/// Upload a WAV buffer to an OpenAI-compatible `/v1/audio/transcriptions` endpoint.
pub async fn transcribe_wav(
    cfg: &Config,
    wav_bytes: &[u8],
    language: Option<&str>,
) -> Result<String> {
    let stt = SttConfig::load(cfg);
    let key = stt.api_key().ok_or_else(|| {
        anyhow!("STT API key missing (set PANEFLY_STT_API_KEY or OPENAI_API_KEY)")
    })?;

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
    let transcript = val
        .get("text")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    Ok(transcript)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_wav_header_and_rms() {
        let samples = vec![0i16, 16384, 0, -16384];
        let wav = encode_wav_pcm16(&samples, 16_000);
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..16], b"WAVEfmt ");
        assert_eq!(&wav[36..40], b"data");
        assert_eq!(wav.len(), 44 + samples.len() * 2);
        let rate = u32::from_le_bytes([wav[24], wav[25], wav[26], wav[27]]);
        assert_eq!(rate, 16_000);

        let e = rms_energy(&samples);
        assert!(e > 0.3 && e < 0.4, "unexpected rms: {e}");
        assert_eq!(rms_energy(&[0, 0, 0]), 0.0);
    }
}
