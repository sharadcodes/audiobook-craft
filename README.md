# AudiobookCraft

A native Rust (`egui` + `wgpu`) desktop app that converts **EPUB, Markdown, TXT, PDF, and DOCX** files into audiobooks using **OpenAI-compatible TTS endpoints** (Supertonic, Kokoro-FastAPI, OpenAI, OpenRouter) with optional **LLM-powered chapter filtering**.

## Features
- **Formats:** EPUB (TOC-backed serial chapters + cover preview), PDF (page-wise), Markdown & DOCX (heading-wise), TXT (BOM-aware).
- **Dual Endpoints:** Separate **LLM Endpoint** (e.g., OpenRouter for filtering front/back matter) and **TTS Endpoint** (e.g., local Supertonic, Kokoro-FastAPI, or OpenAI).
- **Live Queue & Progress:** Dedicated Queue window with per-chapter/per-chunk progress, live additions while running, per-item removal/cancellation, and instant abort.
- **Audio Merging:** Pure-Rust RIFF/WAV chunk-aware merging (`wav`), plus `ffmpeg` concat support for `mp3`, `flac`, `ogg`, `opus`, and `aac`.

## Installation

### Option 1: Prebuilt Binary (Recommended)
Download the latest release for Windows, Linux, or macOS from the **Releases** page, extract it, and run `audiobook-craft.exe` (or `./audiobook-craft`).

### Option 2: Install Locally with Cargo
```powershell
# From this cloned repository (puts audiobook-craft in ~/.cargo/bin)
cargo install --path .

# Or directly from GitHub
cargo install --git https://github.com/sharadcodes/audiobook-craft.git
```

### Option 3: Build & Run from Source
```powershell
cargo test
cargo run --release
```

Settings are saved locally in `config.json` (gitignored), and logs are written to `logs/audiobook-craft.log.*` (gitignored).
