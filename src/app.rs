use crate::parser::{extract_book_metadata, extract_epub_cover, parse_document, BookMetadata, DocumentSegment};
use crate::tts::{
    extract_title_volume_with_llm, fetch_models, fetch_voices, filter_story_chapters,
    format_audio_intro, synthesize_chapter, synthesize_segment, ChapterResult, TtsConfig,
};
use eframe::egui;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;

enum WorkerMsg {
    LlmModelsFetched(Result<Vec<String>, String>),
    ModelsFetched(Result<Vec<String>, String>),
    VoicesFetched(Result<Vec<String>, String>),
    VoiceTested(Result<PathBuf, String>),
    ChaptersFiltered(Vec<(String, usize)>, Result<(Vec<usize>, Option<f64>), String>),
    MetadataExtracted {
        file_name: String,
        title: Option<String>,
        volume: Option<String>,
        cost: Option<f64>,
    },
    CostAdded(f64),
    ChapterDone(String, usize),
    ChapterCancelled(String, usize),
    ChapterStarted(String, usize, usize, usize),
    BookLoaded {
        file_name: String,
        path: PathBuf,
        segments: Vec<DocumentSegment>,
        metadata: BookMetadata,
        cover_rgba: Option<([usize; 2], Vec<u8>)>,
        error: Option<String>,
    },
    BooksLoadFinished(usize),
    Progress { done: usize, total: usize, status: String },
    Finished(Result<usize, String>),
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(default)]
struct SavedConfig {
    tts: TtsConfig,
    max_chars: usize,
    output_dir: Option<PathBuf>,
}

impl Default for SavedConfig {
    fn default() -> Self {
        Self {
            tts: TtsConfig::default(),
            max_chars: 4000,
            output_dir: None,
        }
    }
}

fn config_path() -> PathBuf {
    if let Some(proj) = directories::ProjectDirs::from("in", "sharadraj", "AudiobookCraft") {
        let dir = proj.config_dir();
        let _ = std::fs::create_dir_all(dir);
        return dir.join("config.json");
    }
    PathBuf::from("config.json")
}

fn load_config() -> SavedConfig {
    let std_path = config_path();
    if let Ok(data) = std::fs::read_to_string(&std_path) {
        if let Ok(cfg) = serde_json::from_str::<SavedConfig>(&data) {
            return cfg;
        }
    }
    // Fallback: migrate local dev config.json if present
    if let Ok(data) = std::fs::read_to_string("config.json") {
        if let Ok(cfg) = serde_json::from_str::<SavedConfig>(&data) {
            save_config(&cfg);
            return cfg;
        }
    }
    SavedConfig::default()
}

fn save_config(cfg: &SavedConfig) {
    if let Ok(json) = serde_json::to_string_pretty(cfg) {
        let _ = std::fs::write(config_path(), json);
    }
}

#[derive(Clone, PartialEq)]
enum QueueStatus {
    Pending,
    Running { chunk: usize, total_chunks: usize },
    Done,
    Cancelled,
    Failed(String),
}

#[derive(Clone)]
struct QueueEntry {
    file_name: String,
    index: usize,
    title: String,
    status: QueueStatus,
}

pub struct AudiobookApp {
    rt: tokio::runtime::Runtime,
    client: reqwest::Client,

    // Document state
    file_path: Option<PathBuf>,
    segments: Vec<DocumentSegment>,
    selected_idx: Option<usize>,
    max_chars: usize,
    pending_covers: Vec<(String, [usize; 2], Vec<u8>)>,
    covers: std::collections::HashMap<String, egui::TextureHandle>,
    retired_covers: Vec<(u8, egui::TextureHandle)>,
    book_meta: std::collections::HashMap<String, BookMetadata>,
    done_indices: std::collections::HashSet<(String, usize)>,

    // TTS settings
    tts: TtsConfig,
    available_decision_models: Vec<String>,
    available_llm_models: Vec<String>,
    llm_model_search: String,
    available_models: Vec<String>,
    available_voices: Vec<String>,
    output_dir: Option<PathBuf>,
    show_settings: bool,
    show_queue: bool,
    show_about: bool,

    // Job state
    is_running: bool,
    cancel_flag: Arc<AtomicBool>,
    cancel_chapter_flag: Arc<AtomicBool>,
    skipped_queue: Arc<std::sync::Mutex<std::collections::HashSet<(String, usize)>>>,
    progress: f32,
    status_text: String,
    rx: Receiver<WorkerMsg>,
    tx: Sender<WorkerMsg>,
    pending_tasks: usize,
    job_tx: Option<mpsc::Sender<DocumentSegment>>,
    queued_indices: std::collections::HashSet<(String, usize)>,
    queue_items: Vec<QueueEntry>,
    total_queued: Arc<AtomicUsize>,
    session_cost_usd: f64,
    session_cost_known: bool,
}

impl AudiobookApp {
    pub fn new(_cc: &eframe::CreationContext<'_>) -> Self {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("Failed to create tokio runtime");
        let saved = load_config();

        let (tx, rx) = mpsc::channel();
        Self {
            rt,
            client: reqwest::Client::new(),
            file_path: None,
            segments: Vec::new(),
            selected_idx: None,
            max_chars: saved.max_chars,
            pending_covers: Vec::new(),
            covers: std::collections::HashMap::new(),
            retired_covers: Vec::new(),
            book_meta: std::collections::HashMap::new(),
            done_indices: std::collections::HashSet::new(),
            tts: saved.tts,
            available_decision_models: vec![
                "perplexity/pplx-decider-v1.3:free".into(),
                "perplexity/pplx-decider-flash-v1.3:free".into(),
                "typesafe/jev-1.14".into(),
                "liquid/d1.2".into(),
                "microsoft/microsoft-decision-1.1".into(),
                "baseten/joey-1".into(),
            ],
            available_llm_models: vec![
                "openai/gpt-4o-mini".into(),
                "deepseek/deepseek-v4.1-flash".into(),
                "qwen/qwen4-35b-a3b".into(),
            ],
            llm_model_search: String::new(),
            available_models: vec![
                "tts-1".into(),
                "tts-1-hd".into(),
                "gpt-4o-mini-tts".into(),
                "supertonic".into(),
                "supertonic-2".into(),
                "supertonic-3".into(),
            ],
            available_voices: vec![
                "alloy".into(), "ash".into(), "ballad".into(), "coral".into(),
                "echo".into(), "fable".into(), "nova".into(), "onyx".into(),
                "sage".into(), "shimmer".into(), "verse".into(),
            ],
            output_dir: saved.output_dir,
            show_settings: false,
            show_queue: false,
            show_about: false,
            is_running: false,
            cancel_flag: Arc::new(AtomicBool::new(false)),
            cancel_chapter_flag: Arc::new(AtomicBool::new(false)),
            skipped_queue: Arc::new(std::sync::Mutex::new(std::collections::HashSet::new())),
            progress: 0.0,
            status_text: "Open an EPUB, MD, TXT, PDF, or DOCX file to begin.".into(),
            rx,
            tx,
            pending_tasks: 0,
            job_tx: None,
            queued_indices: std::collections::HashSet::new(),
            queue_items: Vec::new(),
            total_queued: Arc::new(AtomicUsize::new(0)),
            session_cost_usd: 0.0,
            session_cost_known: false,
        }
    }

