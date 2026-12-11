use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct TtsConfig {
    pub base_url: String,
    pub api_key: String,
    pub use_decision_model: bool,
    pub decision_model: String,
    pub decision_instructions: String,
    pub llm_model: String,
    pub llm_filter_prompt: String,
    pub use_separate_tts_endpoint: bool,
    pub tts_base_url: String,
    pub tts_api_key: String,
    pub model: String,
    pub voice: String,
    pub response_format: String,
    pub speed: f32,
    pub prepend_book_title: bool,
    pub prepend_volume: bool,
}

impl Default for TtsConfig {
    fn default() -> Self {
        Self {
            base_url: "https://openrouter.ai/api/v1".to_string(),
            api_key: String::new(),
            use_decision_model: true,
            decision_model: "perplexity/pplx-decider-v1.3:free".to_string(),
            decision_instructions: "Return true if this segment is actual story/book content (Prologue, Chapters, Epilogue, Afterword, Short Stories). Return false if it is front/back matter (Cover, Title page, Copyright, Table of Contents, Dedication, Acknowledgements, About the Author, Note, or Illustration-only).".to_string(),
            llm_model: "openai/gpt-4o-mini".to_string(),
            llm_filter_prompt: "You are preparing an audiobook. Below is a list of document segments with their index, title, character count, and text preview.\nReturn ONLY a JSON array of integer indices to KEEP (actual story/content chapters: Prologue, Chapters, Epilogue, Afterword, Short Stories).\nExclude Copyright pages, Table of Contents, Cover/Title pages, and tiny Illustration-only pages.".to_string(),
            use_separate_tts_endpoint: true,
            tts_base_url: "http://127.0.0.1:7788/v1".to_string(),
            tts_api_key: String::new(),
            model: "supertonic-3".to_string(),
            voice: "F1".to_string(),
            response_format: "wav".to_string(),
            speed: 1.0,
            prepend_book_title: false,
            prepend_volume: false,
        }
    }
}

impl TtsConfig {
    pub fn active_tts_base_url(&self) -> &str {
        if self.use_separate_tts_endpoint {
            &self.tts_base_url
        } else {
            &self.base_url
        }
    }

    pub fn active_tts_api_key(&self) -> &str {
        if self.use_separate_tts_endpoint {
            &self.tts_api_key
        } else {
            &self.api_key
        }
    }
}

#[derive(Debug, Serialize)]
struct SpeechRequest<'a> {
    model: &'a str,
    input: &'a str,
    voice: &'a str,
    response_format: &'a str,
    speed: f32,
}

#[derive(Debug, Deserialize)]
struct ModelsResponse {
    data: Vec<ModelEntry>,
}

#[derive(Debug, Deserialize)]
struct ModelEntry {
    id: String,
}

#[derive(Debug, Deserialize)]
struct VoicesResponse {
    #[serde(default)]
    voices: Vec<serde_json::Value>,
    #[serde(default)]
    styles: Vec<serde_json::Value>,
}

/// Fetch available voices from `GET {base_url}/audio/voices` or `GET {base_url}/styles`
/// (e.g. Supertonic), falling back to standard OpenAI voices if neither is exposed.
pub async fn fetch_voices(client: &reqwest::Client, base_url: &str, api_key: &str) -> Result<Vec<String>> {
    let base = base_url.trim_end_matches('/');
    for endpoint in ["audio/voices", "styles"] {
        let url = format!("{base}/{endpoint}");
        let mut req = client.get(&url);
        if !api_key.trim().is_empty() {
            req = req.bearer_auth(api_key.trim());
        }
        if let Ok(resp) = req.send().await {
            if resp.status().is_success() {
                if let Ok(parsed) = resp.json::<VoicesResponse>().await {
                    let items = if !parsed.voices.is_empty() {
                        parsed.voices
                    } else {
                        parsed.styles
                    };
                    let mut list: Vec<String> = items
                        .into_iter()
                        .filter_map(|v| {
                            v.as_str()
                                .map(|s| s.to_string())
                                .or_else(|| v.get("id").and_then(|s| s.as_str()).map(|s| s.to_string()))
                                .or_else(|| v.get("name").and_then(|s| s.as_str()).map(|s| s.to_string()))
                        })
                        .collect();
                    if !list.is_empty() {
                        list.sort();
                        return Ok(list);
                    }
                }
            }
        }
    }

    // Standard OpenAI TTS voices fallback
    Ok(vec![
        "alloy", "ash", "ballad", "coral", "echo", "fable", "nova", "onyx", "sage", "shimmer", "verse",
    ]
    .into_iter()
    .map(String::from)
    .collect())
}

