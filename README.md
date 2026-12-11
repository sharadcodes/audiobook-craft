# AudiobookCraft

A native Rust (`egui` + `wgpu`) desktop app that converts **EPUB, Markdown, TXT, PDF, and DOCX** files into audiobooks using **OpenAI-compatible TTS endpoints** (Supertonic, Kokoro-FastAPI, OpenAI, OpenRouter) with optional **LLM-powered chapter filtering**.

## Features
- **Formats:** EPUB (TOC-backed serial chapters + cover preview), PDF (page-wise), Markdown & DOCX (heading-wise), TXT (BOM-aware).
- **Dual Endpoints:** Separate **LLM Endpoint** (e.g., OpenRouter for filtering front/back matter) and **TTS Endpoint** (e.g., local Supertonic, Kokoro-FastAPI, or OpenAI).
- **Live Queue & Progress:** Dedicated Queue window with per-chapter/per-chunk progress, live additions while running, per-item removal/cancellation, and instant abort.
- **Audio Merging:** Pure-Rust RIFF/WAV chunk-aware merging (`wav`), plus `ffmpeg` concat support for `mp3`, `flac`, `ogg`, `opus`, and `aac`.

## Quick Start
```powershell
cargo test
cargo run --release
```

Settings are saved locally in `config.json` (gitignored), and logs are written to `logs/audiobook-craft.log.*` (gitignored).