    fn poll_worker(&mut self) {
        let mut finished = false;
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                WorkerMsg::LlmModelsFetched(Ok(models)) => {
                    self.pending_tasks = self.pending_tasks.saturating_sub(1);
                    if !models.is_empty() {
                        self.available_llm_models = models;
                        self.status_text = format!("Fetched {} LLM model(s).", self.available_llm_models.len());
                    }
                }
                WorkerMsg::LlmModelsFetched(Err(e)) => {
                    self.pending_tasks = self.pending_tasks.saturating_sub(1);
                    tracing::error!("Failed to fetch LLM models: {e}");
                    self.status_text = format!("Failed to fetch LLM models: {e}");
                }
                WorkerMsg::ModelsFetched(Ok(models)) => {
                    self.pending_tasks = self.pending_tasks.saturating_sub(1);
                    if !models.is_empty() {
                        self.available_models = models;
                        self.status_text = format!("Fetched {} models.", self.available_models.len());
                    } else {
                        self.status_text = "Endpoint returned 0 models.".into();
                    }
                }
                WorkerMsg::ModelsFetched(Err(e)) => {
                    self.pending_tasks = self.pending_tasks.saturating_sub(1);
                    tracing::error!("Failed to fetch models: {e}");
                    self.status_text = format!("Failed to fetch models: {e}");
                }
                WorkerMsg::VoicesFetched(Ok(voices)) => {
                    self.pending_tasks = self.pending_tasks.saturating_sub(1);
                    if !voices.is_empty() && !voices.contains(&self.tts.voice) {
                        self.tts.voice = voices[0].clone();
                    }
                    self.available_voices = voices;
                    tracing::info!("Loaded {} voice(s)", self.available_voices.len());
                    self.status_text = format!("Loaded {} voice(s).", self.available_voices.len());
                }
                WorkerMsg::VoicesFetched(Err(e)) => {
                    self.pending_tasks = self.pending_tasks.saturating_sub(1);
                    tracing::error!("Failed to fetch voices: {e}");
                    self.status_text = format!("Failed to fetch voices: {e}");
                }
                WorkerMsg::VoiceTested(Ok(path)) => {
                    self.pending_tasks = self.pending_tasks.saturating_sub(1);
                    tracing::info!("Voice test succeeded: {}", path.display());
                    self.status_text = format!("Playing voice test: {}", path.display());
                    std::thread::spawn(move || {
                        match rodio::OutputStream::try_default() {
                            Ok((_stream, handle)) => match std::fs::File::open(&path) {
                                Ok(file) => match handle.play_once(std::io::BufReader::new(file)) {
                                    Ok(sink) => sink.sleep_until_end(),
                                    Err(e) => tracing::warn!("Could not decode voice test {}: {e}", path.display()),
                                },
                                Err(e) => tracing::warn!("Could not open voice test {}: {e}", path.display()),
                            },
                            Err(e) => tracing::warn!("No audio output device: {e}"),
                        }
                    });
                }
                WorkerMsg::VoiceTested(Err(e)) => {
                    self.pending_tasks = self.pending_tasks.saturating_sub(1);
                    tracing::error!("Voice test failed: {e}");
                    self.status_text = format!("Voice test failed: {e}");
                }
                WorkerMsg::ChaptersFiltered(keys, Ok((keep, cost))) => {
                    self.pending_tasks = self.pending_tasks.saturating_sub(1);
                    if let Some(c) = cost {
                        self.session_cost_usd += c;
                        self.session_cost_known = true;
                    }
                    let mut kept = 0;
                    let total_scoped = keys.len();
                    for (prompt_idx, (fname, seg_idx)) in keys.into_iter().enumerate() {
                        if let Some(s) = self
                            .segments
                            .iter_mut()
                            .find(|s| s.file_name == fname && s.index == seg_idx)
                        {
                            s.selected = keep.contains(&(prompt_idx + 1));
                            if s.selected {
                                kept += 1;
                            }
                        }
                    }
                    tracing::info!("LLM kept {kept}/{total_scoped} chapters");
                    self.status_text = format!("LLM filtered: kept {kept} of {total_scoped} chapters.");
                }
                WorkerMsg::ChaptersFiltered(_, Err(e)) => {
                    self.pending_tasks = self.pending_tasks.saturating_sub(1);
                    tracing::error!("Chapter filter failed: {e}");
                    self.status_text = format!("Chapter filter failed: {e}");
                }
                WorkerMsg::MetadataExtracted {
                    file_name,
                    title,
                    volume,
                    cost,
                } => {
                    self.pending_tasks = self.pending_tasks.saturating_sub(1);
                    if let Some(c) = cost {
                        self.session_cost_usd += c;
                        self.session_cost_known = true;
                    }
                    let meta = self.book_meta.entry(file_name).or_default();
                    if let Some(t) = title {
                        meta.title = Some(t);
                    }
                    if let Some(v) = volume {
                        meta.volume = Some(v);
                    }
                }
                WorkerMsg::CostAdded(c) => {
                    self.session_cost_usd += c;
                    self.session_cost_known = true;
                }
                WorkerMsg::ChapterStarted(file_name, idx, chunk, total_chunks) => {
                    if let Some(q) = self
                        .queue_items
                        .iter_mut()
                        .find(|q| q.file_name == file_name && q.index == idx && q.status != QueueStatus::Done)
                    {
                        q.status = QueueStatus::Running { chunk, total_chunks };
                    }
                }
                WorkerMsg::ChapterDone(file_name, idx) => {
                    self.done_indices.insert((file_name.clone(), idx));
                    if let Some(q) = self
                        .queue_items
                        .iter_mut()
                        .find(|q| q.file_name == file_name && q.index == idx && q.status != QueueStatus::Done)
                    {
                        q.status = QueueStatus::Done;
                    }
                }
                WorkerMsg::ChapterCancelled(file_name, idx) => {
                    self.queued_indices.remove(&(file_name.clone(), idx));
                    if let Some(q) = self
                        .queue_items
                        .iter_mut()
                        .find(|q| q.file_name == file_name && q.index == idx && matches!(q.status, QueueStatus::Running { .. }))
                    {
                        q.status = QueueStatus::Cancelled;
                    }
                }
                WorkerMsg::BookLoaded {
                    file_name,
                    path,
                    segments,
                    metadata,
                    cover_rgba,
                    error,
                } => {
                    if let Some(err) = error {
                        tracing::error!("Parse error for {file_name}: {err}");
                        self.status_text = format!("Error loading {file_name}: {err}");
                    } else {
                        let meta_title = metadata.title.clone();
                        let sample_text = segments
                            .iter()
                            .take(3)
                            .map(|s| s.text.as_str())
                            .collect::<Vec<_>>()
                            .join("\n")
                            .chars()
                            .take(500)
                            .collect::<String>();
                        self.book_meta.insert(file_name.clone(), metadata);
                        let count = segments.len();
                        for s in segments {
                            self.segments.push(s);
                        }
                        if self.tts.prepend_book_title || self.tts.prepend_volume {
                            self.start_extract_metadata(file_name.clone(), meta_title, sample_text);
                        }
                        if self.selected_idx.is_none() && !self.segments.is_empty() {
                            self.selected_idx = Some(0);
                        }
                        if self.output_dir.is_none() {
                            self.output_dir = path.parent().map(|p| p.join("audiobook_output"));
                        }
                        if self.file_path.is_none() {
                            self.file_path = Some(path);
                        }
                        if let Some((size, rgba)) = cover_rgba {
                            self.pending_covers.push((file_name.clone(), size, rgba));
                        }
                        self.status_text = format!("Loaded {file_name} ({count} chapters)...");
                    }
                }
                WorkerMsg::BooksLoadFinished(total_files) => {
                    self.pending_tasks = self.pending_tasks.saturating_sub(1);
                    self.status_text = format!("Loaded {total_files} file(s) ({} total segments).", self.segments.len());
                }
                WorkerMsg::Progress { done, total, status } => {
                    self.progress = if total > 0 { done as f32 / total as f32 } else { 0.0 };
                    self.status_text = status;
                }
                WorkerMsg::Finished(Ok(count)) => {
                    self.progress = 1.0;
                    self.status_text = format!("Done! Generated {count} audio file(s).");
                    finished = true;
                }
                WorkerMsg::Finished(Err(e)) => {
                    tracing::error!("Conversion stopped: {e}");
                    for q in &mut self.queue_items {
                        if matches!(q.status, QueueStatus::Running { .. } | QueueStatus::Pending) {
                            if e == "Cancelled by user" {
                                q.status = QueueStatus::Cancelled;
                            } else if matches!(q.status, QueueStatus::Running { .. }) {
                                q.status = QueueStatus::Failed(e.clone());
                            }
                        }
                    }
                    self.status_text = format!("Stopped: {e}");
                    finished = true;
                }
            }
        }
        if finished {
            self.is_running = false;
            self.job_tx = None;
            self.queued_indices.clear();
        }
    }

    fn open_file(&mut self) {
        if let Some(paths) = rfd::FileDialog::new()
            .add_filter("Documents", &["epub", "md", "markdown", "txt", "pdf", "docx"])
            .pick_files()
        {
            let existing: std::collections::HashSet<String> =
                self.segments.iter().map(|s| s.file_name.clone()).collect();
            let to_load: Vec<PathBuf> = paths
                .into_iter()
                .filter(|p| {
                    let fname = p
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("Document");
                    !existing.contains(fname)
                })
                .collect();
            if to_load.is_empty() {
                self.status_text = "Selected file(s) are already loaded.".into();
                return;
            }

            let count = to_load.len();
            let max_chars = self.max_chars;
            let tx = self.tx.clone();
            self.pending_tasks += 1;
            self.status_text = format!("Loading {count} file(s) in background...");

            std::thread::spawn(move || {
                for path in to_load {
                    let file_name = path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("Document")
                        .to_string();
                    match parse_document(&path, max_chars) {
                        Ok(segments) => {
                            let metadata = extract_book_metadata(&path);
                            let cover_rgba = extract_epub_cover(&path).and_then(|bytes| {
                                let img = image::load_from_memory(&bytes).ok()?;
                                let resized = img.resize(220, 310, image::imageops::FilterType::Lanczos3);
                                let rgba = resized.to_rgba8();
                                let size = [rgba.width() as usize, rgba.height() as usize];
                                Some((size, rgba.into_raw()))
                            });
                            let _ = tx.send(WorkerMsg::BookLoaded {
                                file_name,
                                path,
                                segments,
                                metadata,
                                cover_rgba,
                                error: None,
                            });
                        }
                        Err(e) => {
                            let _ = tx.send(WorkerMsg::BookLoaded {
                                file_name,
                                path,
                                segments: Vec::new(),
                                metadata: BookMetadata::default(),
                                cover_rgba: None,
                                error: Some(e.to_string()),
                            });
                        }
                    }
                }
                let _ = tx.send(WorkerMsg::BooksLoadFinished(count));
            });
        }
    }

    fn remove_file_group(&mut self, file_name: &str) {
        self.segments.retain(|s| s.file_name != file_name);
        self.book_meta.remove(file_name);
        if let Some(tex) = self.covers.remove(file_name) {
            // Defer dropping TextureHandle so wgpu never frees a texture still referenced in this frame
            self.retired_covers.push((3, tex));
        }
        self.done_indices.retain(|(f, _)| f != file_name);
        if self.segments.is_empty() {
            self.selected_idx = None;
            self.file_path = None;
        } else if self.selected_idx.map_or(false, |idx| idx >= self.segments.len()) {
            self.selected_idx = Some(0);
        }
    }

    fn move_file_group(&mut self, file_name: &str, dir: isize) {
        let selected_key = self
            .selected_idx
            .and_then(|idx| self.segments.get(idx))
            .map(|s| (s.file_name.clone(), s.index));

        let mut groups: Vec<(String, Vec<DocumentSegment>)> = Vec::new();
        for seg in self.segments.drain(..) {
            if let Some((_, list)) = groups.iter_mut().find(|(f, _)| f == &seg.file_name) {
                list.push(seg);
            } else {
                groups.push((seg.file_name.clone(), vec![seg]));
            }
        }
        if let Some(pos) = groups.iter().position(|(f, _)| f == file_name) {
            let new_pos = (pos as isize + dir).clamp(0, groups.len().saturating_sub(1) as isize) as usize;
            groups.swap(pos, new_pos);
        }
        for (_, list) in groups {
            for s in list {
                self.segments.push(s);
            }
        }
        if let Some((sel_file, sel_idx)) = selected_key {
            self.selected_idx = self
                .segments
                .iter()
                .position(|s| s.file_name == sel_file && s.index == sel_idx);
        }
    }

    fn start_fetch_llm_models(&mut self) {
        let tx = self.tx.clone();
        self.pending_tasks += 1;
        let client = self.client.clone();
        let base_url = self.tts.base_url.clone();
        let api_key = self.tts.api_key.clone();
        self.status_text = "Fetching LLM models...".into();

        self.rt.spawn(async move {
            let res = fetch_models(&client, &base_url, &api_key)
                .await
                .map_err(|e| e.to_string());
            let _ = tx.send(WorkerMsg::LlmModelsFetched(res));
        });
    }

    fn start_filter_chapters(&mut self, only_file: Option<&str>) {
        let mut keys = Vec::new();
        let mut summaries = Vec::new();
        for s in &self.segments {
            if only_file.map_or(true, |f| s.file_name == f) {
                let prompt_idx = summaries.len() + 1;
                let preview: String = s.text.chars().take(100).collect();
                keys.push((s.file_name.clone(), s.index));
                summaries.push((prompt_idx, format!("[{}] {}", s.file_name, s.title), s.text.chars().count(), preview));
            }
        }
        if summaries.is_empty() {
            return;
        }
        let tx = self.tx.clone();
        self.pending_tasks += 1;
        let client = self.client.clone();
        let base_url = self.tts.base_url.clone();
        let api_key = self.tts.api_key.clone();
        let use_decision = self.tts.use_decision_model;
        let (model, custom_prompt) = if use_decision {
            (
                self.tts.decision_model.clone(),
                self.tts.decision_instructions.clone(),
            )
        } else {
            (
                self.tts.llm_model.clone(),
                self.tts.llm_filter_prompt.clone(),
            )
        };
        let mode_label = if use_decision { "Decision Model" } else { "LLM" };
        self.status_text = match only_file {
            Some(f) => format!("Filtering '{f}' with {mode_label}..."),
            None => format!("Filtering all chapters with {mode_label}..."),
        };

        self.rt.spawn(async move {
            let res = filter_story_chapters(
                &client,
                &base_url,
                &api_key,
                use_decision,
                &model,
                &custom_prompt,
                &summaries,
            )
            .await
            .map_err(|e| e.to_string());
            let _ = tx.send(WorkerMsg::ChaptersFiltered(keys, res));
        });
    }

    fn start_extract_metadata(
        &mut self,
        file_name: String,
        meta_title: Option<String>,
        sample_text: String,
    ) {
        let can_use_lm = !self.tts.api_key.trim().is_empty()
            || (!self.tts.base_url.contains("openrouter.ai")
                && !self.tts.base_url.contains("api.openai.com"));
        if !can_use_lm {
            return;
        }
        let tx = self.tx.clone();
        self.pending_tasks += 1;
        let client = self.client.clone();
        let base_url = self.tts.base_url.clone();
        let api_key = self.tts.api_key.clone();
        let model = self.tts.llm_model.clone();
        self.rt.spawn(async move {
            let (title, volume, cost) = match extract_title_volume_with_llm(
                &client,
                &base_url,
                &api_key,
                &model,
                &file_name,
                meta_title.as_deref(),
                &sample_text,
            )
            .await
            {
                Ok(res) => res,
                Err(e) => {
                    tracing::warn!("LM metadata extraction failed for {file_name}: {e}");
                    (None, None, None)
                }
            };
            let _ = tx.send(WorkerMsg::MetadataExtracted {
                file_name,
                title,
                volume,
                cost,
            });
        });
    }

    fn start_fetch_models(&mut self) {
        let tx = self.tx.clone();
        self.pending_tasks += 1;
        let client = self.client.clone();
        let base_url = self.tts.active_tts_base_url().to_string();
        let api_key = self.tts.active_tts_api_key().to_string();
        self.status_text = "Fetching models...".into();

        self.rt.spawn(async move {
            let res = fetch_models(&client, &base_url, &api_key)
                .await
                .map_err(|e| e.to_string());
            let _ = tx.send(WorkerMsg::ModelsFetched(res));
        });
    }

    fn start_fetch_voices(&mut self) {
        let tx = self.tx.clone();
        self.pending_tasks += 1;
        let client = self.client.clone();
        let base_url = self.tts.active_tts_base_url().to_string();
        let api_key = self.tts.active_tts_api_key().to_string();
        self.status_text = "Fetching voices...".into();

        self.rt.spawn(async move {
            let res = fetch_voices(&client, &base_url, &api_key)
                .await
                .map_err(|e| e.to_string());
            let _ = tx.send(WorkerMsg::VoicesFetched(res));
        });
    }

    fn start_test_voice(&mut self) {
        let tx = self.tx.clone();
        self.pending_tasks += 1;
        let client = self.client.clone();
        let cfg = self.tts.clone();
        let out_dir = std::env::temp_dir();
        self.status_text = format!("Testing voice '{}'...", cfg.voice);

        self.rt.spawn(async move {
            let res = synthesize_segment(
                &client,
                &cfg,
                0,
                "voice_test",
                "Hello! This is a voice test from AudiobookCraft.",
                &out_dir,
            )
            .await
            .map_err(|e| e.to_string());
            let _ = tx.send(WorkerMsg::VoiceTested(res));
        });
    }

    fn start_conversion(&mut self) {
        let Some(out_dir) = self.output_dir.clone() else {
            self.status_text = "Please select an output folder first.".into();
            return;
        };
        if let Err(e) = std::fs::create_dir_all(&out_dir) {
            tracing::error!("Cannot create output folder {}: {e}", out_dir.display());
            self.status_text = format!("Cannot create output folder: {e}");
            return;
        }

        let jobs: Vec<DocumentSegment> = self
            .segments
            .iter()
            .filter(|s| s.selected && !s.text.trim().is_empty())
            .cloned()
            .collect();

        if jobs.is_empty() {
            self.status_text = "No segments selected.".into();
            return;
        }

        self.is_running = true;
        self.show_queue = true;
        self.progress = 0.0;
        self.cancel_flag.store(false, Ordering::Relaxed);
        self.cancel_chapter_flag.store(false, Ordering::Relaxed);
        if let Ok(mut skip) = self.skipped_queue.lock() {
            skip.clear();
        }

        let tx = self.tx.clone();
        let (job_tx, job_rx) = mpsc::channel::<DocumentSegment>();
        self.job_tx = Some(job_tx.clone());
        self.queued_indices.clear();
        self.queue_items.clear();
        self.total_queued.store(jobs.len(), Ordering::Relaxed);
        for seg in jobs {
            self.queued_indices.insert((seg.file_name.clone(), seg.index));
            self.queue_items.push(QueueEntry {
                file_name: seg.file_name.clone(),
                index: seg.index,
                title: seg.title.clone(),
                status: QueueStatus::Pending,
            });
            let _ = job_tx.send(seg);
        }
        let client = self.client.clone();
        let cfg = self.tts.clone();
        let cancel = self.cancel_flag.clone();
        let cancel_chapter = self.cancel_chapter_flag.clone();
        let skipped_queue = self.skipped_queue.clone();
        let total_queued = self.total_queued.clone();
        let max_chars = self.max_chars;
        let mut book_meta = self.book_meta.clone();

        self.rt.spawn(async move {
            let mut completed_chapters = 0usize;
            let mut intro_done_books = std::collections::HashSet::<String>::new();
            while let Ok(seg) = job_rx.try_recv() {
                if cancel.load(Ordering::Relaxed) {
                    let _ = tx.send(WorkerMsg::Finished(Err("Cancelled by user".into())));
                    return;
                }
                if let Ok(mut skip) = skipped_queue.lock() {
                    if skip.remove(&(seg.file_name.clone(), seg.index)) {
                        continue;
                    }
                }
                cancel_chapter.store(false, Ordering::Relaxed);

                let mut seg_text = seg.text.clone();
                if (cfg.prepend_book_title || cfg.prepend_volume)
                    && intro_done_books.insert(seg.file_name.clone())
                {
                    let meta = book_meta.entry(seg.file_name.clone()).or_default();
                    let need_title = cfg.prepend_book_title
                        && meta.title.as_deref().map_or(true, |s| s.trim().is_empty());
                    let need_vol = cfg.prepend_volume
                        && meta.volume.as_deref().map_or(true, |s| s.trim().is_empty());
                    let can_use_lm = !cfg.api_key.trim().is_empty()
                        || (!cfg.base_url.contains("openrouter.ai")
                            && !cfg.base_url.contains("api.openai.com"));
                    if (need_title || need_vol) && can_use_lm {
                        if let Ok((lm_title, lm_vol, cost)) = extract_title_volume_with_llm(
                            &client,
                            &cfg.base_url,
                            &cfg.api_key,
                            &cfg.llm_model,
                            &seg.file_name,
                            meta.title.as_deref(),
                            &seg.text,
                        )
                        .await
                        {
                            if let Some(c) = cost {
                                let _ = tx.send(WorkerMsg::CostAdded(c));
                            }
                            if meta.title.as_deref().map_or(true, |s| s.trim().is_empty()) {
                                meta.title = lm_title;
                            }
                            if meta.volume.as_deref().map_or(true, |s| s.trim().is_empty()) {
                                meta.volume = lm_vol;
                            }
                        }
                    }
                    let fallback_title = std::path::Path::new(&seg.file_name)
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .map(|s| s.to_string());
                    let effective_title = meta.title.as_deref().or(fallback_title.as_deref());
                    if let Some(intro) = format_audio_intro(
                        effective_title,
                        meta.volume.as_deref(),
                        cfg.prepend_book_title,
                        cfg.prepend_volume,
                    ) {
                        seg_text = format!("{intro}{seg_text}");
                    }
                }

                let chunks = crate::parser::chunk_text(&seg_text, max_chars);
                let stem = std::path::Path::new(&seg.file_name)
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("book");
                let target_dir = out_dir.join(stem);

                let tx_ref = &tx;
                let title_ref = &seg.title;
                let fname_ref = &seg.file_name;
                let seg_idx = seg.index;
                let total_q = &total_queued;
                let res = synthesize_chapter(
                    &client,
                    &cfg,
                    seg.index,
                    &seg.title,
                    &chunks,
                    &target_dir,
                    &cancel,
                    &cancel_chapter,
                    |chunk_idx, chap_chunks| {
                        let total_ch = total_q.load(Ordering::Relaxed).max(completed_chapters + 1);
                        let _ = tx_ref.send(WorkerMsg::ChapterStarted(
                            fname_ref.clone(),
                            seg_idx,
                            chunk_idx,
                            chap_chunks,
                        ));
                        let _ = tx_ref.send(WorkerMsg::Progress {
                            done: completed_chapters * 100 + ((chunk_idx - 1) * 100 / chap_chunks.max(1)),
                            total: total_ch * 100,
                            status: format!(
                                "Chapter {}/{} ({}) — chunk {}/{}",
                                completed_chapters + 1,
                                total_ch,
                                title_ref,
                                chunk_idx,
                                chap_chunks
                            ),
                        });
                    },
                )
                .await;

                match res {
                    Ok(ChapterResult::Saved) => {
                        let _ = tx.send(WorkerMsg::ChapterDone(seg.file_name.clone(), seg.index));
                        completed_chapters += 1;
                    }
                    Ok(ChapterResult::Cancelled) => {
                        let _ = tx.send(WorkerMsg::ChapterCancelled(seg.file_name.clone(), seg.index));
                        completed_chapters += 1;
                    }
                    Err(e) => {
                        let _ = tx.send(WorkerMsg::Finished(Err(e.to_string())));
                        return;
                    }
                }
            }

            let _ = tx.send(WorkerMsg::Finished(Ok(completed_chapters)));
        });
    }
}