/// Fetch available models from `GET {base_url}/models`.
pub async fn fetch_models(client: &reqwest::Client, base_url: &str, api_key: &str) -> Result<Vec<String>> {
    let url = format!("{}/models", base_url.trim_end_matches('/'));
    let mut req = client.get(&url);
    if !api_key.trim().is_empty() {
        req = req.bearer_auth(api_key.trim());
    }
    tracing::info!("GET {url}");
    let resp = req
        .send()
        .await
        .map_err(|e| anyhow::anyhow!("Failed to connect to {url}: {e:#}"))?;
    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        anyhow::bail!("HTTP {status}: {body}");
    }
    let parsed: ModelsResponse = resp.json().await.context("Invalid /models JSON response")?;
    let mut ids: Vec<String> = parsed.data.into_iter().map(|m| m.id).collect();
    ids.sort();
    Ok(ids)
}

pub enum ChapterResult {
    Saved,
    Cancelled,
}

async fn wait_cancel(cancel_all: &AtomicBool, cancel_chapter: &AtomicBool) -> bool {
    loop {
        if cancel_all.load(Ordering::Relaxed) {
            return true; // cancel all
        }
        if cancel_chapter.load(Ordering::Relaxed) {
            return false; // cancel chapter only
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
}

/// Synthesize a full chapter (one or more text chunks) and save as a single audio file
/// `out_dir/{index:03}_{title}.{ext}`.
pub async fn synthesize_chapter<F>(
    client: &reqwest::Client,
    cfg: &TtsConfig,
    index: usize,
    title: &str,
    chunks: &[String],
    out_dir: &Path,
    cancel_all: &AtomicBool,
    cancel_chapter: &AtomicBool,
    mut on_chunk: F,
) -> Result<ChapterResult>
where
    F: FnMut(usize, usize),
{
    let url = format!("{}/audio/speech", cfg.active_tts_base_url().trim_end_matches('/'));
    let key = cfg.active_tts_api_key().trim();
    let total_chunks = chunks.len();
    let mut parts: Vec<Vec<u8>> = Vec::with_capacity(total_chunks);

    for (chunk_i, chunk) in chunks.iter().enumerate() {
        if cancel_all.load(Ordering::Relaxed) {
            anyhow::bail!("Cancelled by user");
        }
        if cancel_chapter.load(Ordering::Relaxed) {
            return Ok(ChapterResult::Cancelled);
        }
        on_chunk(chunk_i + 1, total_chunks);
        let body = SpeechRequest {
            model: cfg.model.trim(),
            input: chunk,
            voice: cfg.voice.trim(),
            response_format: cfg.response_format.trim(),
            speed: cfg.speed,
        };

        let mut req = client.post(&url).json(&body);
        if !key.is_empty() {
            req = req.bearer_auth(key);
        }

        tracing::info!("POST {url} (model={}, voice={}, format={})", body.model, body.voice, body.response_format);
        let resp = tokio::select! {
            r = req.send() => r.map_err(|e| anyhow::anyhow!("Failed to send TTS request to {url}: {e:#}"))?,
            is_all = wait_cancel(cancel_all, cancel_chapter) => {
                if is_all {
                    anyhow::bail!("Cancelled by user");
                } else {
                    return Ok(ChapterResult::Cancelled);
                }
            }
        };
        if !resp.status().is_success() {
            let status = resp.status();
            let err_body = resp.text().await.unwrap_or_default();
            anyhow::bail!("TTS error HTTP {status}: {err_body}");
        }

        let bytes = tokio::select! {
            b = resp.bytes() => b.context("Failed to read audio bytes")?,
            is_all = wait_cancel(cancel_all, cancel_chapter) => {
                if is_all {
                    anyhow::bail!("Cancelled by user");
                } else {
                    return Ok(ChapterResult::Cancelled);
                }
            }
        };
        parts.push(bytes.to_vec());
    }

    let merged = if parts.len() == 1 {
        parts.into_iter().next().unwrap_or_default()
    } else if cfg.response_format.eq_ignore_ascii_case("wav") {
        merge_wav_parts(&parts)
    } else {
        merge_with_ffmpeg(&parts, cfg.response_format.trim())
            .unwrap_or_else(|| parts.into_iter().flatten().collect())
    };

    let safe_title: String = title
        .chars()
        .map(|c| if c.is_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .take(50)
        .collect();
    let clean_title = safe_title.trim_matches('_');
    let clean_title = if clean_title.is_empty() { "chapter" } else { clean_title };

    let filename = format!("{:03}_{}.{}", index, clean_title, cfg.response_format);
    std::fs::create_dir_all(out_dir).context("Failed to create book output folder")?;
    let out_path = out_dir.join(filename);
    std::fs::write(&out_path, &merged).context("Failed to write audio file")?;
    Ok(ChapterResult::Saved)
}

/// Find the `(data_header_offset, pcm_start_offset, pcm_len)` of the `"data"` subchunk in a RIFF/WAVE buffer.
fn find_wav_data_chunk(bytes: &[u8]) -> Option<(usize, usize, usize)> {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return None;
    }
    let mut pos = 12usize;
    while pos + 8 <= bytes.len() {
        let id = &bytes[pos..pos + 4];
        let size = u32::from_le_bytes([bytes[pos + 4], bytes[pos + 5], bytes[pos + 6], bytes[pos + 7]]) as usize;
        let data_start = pos + 8;
        if id == b"data" {
            let clamped = size.min(bytes.len().saturating_sub(data_start));
            return Some((pos, data_start, clamped));
        }
        // RIFF chunks are word-aligned (padded to even byte count)
        let advance = 8 + size + (size & 1);
        if advance == 0 {
            break;
        }
        pos = pos.saturating_add(advance);
    }
    None
}

/// Merge multiple WAV byte buffers by preserving the first file's header up to its `"data"` chunk,
/// appending each part's actual PCM payload, and updating RIFF/data sizes.
fn merge_wav_parts(parts: &[Vec<u8>]) -> Vec<u8> {
    let Some(first) = parts.first() else {
        return Vec::new();
    };
    let Some((data_hdr_pos, first_pcm_start, _)) = find_wav_data_chunk(first) else {
        return parts.iter().flatten().copied().collect();
    };

    let mut out = first[..first_pcm_start].to_vec();
    let mut total_pcm_len = 0usize;
    for part in parts {
        if let Some((_, pcm_start, pcm_len)) = find_wav_data_chunk(part) {
            out.extend_from_slice(&part[pcm_start..pcm_start + pcm_len]);
            total_pcm_len += pcm_len;
        }
    }

    let riff_size = (out.len().saturating_sub(8) as u32).to_le_bytes();
    let data_size = (total_pcm_len as u32).to_le_bytes();
    out[4..8].copy_from_slice(&riff_size);
    out[data_hdr_pos + 4..data_hdr_pos + 8].copy_from_slice(&data_size);
    out
}

/// Merge non-WAV audio chunks cleanly via `ffmpeg -f concat` if `ffmpeg` is available on PATH.
fn merge_with_ffmpeg(parts: &[Vec<u8>], ext: &str) -> Option<Vec<u8>> {
    let temp_dir = std::env::temp_dir().join(format!(
        "audiobook_craft_merge_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&temp_dir).ok()?;

    let mut list_content = String::new();
    for (i, bytes) in parts.iter().enumerate() {
        let p = temp_dir.join(format!("part_{i:03}.{ext}"));
        if std::fs::write(&p, bytes).is_err() {
            let _ = std::fs::remove_dir_all(&temp_dir);
            return None;
        }
        list_content.push_str(&format!("file '{}'\n", p.to_string_lossy().replace('\'', "'\\''")));
    }

    let list_path = temp_dir.join("concat.txt");
    let out_path = temp_dir.join(format!("merged.{ext}"));
    if std::fs::write(&list_path, &list_content).is_err() {
        let _ = std::fs::remove_dir_all(&temp_dir);
        return None;
    }

    let ok = std::process::Command::new("ffmpeg")
        .args(["-y", "-f", "concat", "-safe", "0", "-i"])
        .arg(&list_path)
        .args(["-c", "copy"])
        .arg(&out_path)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);

    let result = if ok { std::fs::read(&out_path).ok() } else { None };
    let _ = std::fs::remove_dir_all(&temp_dir);
    result
}

/// Synthesize `text` via `POST {base_url}/audio/speech` and write to `out_dir/{index:03}_{title}.{ext}`.
pub async fn synthesize_segment(
    client: &reqwest::Client,
    cfg: &TtsConfig,
    index: usize,
    title: &str,
    text: &str,
    out_dir: &Path,
) -> Result<PathBuf> {
    let url = format!("{}/audio/speech", cfg.active_tts_base_url().trim_end_matches('/'));
    let body = SpeechRequest {
        model: cfg.model.trim(),
        input: text,
        voice: cfg.voice.trim(),
        response_format: cfg.response_format.trim(),
        speed: cfg.speed,
    };

    let mut req = client.post(&url).json(&body);
    let key = cfg.active_tts_api_key().trim();
    if !key.is_empty() {
        req = req.bearer_auth(key);
    }

    tracing::info!("POST {url} (model={}, voice={}, format={})", body.model, body.voice, body.response_format);
    let resp = req
        .send()
        .await
        .map_err(|e| anyhow::anyhow!("Failed to send TTS request to {url}: {e:#}"))?;
    if !resp.status().is_success() {
        let status = resp.status();
        let err_body = resp.text().await.unwrap_or_default();
        anyhow::bail!("TTS error HTTP {status}: {err_body}");
    }

    let bytes = resp.bytes().await.context("Failed to read audio bytes")?;
    let safe_title: String = title
        .chars()
        .map(|c| if c.is_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .take(50)
        .collect();
    let clean_title = safe_title.trim_matches('_');
    let clean_title = if clean_title.is_empty() { "chapter" } else { clean_title };

    let filename = format!("{:03}_{}.{}", index, clean_title, cfg.response_format);
    let out_path = out_dir.join(filename);
    std::fs::write(&out_path, &bytes).context("Failed to write audio file")?;
    Ok(out_path)
}

#[derive(Debug, Serialize)]
struct ChatRequest<'a> {
    model: &'a str,
    messages: Vec<ChatMessage<'a>>,
    temperature: f32,
}

#[derive(Debug, Serialize)]
struct ChatMessage<'a> {
    role: &'a str,
    content: &'a str,
}

/// Derive the Decisions API URL from a base URL (e.g. `https://openrouter.ai/api/v1` ->
/// `https://openrouter.ai/api/alpha/decisions`).
pub fn decisions_endpoint_url(base_url: &str) -> String {
    let trimmed = base_url.trim_end_matches('/');
    if let Some(root) = trimmed.strip_suffix("/api/v1") {
        format!("{root}/api/alpha/decisions")
    } else if let Some(root) = trimmed.strip_suffix("/v1") {
        format!("{root}/alpha/decisions")
    } else {
        format!("{trimmed}/api/alpha/decisions")
    }
}

/// Format the spoken intro prepended to the start of a book's first chapter.
pub fn format_audio_intro(
    title: Option<&str>,
    volume: Option<&str>,
    include_title: bool,
    include_volume: bool,
) -> Option<String> {
    let t = title.filter(|_| include_title).map(str::trim).filter(|s| !s.is_empty());
    let v = volume.filter(|_| include_volume).map(str::trim).filter(|s| !s.is_empty());

    match (t, v) {
        (Some(title), Some(vol)) => {
            let t_lc = title.to_ascii_lowercase();
            let v_lc = vol.to_ascii_lowercase();
            let already_has_vol = t_lc.contains(&format!("volume {v_lc}"))
                || t_lc.contains(&format!("vol. {v_lc}"))
                || t_lc.contains(&format!("vol {v_lc}"));
            if already_has_vol {
                Some(format!("{title}.\n\n"))
            } else {
                Some(format!("{title}, Volume {vol}.\n\n"))
            }
        }
        (Some(title), None) => Some(format!("{title}.\n\n")),
        (None, Some(vol)) => Some(format!("Volume {vol}.\n\n")),
        (None, None) => None,
    }
}

/// Stage-2 LM fallback: extract clean book title and volume number from filename, metadata, and opening text.
pub async fn extract_title_volume_with_llm(
    client: &reqwest::Client,
    base_url: &str,
    api_key: &str,
    model: &str,
    file_name: &str,
    meta_title: Option<&str>,
    sample_text: &str,
) -> Result<(Option<String>, Option<String>, Option<f64>)> {
    let url = format!("{}/chat/completions", base_url.trim_end_matches('/'));
    let preview: String = sample_text.chars().take(500).collect();
    let prompt = format!(
        "Extract the clean book title (without release tags or volume suffix) and volume number (digits only, or null if standalone/unknown).\n\
         Filename: {file_name}\n\
         Metadata Title: {}\n\
         Opening Text: {preview}\n\n\
         Respond with ONLY JSON: {{\"title\": \"...\", \"volume\": \"...\" or null}}",
        meta_title.unwrap_or("(none)")
    );

    let body = ChatRequest {
        model: model.trim(),
        messages: vec![ChatMessage {
            role: "user",
            content: &prompt,
        }],
        temperature: 0.0,
    };

    let mut req = client.post(&url).json(&body);
    if !api_key.trim().is_empty() {
        req = req.bearer_auth(api_key.trim());
    }
    let resp = req
        .send()
        .await
        .map_err(|e| anyhow::anyhow!("Failed to connect to {url}: {e:#}"))?;
    if !resp.status().is_success() {
        let status = resp.status();
        let err_body = resp.text().await.unwrap_or_default();
        anyhow::bail!("LM metadata extraction error HTTP {status}: {err_body}");
    }

    let raw: serde_json::Value = resp.json().await.context("Invalid chat completion JSON")?;
    let cost = raw["usage"]["cost"].as_f64();
    let content = raw["choices"][0]["message"]["content"]
        .as_str()
        .unwrap_or("{}");
    let start = content.find('{').unwrap_or(0);
    let end = content.rfind('}').map(|i| i + 1).unwrap_or(content.len());
    let val: serde_json::Value =
        serde_json::from_str(&content[start..end]).context("Invalid JSON from LM metadata extraction")?;

    let title = val["title"]
        .as_str()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let volume = match &val["volume"] {
        serde_json::Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("null") {
                None
            } else {
                Some(trimmed.to_string())
            }
        }
        serde_json::Value::Number(n) => Some(n.to_string()),
        _ => None,
    };
    Ok((title, volume, cost))
}

/// Zero-error parser for LLM / decision-model chapter index responses.
/// Accepts `[1, 2]`, `{"keep": [1, 2]}`, markdown-fenced JSON, or plain number lists.
pub fn parse_keep_indices(content: &str) -> Result<Vec<usize>> {
    let trimmed = content.trim();
    if let Ok(arr) = serde_json::from_str::<Vec<usize>>(trimmed) {
        return Ok(arr);
    }
    if let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed) {
        if let Some(obj) = val.as_object() {
            for v in obj.values() {
                if let Some(arr) = v.as_array() {
                    let nums: Vec<usize> = arr
                        .iter()
                        .filter_map(|x| x.as_u64().map(|n| n as usize))
                        .collect();
                    return Ok(nums);
                }
            }
        }
    }
    if let (Some(start), Some(end)) = (trimmed.find('['), trimmed.rfind(']')) {
        if end >= start {
            if let Ok(arr) = serde_json::from_str::<Vec<usize>>(&trimmed[start..=end]) {
                return Ok(arr);
            }
        }
    }
    let nums: Vec<usize> = trimmed
        .split(|c: char| !c.is_ascii_digit())
        .filter(|s| !s.is_empty())
        .filter_map(|s| s.parse::<usize>().ok())
        .collect();
    if !nums.is_empty() {
        return Ok(nums);
    }
    anyhow::bail!("Could not parse chapter indices from LLM response")
}

