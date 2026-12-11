<p align="center">
  <img src="assets/logo.png" alt="AudiobookCraft Logo" width="96" />
</p>

# AudiobookCraft

A native Rust (`egui` + `wgpu`) desktop app that converts **EPUB, Markdown, TXT, PDF, and DOCX** files into audiobooks using **OpenAI-compatible TTS endpoints** (Supertonic, Kokoro-FastAPI, OpenAI, OpenRouter) with optional **LLM-powered chapter filtering**.

## Features
- **Formats:** EPUB (TOC-backed serial chapters + cover preview), PDF (page-wise), Markdown & DOCX (heading-wise), TXT (BOM-aware).
- **Dual Endpoints & Decision Models:** Separate **Chapter Filtering** (parallel OpenRouter Decision Models like `perplexity/pplx-decider-v1.3:free` or chat LLMs to strip front/back matter) and **TTS Endpoint** (e.g., local Supertonic, Kokoro-FastAPI, or OpenAI).
- **Live Queue & Progress:** Dedicated Queue window with per-chapter/per-chunk progress, live additions while running, per-item removal/cancellation, and instant abort.
- **Audio Intro & Session Cost:** Optional **Prepend Book Title** and **Prepend Volume** toggles extract metadata from EPUB OPF / DOCX `core.xml` (with LM fallback), show editable per-book `Title:` / `Vol:` fields, and track OpenRouter `usage.cost` live in the status bar.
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

## Architecture: Parallel Decision Models vs. Generative LLMs

Most audiobook pipelines send a list of chapters to a generative chat LLM (`/chat/completions`) and hope the model returns valid JSON without dropping chapters. **AudiobookCraft** supports both modes side-by-side and defaults to **non-autoregressive Decision Models** (`POST /api/alpha/decisions`, e.g. `perplexity/pplx-decider-v1.3:free`).

### Why Decision Models for Chapter Filtering
- **Single-Pass Calibrated Probabilities:** Each segment is evaluated via a `noul` (boolean) question returning a calibrated probability in `[0.0, 1.0]` (`1` output token) instead of autoregressive prose/JSON generation, eliminating malformed JSON and fence-stripping edge cases.
- **Bounded Concurrency (`O(1)` Wall-Clock Scaling):** Segments are dispatched concurrently via `tokio::task::JoinSet` gated by `tokio::sync::Semaphore(8)`, keeping wall-clock time near single-request latency regardless of book length.
- **Zero Cost Option:** `perplexity/pplx-decider-v1.3:free` runs at **$0.00** (including under OpenRouter Zero Data Retention guardrails), while paid deciders (`typesafe/jev-1.14`, `liquid/d1.2`) charge **$0** for completion tokens.

### Measured Benchmark: *Watership Down* (9 EPUB Segments)
Ground truth: segments `[6, 7]` are the two story halves (`454,104` and `429,930` chars); `[1..5, 8, 9]` are cover, title, dedication, TOC, and note pages.

| Endpoint & Model | Mode | Wall Latency | Accuracy | Cost | Output |
| :--- | :--- | :---: | :---: | :---: | :--- |
| `perplexity/pplx-decider-v1.3:free` | Decisions (`8` concurrent) | **1,400 ms** | **9/9 (100%)** | **$0.000000** | `[6, 7]` |
| `typesafe/jev-1.14` | Decisions (`8` concurrent) | **1,384 ms** | 8/9 | `$0.000143` | `[1, 6, 7]` |
| `liquid/d1.2` | Decisions (`8` concurrent) | 1,428 ms | 6/9 | `$0.000023` | `[4, 5, 6, 7, 8]` |
| `openai/gpt-4o-mini` | Chat Completions (batch) | 2,646 ms | 8/9 *(missed `[7]`)* | `$0.000064` | `[6]` |

### Cross-Book Benchmark (10 Diverse EPUBs)
Tested across 10 EPUBs (5 story chapters, 5 front/back matter segments spanning English fantasy, omnibuses, and Devanagari):

| Decision Model | Accuracy | Avg Latency / Segment | Total Cost (10 calls) |
| :--- | :---: | :---: | :---: |
| `perplexity/pplx-decider-v1.3:free` | **10/10** | 404 ms | **$0.000000** |
| `perplexity/pplx-decider-flash-v1.3:free` | **10/10** | 419 ms | **$0.000000** |
| `typesafe/jev-1.14` | **10/10** | **374 ms** | `$0.000170` |
| `liquid/d1.2` | **10/10** | 586 ms | `$0.000031` |
| `microsoft/microsoft-decision-1.1` | **10/10** | 694 ms | `$0.000061` |
| `baseten/joey-1` | **10/10** | 817 ms | `$0.000023` |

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

Licensed under the [MIT License](LICENSE). Copyright (c) 2026 [Sharad Raj Singh Maurya](https://sharadraj.in).