impl eframe::App for AudiobookApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.retired_covers.retain_mut(|(frames, _)| {
            *frames = frames.saturating_sub(1);
            *frames > 0
        });
        for (fname, size, rgba) in self.pending_covers.drain(..) {
            let color_image = egui::ColorImage::from_rgba_unmultiplied(size, &rgba);
            let tex = ctx.load_texture(format!("cover_{fname}"), color_image, Default::default());
            self.covers.insert(fname, tex);
        }
        self.poll_worker();
        if self.is_running || self.pending_tasks > 0 {
            ctx.request_repaint();
        }

        egui::TopBottomPanel::top("top_bar").show(ctx, |ui| {
            ui.horizontal(|ui| {
                if ui.button("Add Documents (EPUB/MD/TXT/PDF/DOCX)").clicked() {
                    self.open_file();
                }
                if let Some(p) = &self.file_path {
                    ui.label(p.file_name().and_then(|n| n.to_str()).unwrap_or(""));
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("About").clicked() {
                        self.show_about = !self.show_about;
                    }
                    if ui.button("Settings").clicked() {
                        self.show_settings = !self.show_settings;
                    }
                    let q_label = if self.is_running {
                        format!("Queue ({})", self.queue_items.len())
                    } else {
                        "Queue".to_string()
                    };
                    if ui.button(q_label).clicked() {
                        self.show_queue = !self.show_queue;
                    }
                });
            });
        });

        egui::TopBottomPanel::bottom("status_bar").show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.add(egui::ProgressBar::new(self.progress).desired_width(220.0).show_percentage());
                ui.label(&self.status_text);
                if self.session_cost_known {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(format!("Session Cost: ${:.6}", self.session_cost_usd));
                    });
                }
            });
        });

        egui::SidePanel::left("segments_panel")
            .default_width(360.0)
            .min_width(260.0)
            .show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.heading("Chapters / Pages");
                if ui.small_button("All").clicked() {
                    for s in &mut self.segments { s.selected = true; }
                }
                if ui.small_button("None").clicked() {
                    for s in &mut self.segments { s.selected = false; }
                }
                if ui.small_button("Clear").clicked() && !self.is_running {
                    self.segments.clear();
                    self.book_meta.clear();
                    self.selected_idx = None;
                    self.done_indices.clear();
                    for (_, tex) in self.covers.drain() {
                        self.retired_covers.push((3, tex));
                    }
                    self.pending_covers.clear();
                    self.file_path = None;
                }
                if ui.small_button("AI Filter").clicked() && !self.is_running {
                    self.start_filter_chapters(None);
                }
            });
            ui.separator();
            egui::ScrollArea::vertical()
                .auto_shrink([false, false])
                .show(ui, |ui| {
                // Group segments by file_name in insertion order for a VS Code-style tree
                let mut file_groups: Vec<(String, Vec<usize>)> = Vec::new();
                for (i, seg) in self.segments.iter().enumerate() {
                    if let Some((_, indices)) = file_groups.iter_mut().find(|(f, _)| f == &seg.file_name) {
                        indices.push(i);
                    } else {
                        file_groups.push((seg.file_name.clone(), vec![i]));
                    }
                }

                let mut move_req: Option<(String, isize)> = None;
                let mut filter_req: Option<String> = None;
                let mut remove_req: Option<String> = None;

                for (file_name, indices) in file_groups {
                    egui::Frame::group(ui.style()).show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        let mut all_selected = indices.iter().all(|&i| self.segments[i].selected);
                        ui.horizontal(|ui| {
                            if let Some(tex) = self.covers.get(&file_name) {
                                ui.add(egui::Image::new(tex).max_size(egui::vec2(110.0, 155.0)));
                            } else {
                                let (rect, _) = ui.allocate_exact_size(egui::vec2(110.0, 155.0), egui::Sense::hover());
                                ui.painter().rect_filled(rect, 4.0, egui::Color32::from_gray(40));
                                ui.painter().rect_stroke(rect, 4.0, egui::Stroke::new(1.0_f32, egui::Color32::from_gray(80)));
                                ui.painter().text(
                                    rect.center(),
                                    egui::Align2::CENTER_CENTER,
                                    "No Cover",
                                    egui::FontId::proportional(13.0),
                                    egui::Color32::from_gray(160),
                                );
                            }
                            ui.vertical(|ui| {
                                ui.horizontal(|ui| {
                                    if ui.checkbox(&mut all_selected, "").on_hover_text("Select/deselect all chapters in this file").changed() {
                                        for &i in &indices {
                                            self.segments[i].selected = all_selected;
                                        }
                                    }
                                    if ui.small_button("^").on_hover_text("Move up").clicked() && !self.is_running {
                                        move_req = Some((file_name.clone(), -1));
                                    }
                                    if ui.small_button("v").on_hover_text("Move down").clicked() && !self.is_running {
                                        move_req = Some((file_name.clone(), 1));
                                    }
                                    if ui.small_button("AI").on_hover_text("Filter this file with LLM").clicked() && !self.is_running {
                                        filter_req = Some(file_name.clone());
                                    }
                                    if ui.small_button("X").on_hover_text("Remove this file").clicked() && !self.is_running {
                                        remove_req = Some(file_name.clone());
                                    }
                                });
                                if self.tts.prepend_book_title || self.tts.prepend_volume {
                                    let meta = self.book_meta.entry(file_name.clone()).or_default();
                                    if self.tts.prepend_book_title {
                                        ui.horizontal(|ui| {
                                            ui.label("Title:");
                                            let title_buf = meta.title.get_or_insert_with(|| {
                                                std::path::Path::new(&file_name)
                                                    .file_stem()
                                                    .and_then(|s| s.to_str())
                                                    .unwrap_or("")
                                                    .to_string()
                                            });
                                            let w = ui.available_width().max(80.0);
                                            ui.add(egui::TextEdit::singleline(title_buf).desired_width(w));
                                        });
                                    }
                                    if self.tts.prepend_volume {
                                        ui.horizontal(|ui| {
                                            ui.label("Vol:");
                                            let vol_buf = meta.volume.get_or_insert_with(String::new);
                                            ui.add(
                                                egui::TextEdit::singleline(vol_buf)
                                                    .desired_width(50.0)
                                                    .hint_text("auto"),
                                            );
                                        });
                                    }
                                }
                                egui::CollapsingHeader::new(egui::RichText::new(file_name.as_str()).strong())
                                    .default_open(true)
                                    .show(ui, |ui| {
                                        for i in indices {
                                            let seg = &mut self.segments[i];
                                            ui.horizontal(|ui| {
                                                ui.checkbox(&mut seg.selected, "");
                                                let done_tag = if self.done_indices.contains(&(seg.file_name.clone(), seg.index)) { " [done]" } else { "" };
                                                let label = format!("{:02}. {} ({} ch){done_tag}", seg.index, seg.title, seg.text.chars().count());
                                                if ui.selectable_label(self.selected_idx == Some(i), label).clicked() {
                                                    self.selected_idx = Some(i);
                                                }
                                            });
                                        }
                                    });
                            });
                        });
                    });
                    ui.add_space(4.0);
                }

                if let Some((fname, dir)) = move_req {
                    self.move_file_group(&fname, dir);
                }
                if let Some(fname) = filter_req {
                    self.start_filter_chapters(Some(&fname));
                }
                if let Some(fname) = remove_req {
                    self.remove_file_group(&fname);
                }
            });
        });

        egui::CentralPanel::default().show(ctx, |ui| {
            egui::Frame::group(ui.style()).show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new("Output:").strong());
                    let dir_str = self.output_dir.as_ref().map(|p| p.display().to_string()).unwrap_or_else(|| "Not set".into());
                    ui.label(dir_str);
                    if ui.button("Browse...").clicked() {
                        if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                            self.output_dir = Some(dir);
                        }
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let selected_count = self.segments.iter().filter(|s| s.selected).count();
                        if !self.is_running {
                            let btn_label = format!("Convert Selected ({selected_count})");
                            if ui.button(egui::RichText::new(btn_label).strong()).clicked() {
                                self.start_conversion();
                            }
                        } else {
                            if ui.button("Cancel").clicked() {
                                self.cancel_flag.store(true, Ordering::Relaxed);
                            }
                            if ui.button(format!("Queue Selected ({selected_count})")).clicked() {
                                let mut queued = 0usize;
                                let mut channel_closed = false;
                                if let Some(tx) = &self.job_tx {
                                    for seg in &self.segments {
                                        if seg.selected
                                            && !seg.text.trim().is_empty()
                                            && !self.queued_indices.contains(&(seg.file_name.clone(), seg.index))
                                        {
                                            if tx.send(seg.clone()).is_ok() {
                                                self.queued_indices.insert((seg.file_name.clone(), seg.index));
                                                self.queue_items.push(QueueEntry {
                                                    file_name: seg.file_name.clone(),
                                                    index: seg.index,
                                                    title: seg.title.clone(),
                                                    status: QueueStatus::Pending,
                                                });
                                                self.total_queued.fetch_add(1, Ordering::Relaxed);
                                                queued += 1;
                                            } else {
                                                channel_closed = true;
                                                break;
                                            }
                                        }
                                    }
                                }
                                if channel_closed {
                                    self.status_text = "Previous job just finished—click Convert Selected to start a new job.".into();
                                } else {
                                    self.status_text = format!("Queued {queued} new segment(s) into active job.");
                                }
                            }
                        }
                    });
                });
            });

            ui.add_space(6.0);
            ui.heading("Segment Text Preview (Editable)");
            if let Some(idx) = self.selected_idx {
                if let Some(seg) = self.segments.get_mut(idx) {
                    egui::ScrollArea::vertical()
                .auto_shrink([false, false])
                .show(ui, |ui| {
                        ui.add_sized(ui.available_size(), egui::TextEdit::multiline(&mut seg.text));
                    });
                }
            } else {
                ui.label("Select a chapter/page on the left to preview or edit its text.");
            }
        });

        let mut show_settings = self.show_settings;
        egui::Window::new("TTS & Endpoint Settings")
            .open(&mut show_settings)
            .resizable(true)
            .default_width(480.0)
            .show(ctx, |ui| {
                ui.heading("Chapter Filtering API");
                egui::Grid::new("filter_auth_grid").num_columns(2).spacing([8.0, 6.0]).show(ui, |ui| {
                    ui.label("Base URL:");
                    ui.text_edit_singleline(&mut self.tts.base_url);
                    ui.end_row();

                    ui.label("API Key:");
                    ui.add(egui::TextEdit::singleline(&mut self.tts.api_key).password(true));
                    ui.end_row();
                });

                ui.add_space(6.0);
                let mut use_decision = self.tts.use_decision_model;
                if ui.checkbox(&mut use_decision, "Use Decision Model (/api/alpha/decisions)").changed() {
                    self.tts.use_decision_model = use_decision;
                }
                ui.add_enabled_ui(self.tts.use_decision_model, |ui| {
                    egui::Grid::new("decision_grid").num_columns(2).spacing([8.0, 6.0]).show(ui, |ui| {
                        ui.label("Decision Model:");
                        ui.horizontal(|ui| {
                            ui.text_edit_singleline(&mut self.tts.decision_model);
                            egui::ComboBox::from_id_salt("decision_model_combo")
                                .selected_text(format!("Pick ({})", self.available_decision_models.len()))
                                .show_ui(ui, |ui| {
                                    for m in &self.available_decision_models {
                                        ui.selectable_value(&mut self.tts.decision_model, m.clone(), m);
                                    }
                                });
                        });
                        ui.end_row();

                        ui.label("Instructions:");
                        ui.add(
                            egui::TextEdit::multiline(&mut self.tts.decision_instructions)
                                .desired_rows(3)
                                .desired_width(360.0),
                        );
                        ui.end_row();
                    });
                });

                ui.add_space(6.0);
                let mut use_llm = !self.tts.use_decision_model;
                if ui.checkbox(&mut use_llm, "Use LLM (/chat/completions)").changed() {
                    self.tts.use_decision_model = !use_llm;
                }
                ui.add_enabled_ui(!self.tts.use_decision_model, |ui| {
                    egui::Grid::new("llm_grid").num_columns(2).spacing([8.0, 6.0]).show(ui, |ui| {
                        ui.label("LLM Model:");
                        ui.horizontal(|ui| {
                            ui.text_edit_singleline(&mut self.tts.llm_model);
                            if ui.button("Fetch").clicked() && !self.is_running {
                                self.start_fetch_llm_models();
                            }
                            ui.add(
                                egui::TextEdit::singleline(&mut self.llm_model_search)
                                    .desired_width(110.0)
                                    .hint_text("Search..."),
                            );
                            let q = self.llm_model_search.to_lowercase();
                            let filtered: Vec<&String> = self
                                .available_llm_models
                                .iter()
                                .filter(|m| q.is_empty() || m.to_lowercase().contains(&q))
                                .collect();
                            egui::ComboBox::from_id_salt("llm_model_combo")
                                .selected_text(format!("Pick ({})", filtered.len()))
                                .show_ui(ui, |ui| {
                                    for m in filtered {
                                        ui.selectable_value(&mut self.tts.llm_model, m.clone(), m);
                                    }
                                });
                        });
                        ui.end_row();

                        ui.label("Filter Prompt:");
                        ui.add(
                            egui::TextEdit::multiline(&mut self.tts.llm_filter_prompt)
                                .desired_rows(3)
                                .desired_width(360.0),
                        );
                        ui.end_row();
                    });
                });

                ui.add_space(6.0);
                ui.separator();
                ui.add_space(6.0);

                ui.heading("TTS Endpoint (Audio Generation)");
                egui::Grid::new("tts_grid").num_columns(2).spacing([8.0, 6.0]).show(ui, |ui| {
                    ui.label("TTS Endpoint:");
                    ui.checkbox(&mut self.tts.use_separate_tts_endpoint, "Use separate TTS endpoint (e.g. local Docker)");
                    ui.end_row();

                    if self.tts.use_separate_tts_endpoint {
                        ui.label("TTS Base URL:");
                        ui.text_edit_singleline(&mut self.tts.tts_base_url);
                        ui.end_row();

                        ui.label("TTS API Key:");
                        ui.add(egui::TextEdit::singleline(&mut self.tts.tts_api_key).password(true));
                        ui.end_row();
                    }

                    ui.label("Model:");
                    ui.horizontal(|ui| {
                        ui.text_edit_singleline(&mut self.tts.model);
                        if ui.button("Fetch Models").clicked() && !self.is_running {
                            self.start_fetch_models();
                        }
                        egui::ComboBox::from_id_salt("model_combo")
                            .selected_text("Pick")
                            .show_ui(ui, |ui| {
                                for m in &self.available_models {
                                    ui.selectable_value(&mut self.tts.model, m.clone(), m);
                                }
                            });
                    });
                    ui.end_row();

                    ui.label("Voice:");
                    ui.horizontal(|ui| {
                        ui.text_edit_singleline(&mut self.tts.voice);
                        if ui.button("Fetch Voices").clicked() && !self.is_running {
                            self.start_fetch_voices();
                        }
                        egui::ComboBox::from_id_salt("voice_combo")
                            .selected_text("Pick")
                            .show_ui(ui, |ui| {
                                for v in &self.available_voices {
                                    ui.selectable_value(&mut self.tts.voice, v.clone(), v);
                                }
                            });
                        if ui.button("Test").clicked() && !self.is_running {
                            self.start_test_voice();
                        }
                    });
                    ui.end_row();

                    ui.label("Format:");
                    egui::ComboBox::from_id_salt("fmt_combo")
                        .selected_text(&self.tts.response_format)
                        .show_ui(ui, |ui| {
                            for f in ["wav", "mp3", "flac", "ogg", "opus", "aac"] {
                                ui.selectable_value(&mut self.tts.response_format, f.into(), f);
                            }
                        });
                    ui.end_row();

                    ui.label("Speed:");
                    ui.add(egui::Slider::new(&mut self.tts.speed, 0.25..=4.0));
                    ui.end_row();

                    ui.label("Max Chunk Chars:");
                    ui.add(egui::DragValue::new(&mut self.max_chars).range(500..=16000));
                    ui.end_row();

                    ui.label("Audio Intro:");
                    ui.vertical(|ui| {
                        ui.checkbox(&mut self.tts.prepend_book_title, "Prepend Book Title");
                        ui.checkbox(&mut self.tts.prepend_volume, "Prepend Volume");
                    });
                    ui.end_row();
                });

                ui.add_space(6.0);
                if ui.button("Save Settings").clicked() {
                    save_config(&SavedConfig {
                        tts: self.tts.clone(),
                        max_chars: self.max_chars,
                        output_dir: self.output_dir.clone(),
                    });
                    self.status_text = format!("Settings saved to {}.", config_path().display());
                }
            });
        self.show_settings = show_settings;

        let mut show_about = self.show_about;
        egui::Window::new("About AudiobookCraft")
            .open(&mut show_about)
            .resizable(false)
            .collapsible(false)
            .default_width(320.0)
            .show(ctx, |ui| {
                ui.heading("AudiobookCraft");
                ui.label(format!("Version {}", env!("CARGO_PKG_VERSION")));
                ui.add_space(6.0);
                ui.label("Author: Sharad Raj Singh Maurya");
                ui.label("License: MIT");
                ui.add_space(4.0);
                ui.hyperlink_to("Website: https://sharadraj.in", "https://sharadraj.in");
                ui.hyperlink_to(
                    "GitHub: https://github.com/sharadcodes/audiobook-craft",
                    "https://github.com/sharadcodes/audiobook-craft",
                );
            });
        self.show_about = show_about;

        let mut show_queue = self.show_queue;
        egui::Window::new("Conversion Queue & Progress")
            .open(&mut show_queue)
            .resizable(true)
            .default_width(500.0)
            .default_height(420.0)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.add(egui::ProgressBar::new(self.progress).desired_width(300.0).show_percentage());
                    if self.is_running && ui.button("Cancel").clicked() {
                        self.cancel_flag.store(true, Ordering::Relaxed);
                    }
                });
                ui.label(&self.status_text);
                ui.separator();

                if self.queue_items.is_empty() {
                    ui.label("No active or recent queue items. Click Convert Selected to begin.");
                } else {
                    let mut remove_idx: Option<usize> = None;
                    egui::ScrollArea::vertical()
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            for (q_pos, item) in self.queue_items.iter().enumerate() {
                                egui::Frame::group(ui.style()).show(ui, |ui| {
                                    ui.set_min_width(ui.available_width());
                                    ui.horizontal(|ui| {
                                        if let Some(tex) = self.covers.get(&item.file_name) {
                                            ui.add(egui::Image::new(tex).max_size(egui::vec2(28.0, 40.0)));
                                        }
                                        ui.vertical(|ui| {
                                            ui.label(egui::RichText::new(format!("{:02}. {}", item.index, item.title)).strong());
                                            let status_line = match &item.status {
                                                QueueStatus::Pending => format!("{} — Pending", item.file_name),
                                                QueueStatus::Running { chunk, total_chunks } => {
                                                    format!("{} — Synthesizing chunk {chunk}/{total_chunks}", item.file_name)
                                                }
                                                QueueStatus::Done => format!("{} — Done", item.file_name),
                                                QueueStatus::Cancelled => format!("{} — Cancelled", item.file_name),
                                                QueueStatus::Failed(err) => format!("{} — Failed: {err}", item.file_name),
                                            };
                                            ui.small(status_line);
                                        });
                                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                            match &item.status {
                                                QueueStatus::Pending => {
                                                    if ui.small_button("Remove").clicked() {
                                                        remove_idx = Some(q_pos);
                                                    }
                                                }
                                                QueueStatus::Running { .. } => {
                                                    if ui.small_button("Cancel").clicked() {
                                                        self.cancel_chapter_flag.store(true, Ordering::Relaxed);
                                                    }
                                                }
                                                _ => {}
                                            }
                                        });
                                    });
                                });
                            }
                        });
                    if let Some(pos) = remove_idx {
                        let removed = self.queue_items.remove(pos);
                        self.queued_indices.remove(&(removed.file_name.clone(), removed.index));
                        if let Ok(mut skip) = self.skipped_queue.lock() {
                            skip.insert((removed.file_name, removed.index));
                        }
                        let cur = self.total_queued.load(Ordering::Relaxed);
                        if cur > 0 {
                            self.total_queued.store(cur - 1, Ordering::Relaxed);
                        }
                    }
                }
            });
        self.show_queue = show_queue;
    }

    fn on_exit(&mut self) {
        save_config(&SavedConfig {
            tts: self.tts.clone(),
            max_chars: self.max_chars,
            output_dir: self.output_dir.clone(),
        });
    }
}