/// Ask the Decision Model (`/api/alpha/decisions`) or LLM (`/chat/completions`) which segment
/// indices are actual story/content chapters vs front/back matter.
pub async fn filter_story_chapters(
    client: &reqwest::Client,
    base_url: &str,
    api_key: &str,
    use_decision_model: bool,
    model: &str,
    custom_prompt: &str,
    summaries: &[(usize, String, usize, String)],
) -> Result<(Vec<usize>, Option<f64>)> {
    if use_decision_model {
        return filter_with_decisions_api(client, base_url, api_key, model, custom_prompt, summaries).await;
    }

    let url = format!("{}/chat/completions", base_url.trim_end_matches('/'));
    let mut list_text = String::new();
    for (idx, title, chars, preview) in summaries {
        list_text.push_str(&format!("[{idx}] \"{title}\" ({chars} chars): {preview}\n"));
    }

    let prompt = format!(
        "{custom_prompt}\n\nSegments:\n{list_text}\nRespond with ONLY a JSON array like [2, 4, 5, 6]."
    );

    let body = ChatRequest {
        model: model.trim(),
        messages: vec![ChatMessage {
            role: "user",
            content: &prompt,
        }],
        temperature: 0.0,
    };

    let mut req = client.post(&url).json(&body);
    if !api_key.trim().is_empty() {
        req = req.bearer_auth(api_key.trim());
    }

    tracing::info!("POST {url} (model={}) for chapter filtering", body.model);
    let resp = req
        .send()
        .await
        .map_err(|e| anyhow::anyhow!("Failed to connect to {url}: {e:#}"))?;
    if !resp.status().is_success() {
        let status = resp.status();
        let err_body = resp.text().await.unwrap_or_default();
        anyhow::bail!("LLM error HTTP {status}: {err_body}");
    }

    let raw: serde_json::Value = resp.json().await.context("Invalid chat completion JSON")?;
    let cost = raw["usage"]["cost"].as_f64();
    let content = raw["choices"][0]["message"]["content"]
        .as_str()
        .unwrap_or("[]");

    Ok((parse_keep_indices(content)?, cost))
}

