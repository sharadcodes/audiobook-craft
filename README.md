<p align="center">
  <img src="assets/logo.png" alt="AudiobookCraft Logo" width="96" />
</p>

# AudiobookCraft

A native Rust (`egui` + `wgpu`) desktop app that converts **EPUB, Markdown, TXT, PDF, and DOCX** files into audiobooks using **OpenAI-compatible TTS endpoints** (Supertonic, Kokoro-FastAPI, OpenAI, OpenRouter) with optional **LLM-powered chapter filtering**.

## Features
- **Formats:** EPUB (TOC-backed serial chapters + cover preview), PDF (page-wise), Markdown & DOCX (heading-wise), TXT (BOM-aware).
- **Dual Endpoints & Decision Models:** Separate **Chapter Filtering** (parallel OpenRouter Decision Models like `perplexity/pplx-decider-v1.3:free` or chat LLMs to strip front/back matter) and **TTS Endpoint** (e.g., local Supertonic, Kokoro-FastAPI, or OpenAI).
- **Live Queue & Progress:** Dedicated Queue window with per-chapter/per-chunk progress, live additions while running, per-item removal/cancellation, and instant abort.
- **Audio Merging:** Pure-Rust RIFF/WAV chunk-aware merging (`wav`), plus `ffmpeg` concat support for `mp3`, `flac`, `ogg`, `opus`, and `aac`.

## Screenshots

<table>
  <tr>
    <td align="center">
      <img src="assets/screenshots/main.png" alt="Main Window" width="100%" /><br />
      <sub><b>Main Workspace</b></sub>
    </td>
    <td align="center">
      <img src="assets/screenshots/settings.png" alt="TTS & Endpoint Settings" width="100%" /><br />
      <sub><b>TTS &amp; LLM Endpoint Settings</b></sub>
    </td>
  </tr>
  <tr>
    <td align="center">
      <img src="assets/screenshots/queue.png" alt="Conversion Queue & Progress" width="100%" /><br />
      <sub><b>Conversion Queue &amp; Progress</b></sub>
    </td>
    <td align="center">
      <img src="assets/screenshots/about.png" alt="About AudiobookCraft" width="100%" /><br />
      <sub><b>About</b></sub>
    </td>
  </tr>
</table>

## Installation

### Option 1: Prebuilt Installer / Binary (Recommended)
Download from [Releases](https://github.com/sharadcodes/audiobook-craft/releases):
- **Windows:** `audiobook-craft-windows-x86_64.exe` (portable, double-click to run) or `.zip`
- **macOS (Apple Silicon):** `audiobook-craft-macos-arm64.dmg` (drag `AudiobookCraft.app` to Applications)
- **Linux:** `audiobook-craft-linux-x86_64.deb` (`sudo apt install ./audiobook-craft-linux-x86_64.deb`) or `.tar.gz`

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

Settings (`config.json`) and logs (`logs/audiobook-craft.log.*`) are stored in your OS-standard user directories (`%APPDATA%` / `%LOCALAPPDATA%` on Windows, `~/Library/Application Support` on macOS, `~/.config` / `~/.local/share` on Linux).

## Optional Prerequisites & Local TTS Backends

### FFmpeg *(for multi-chunk MP3 / FLAC / OGG / OPUS / AAC merging; WAV works without it)*
```powershell
# Windows
winget install Gyan.FFmpeg

# macOS
brew install ffmpeg

# Ubuntu / Debian
sudo apt install -y ffmpeg
```

### Local TTS: Supertonic
```powershell
supertonic serve --host 0.0.0.0 --port 7788
```
In **Settings**, enable **Use separate TTS endpoint** with `http://127.0.0.1:7788/v1`, model `supertonic-3`, format `wav`, and click **Fetch Voices**.

### Local TTS: Kokoro-FastAPI (Docker)
```powershell
docker run -p 8880:8880 ghcr.io/remsky/kokoro-fastapi-cpu:latest
```
In **Settings**, set **TTS Base URL** to `http://127.0.0.1:8880/v1`, model `kokoro`, and click **Fetch Voices**.

## License

Licensed under the [MIT License](LICENSE) — Copyright (c) 2026 [Sharad Raj Singh Maurya](https://sharadraj.in).
