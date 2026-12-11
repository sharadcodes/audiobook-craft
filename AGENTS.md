# AGENTS.md

## Project Overview
**AudiobookCraft** is a native Rust (`eframe` + `egui` + `wgpu`) desktop application that parses EPUB, Markdown (`.md`), TXT, PDF, and DOCX files into chapters/pages/sections and converts them into audiobooks via OpenAI-compatible TTS endpoints (`POST /v1/audio/speech`), with optional LLM-powered chapter filtering (`POST /v1/chat/completions`).

## Dev Environment & Commands
- **Toolchain:** Rust (`cargo`, `rustc` 2021 edition).
- **Run app (dev):** `cargo run`
- **Run app (release):** `cargo run --release`
- **Run unit tests:** `cargo test`
- **Run real-EPUB integration test (requires local LightNovels folder):**
  `cargo test test_real_light_novels -- --ignored --nocapture`
- **Optional external tool:** `ffmpeg` on `PATH` for clean remuxing of multi-chunk non-WAV audio (`mp3`, `flac`, `ogg`, `opus`, `aac`). WAV merging is pure Rust.

## Architecture & File Map
- `src/main.rs` — Entry point; initializes global `tracing` rolling daily file logs in the OS-standard local data dir (`ProjectDirs::data_local_dir()/logs`, filter `audiobook_craft=info,warn`) and launches `eframe::run_native`.
- `src/parser.rs` — Document parsers (`parse_document`, `extract_epub_cover`, `chunk_text`, `strip_control_chars`):
  - **EPUB:** Iterates OPF `<spine>` in serial order, resolves titles from `doc.toc` first (falling back to `h1`/`h2`/`h3`), extracts leaf block elements (`p, h1..h6, li, blockquote`) so inline tags (`<i>`, `<em>`) don't split words, and converts `<br>` to spaces.
  - **PDF:** Page-wise extraction via `pdf_extract`, stripping NUL/control characters (`strip_control_chars`).
  - **MD / DOCX / TXT:** Heading-wise (`.md`, `.docx` `Heading1`/`Heading2`/`Title`) and BOM-aware text decoding (`Encoding::for_bom`).
- `src/tts.rs` — OpenAI-compatible HTTP client & audio merger:
  - `fetch_models` (`GET /models`), `fetch_voices` (`GET /audio/voices`, `GET /styles` for Supertonic, or OpenAI fallback), `filter_story_chapters` (`POST /chat/completions`), `synthesize_chapter` / `synthesize_segment` (`POST /audio/speech`).
  - Supports separate **LLM Endpoint** (default OpenRouter `https://openrouter.ai/api/v1`) and **TTS Endpoint** (default local Supertonic `http://127.0.0.1:7788/v1`, `supertonic-3`, `F1`, `wav`).
  - `merge_wav_parts` scans RIFF subchunks (`find_wav_data_chunk`) for `"data"` so extra metadata chunks (`LIST`/`INFO`) merge cleanly.
- `src/app.rs` — `AudiobookApp` (`egui` UI, background `std::thread` file/cover loading, `tokio` async worker tasks, persistent `(tx, rx)` channel, `Conversion Queue & Progress` window, `Settings` window, `config.json` persistence).

## Critical Invariants & Gotchas
1. **Never drop `egui::TextureHandle` in the same frame it was drawn:** `egui-wgpu` will panic (`Texture has been destroyed`) if a texture is freed before `Queue::submit`. Always push removed/cleared cover textures into `retired_covers` (3-frame delay) as done in `remove_file_group` and `Clear`.
2. **Never block the UI thread:** EPUB/PDF parsing and `Lanczos3` cover resizing must run on a background thread (`open_file`), sending pre-resized RGBA bytes to `pending_covers`.
3. **Instant cancellation:** `synthesize_chapter` uses `tokio::select!` against `wait_cancel(cancel_all, cancel_chapter)` on both `req.send()` and `resp.bytes()` so cancellation aborts in-flight HTTP requests immediately.
4. **Never commit secrets:** `config.json` (contains API keys) and `logs/` are gitignored—never stage or commit them.
5. **No unsupported emojis in `egui` UI:** `egui`'s default font renders emojis as `□`; use plain ASCII labels (`Settings`, `AI Filter`, `^`, `v`, `X`, `Test`).