async fn filter_with_decisions_api(
    client: &reqwest::Client,
    base_url: &str,
    api_key: &str,
    model: &str,
    custom_prompt: &str,
    summaries: &[(usize, String, usize, String)],
) -> Result<(Vec<usize>, Option<f64>)> {
    let url = decisions_endpoint_url(base_url);
    let instructions = format!(
        "Return true if this segment is actual story/book content (Prologue, Chapters, Epilogue, Afterword, Short Stories). \
         Return false if it is front/back matter (Cover, Title page, Copyright, Table of Contents, Dedication, Acknowledgements, About the Author, Note, or Illustration-only).\n{}",
        custom_prompt.trim()
    );

    tracing::info!(
        "POST {url} (model={}) for {} segment(s) via Decisions API",
        model.trim(),
        summaries.len()
    );

    let sem = std::sync::Arc::new(tokio::sync::Semaphore::new(8));
    let mut set = tokio::task::JoinSet::new();

    for (idx, title, chars, preview) in summaries.iter().cloned() {
        let client = client.clone();
        let url = url.clone();
        let api_key = api_key.trim().to_string();
        let model = model.trim().to_string();
        let instructions = instructions.clone();
        let sem = sem.clone();

        set.spawn(async move {
            let _permit = sem.acquire().await.map_err(|e| anyhow::anyhow!("{e}"))?;
            let state = format!("Segment: \"{title}\" ({chars} characters)\nPreview: {preview}");
            let payload = serde_json::json!({
                "model": model,
                "state": state,
                "questions": {
                    "keep": {
                        "type": "noul",
                        "instructions": instructions,
                    }
                }
            });

            let mut req = client.post(&url).json(&payload);
            if !api_key.is_empty() {
                req = req.bearer_auth(&api_key);
            }
            let resp = req
                .send()
                .await
                .map_err(|e| anyhow::anyhow!("Failed to connect to {url}: {e:#}"))?;
            if !resp.status().is_success() {
                let status = resp.status();
                let err_body = resp.text().await.unwrap_or_default();
                anyhow::bail!("Decisions API error HTTP {status}: {err_body}");
            }
            let val: serde_json::Value = resp.json().await.context("Invalid Decisions API JSON")?;
            let cost = val["usage"]["cost"].as_f64();
            let ans = &val["answers"]["keep"];
            let keep = ans["noul"]
                .as_f64()
                .map(|p| p >= 0.5)
                .or_else(|| ans["value"].as_bool())
                .unwrap_or(false);
            Ok::<(usize, bool, Option<f64>), anyhow::Error>((idx, keep, cost))
        });
    }

    let mut kept = Vec::new();
    let mut total_cost = 0.0_f64;
    let mut has_cost = false;
    while let Some(res) = set.join_next().await {
        let (idx, keep, cost) = res.map_err(|e| anyhow::anyhow!("Task join error: {e}"))??;
        if let Some(c) = cost {
            total_cost += c;
            has_cost = true;
        }
        if keep {
            kept.push(idx);
        }
    }
    kept.sort_unstable();
    Ok((kept, has_cost.then_some(total_cost)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_wav(pcm: &[u8], extra_chunk: bool) -> Vec<u8> {
        let mut body = Vec::new();
        body.extend_from_slice(b"WAVE");
        body.extend_from_slice(b"fmt ");
        body.extend_from_slice(&16u32.to_le_bytes());
        body.extend_from_slice(&[1, 0, 1, 0, 0x80, 0x3e, 0, 0, 0, 0x7d, 0, 0, 2, 0, 16, 0]);
        if extra_chunk {
            body.extend_from_slice(b"LIST");
            body.extend_from_slice(&4u32.to_le_bytes());
            body.extend_from_slice(b"INFO");
        }
        body.extend_from_slice(b"data");
        body.extend_from_slice(&(pcm.len() as u32).to_le_bytes());
        body.extend_from_slice(pcm);

        let mut out = Vec::new();
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&(body.len() as u32).to_le_bytes());
        out.extend_from_slice(&body);
        out
    }

    #[test]
    fn test_merge_wav_parts_with_extra_chunks() {
        let w1 = make_wav(&[1, 2, 3, 4], true);
        let w2 = make_wav(&[5, 6, 7, 8], true);
        let merged = merge_wav_parts(&[w1, w2]);
        let (_, pcm_start, pcm_len) = find_wav_data_chunk(&merged).expect("data chunk");
        assert_eq!(pcm_len, 8);
        assert_eq!(&merged[pcm_start..pcm_start + pcm_len], &[1, 2, 3, 4, 5, 6, 7, 8]);
    }

    #[test]
    fn test_parse_keep_indices_formats() {
        assert_eq!(parse_keep_indices("[5, 6]").unwrap(), vec![5, 6]);
        assert_eq!(parse_keep_indices(r#"{"keep": [5, 6]}"#).unwrap(), vec![5, 6]);
        assert_eq!(
            parse_keep_indices("```json\n[5, 6]\n```").unwrap(),
            vec![5, 6]
        );
        assert_eq!(parse_keep_indices("Keep: 5, 6").unwrap(), vec![5, 6]);
    }

    #[test]
    fn test_decisions_endpoint_url() {
        assert_eq!(
            decisions_endpoint_url("https://openrouter.ai/api/v1"),
            "https://openrouter.ai/api/alpha/decisions"
        );
    }

    #[test]
    fn test_format_audio_intro() {
        assert_eq!(
            format_audio_intro(Some("Watership Down"), None, true, false).as_deref(),
            Some("Watership Down.\n\n")
        );
        assert_eq!(
            format_audio_intro(Some("The Eminence in Shadow"), Some("7"), true, true).as_deref(),
            Some("The Eminence in Shadow, Volume 7.\n\n")
        );
        assert_eq!(
            format_audio_intro(Some("The Eminence in Shadow, Vol. 7"), Some("7"), true, true).as_deref(),
            Some("The Eminence in Shadow, Vol. 7.\n\n")
        );
        assert_eq!(
            format_audio_intro(Some("Ignored"), Some("3"), false, true).as_deref(),
            Some("Volume 3.\n\n")
        );
    }
}
