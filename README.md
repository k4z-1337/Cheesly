<div align="center">

# ♟️ Cheesly

**100% Local Native Windows Chess Analysis HUD, Browser-Agnostic RAM Vision & In-Process Rust Chess Engine**

![Version](https://img.shields.io/badge/version-1.3.0-4ade80?style=flat-square)
[![Download Latest](https://img.shields.io/github/v/release/mclol0/Cheesly?label=Download%20Windows%20x64&color=22c55e&style=flat-square)](https://github.com/mclol0/Cheesly/releases/latest)
![Rust](https://img.shields.io/badge/rust-1.80%2B-f97316?style=flat-square&logo=rust&logoColor=white)
![Platform](https://img.shields.io/badge/platform-Windows%20x86__64-3b82f6?style=flat-square)
![Engine](https://img.shields.io/badge/engine-Local%20In--Process%20Rust-8b5cf6?style=flat-square)
![Offline](https://img.shields.io/badge/network-100%25%20Offline%20Ready-eab308?style=flat-square)

</div>

---

## Overview

**Cheesly** is a self-contained, **100% local** native Windows chess analysis and study HUD written end-to-end in Rust — no remote server, no account/login, no internet connection, and no external engine binary required:

- **In-Process Local Chess Engine (`Cheesly Engine 4.0`)** — Our custom bitboard Rust chess engine (`crates/cheesly-chess-engine`) compiles directly into `cheesly.exe` and runs locally on a configurable CPU thread pool with a persistent 4-way transposition table, LRU position cache, MultiPV (`1..=5`), native WDL probabilities, and sub-millisecond preemption when the board changes.
- **Browser-Agnostic Local RAM Vision** — Visually detects chessboards in **any browser or chess app** strictly in volatile memory (zero browser extensions, zero DOM injection, zero screenshots saved to disk).
- **Animated Multi-Arrow Overlay & Compact HUD** — Renders click-through (`WDA_EXCLUDEFROMCAPTURE`) layered candidate arrows directly over the board alongside live player Win Chance `%`, evaluation bar, color-coded MultiPV lines, and auto-scrolling Move History.

> **100% Local & Private:** Screen capture, piece classification, legal FEN validation, and engine search all execute locally in RAM on your PC. Zero network calls are made on startup or during analysis.

---

## Live Demonstration

### Real-Time Multi-Arrow Overlay & Compact Analysis HUD

![Cheesly v1.3.0 Local Engine Multi-Arrow Overlay and Compact HUD](docs/images/cheesly-demo-live.png)

### Dynamic Visual Arrow States

Cheesly's click-through Win32 layered overlay (`WDA_EXCLUDEFROMCAPTURE`) adapts dynamically to the engine's search state and filters out weak blunders automatically:

![Cheesly Dynamic Overlay Arrow States — Thinking Cyan, Finalized Multi-Arrow, and Forced Checkmate Gold](docs/images/cheesly-arrow-states.png)

| Arrow Color | Meaning | Behavior |
| :--- | :--- | :--- |
| 🟦 **Pulsing Sky Cyan** | **Thinking (`#1`)** | Rotating 4-arc orbital source beacon and traveling energy pulse while the local engine deepens its search. |
| 🟩 **Emerald Green** | **Finalized Best Move (`#1`)** | Settled top recommendation with glowing corner-bracket reticles and lock-in shockwave ripple. Always rendered on top. |
| 🟨 **Solar Gold** | **Forced Checkmate (`#1`)** | Radiant golden arrow and concentric target lock ring (`Win 100%`). Automatically hides non-mate alternate arrows so forced mates stay unmistakable. |
| 🔵 **Vivid Royal Blue** | **Playable Alternate (`#2`)** | Slimmer `0.78×` secondary candidate arrow — shown only when within `1.50` pawns of `#1` (or cleanly winning in crushing positions). |
| 🟣 **Lavender-Purple** | **Playable Alternate (`#3`)** | Slimmer `0.66×` third candidate arrow — hidden automatically if it blunders material or walks into checkmate. |

---

## Key Features

- **Zero-Latency Local Rust Engine (`Cheesly Engine 4.0`):** Bitboard magic/PEXT move generation, 4-way clustered Transposition Table, Lazy SMP multithreading, staged move picking, continuation & correction histories, LMR/NMP/razoring/RFP/probcut, tapered evaluation, native WDL probabilities, true MultiPV (`1..=5`) isolation, and instant LRU cache hits.
- **Live Engine Controls in Settings (`Menu`):** Tune **Depth** (`10..=30`), **Lines** (`1..=5`), **Think ms** (`500..=10000`), **Threads** (`1..=CPU cores`), and **Hash MB** (`32..=512`) on the fly without restarting.
- **Zero-Injection Visual Recognition:** Browser-agnostic Windows GDI capture (`cheesly-capture`) works across Chrome, Edge, Firefox, Brave, Opera, and standalone chess apps.
- **Multi-Theme & Hot Mid-Match Detection:** Automatically recognizes classic green/wood, Neo, and high-brightness Light/Modern themes using adaptive 1D Otsu piece-color separation, eroded interior luminance sampling, drag-hover filtering, and hot mid-match start support from any move number or board orientation.
- **Live Player Win Chance `%` & Eval Bar:** Real-time WDL-backed expected score badge (`Win XX%`) synchronized with a horizontal evaluation bar from your chosen color's perspective.
- **Color-Coded MultiPV Lines & Auto-Scrolling Move History:** Top `#1 / #2 / #3` lines match the board arrow colors at a glance, paired with a chronological SAN Move History panel featuring auto-scroll and a `v Latest` jump button.
- **1-Click HUD Controls:** Instant **Arrow**, **Alt**, **Pin** (always-on-top), **White / Black**, **Turn Flip**, and **START / STOP** controls inside a compact dark-mode window.
- **Local Diagnostics & SQLite Persistence:** Saves preferences, theme calibrations, and custom settings locally in SQLite (`%LOCALAPPDATA%\k4z\Cheesly\data`), with rotating local debug logs under `data\logs\cheesly-debug.log`.

---

## Architecture

```mermaid
flowchart LR
    subgraph Desktop["Cheesly Standalone Windows Client (100% Local, Zero Server Required)"]
        CAP["cheesly-capture<br/>GDI Screen Capture + WDA_EXCLUDEFROMCAPTURE<br/>Animated Multi-Arrow Layered Overlay"]
        VIS["cheesly-vision + cheesly-core<br/>Board Grid, Multi-Theme Classifier<br/>& Legal FEN Validator"]
        HUD["cheesly-ui (eframe/egui)<br/>Compact HUD, Win %, Move History"]
        LOC["cheesly-analysis::LocalAnalysisEngine<br/>Coordinator, Instant Preemption & LRU Cache"]
        ENG["cheesly-chess-engine (Cheesly Engine 4.0)<br/>In-Process Bitboard Lazy-SMP Rust Engine"]
        DB[("cheesly-storage<br/>Local SQLite")]

        CAP -->|In-Memory Frame| VIS
        VIS -->|Validated FEN| HUD
        HUD <-->|Progressive MultiPV + WDL| LOC
        LOC <-->|Zero-IPC In-Process Search| ENG
        HUD --> CAP
        HUD --> DB
    end
```

---

## Workspace Structure

```text
Cheesly/
├── Cargo.toml                        # Workspace root (v1.3.0)
├── .env.example                      # Optional server/release environment template
├── assets/
│   └── client_config.json            # Optional public update metadata
├── crates/
│   ├── cheesly-core/                 # Legal chess rules, FEN, SAN/UCI, PGN, shared config
│   ├── cheesly-protocol/             # Shared AnalysisLine, WDL & optional update/API schemas
│   ├── cheesly-security/             # Ed25519 signing/verification, SHA-256, safe zip extraction
│   ├── cheesly-storage/              # Local SQLite persistence (preferences, profiles, themes)
│   ├── cheesly-capture/              # Windows GDI screen capture + Win32 animated multi-arrow overlay
│   ├── cheesly-vision/               # Chessboard localization, multi-theme classifier & state tracker
│   ├── cheesly-chess-engine/         # Custom bitboard Rust chess engine (Cheesly Engine 4.0)
│   ├── cheesly-analysis/             # LocalAnalysisEngine (in-process) + optional RemoteAnalysisClient
│   ├── cheesly-ui/                   # Native egui HUD, Win Chance %, Move History & Settings
│   ├── cheesly-client/               # Standalone Windows desktop executable (cheesly.exe)
│   ├── cheesly-updater/              # Optional Ed25519 signed auto-updater (cheesly-updater.exe)
│   ├── cheesly-engine/               # Optional server-side UCI worker pool
│   └── cheesly-server/               # Optional Axum backend for self-hosted release distribution
├── deployment/                       # Optional Linux systemd/logrotate deployment scripts
├── docs/
│   ├── ARCHITECTURE.md               # Detailed system & security architecture
│   ├── LEGAL_AND_PRIVACY.md          # Privacy & permitted use documentation
│   └── images/                       # README demonstration visuals
├── tests/                            # Offline local E2E & real-screenshot regression suite
└── xtask/                            # Optional release packaging & server ops CLI
```

---

## Download (Ready-to-Run Windows Binary)

Grab the prebuilt Windows executable directly from the **[Releases](https://github.com/mclol0/Cheesly/releases/latest)** page — no Rust toolchain, server, or setup required:

1. Download **`cheesly.exe`** (or **`Cheesly-v1.3.0-windows-x86_64.zip`**) from [Latest Release](https://github.com/mclol0/Cheesly/releases/latest).
2. Double-click `cheesly.exe`.
3. Select **White** or **Black** and press **START** with a chessboard open in any browser.

---

## Quick Start (Build from Source)

### Prerequisites
- **Rust 1.80+** (`rustup` with `x86_64-pc-windows-msvc` on Windows)

### Build & Run (No Server or `.env` Required)
```powershell
# 1. Run full offline workspace tests (vision, local engine, overlay, storage, UI)
cargo test --workspace

# 2. Build optimized standalone Windows executable (cheesly.exe)
cargo build --release -p cheesly-client

# 3. Verify startup, SQLite persistence & local Cheesly Engine 4.0 sanity search
.\target\release\cheesly.exe --headless-verify

# 4. Launch Cheesly
.\target\release\cheesly.exe
```

> **Tip for maximum local engine speed:** Compile with native CPU instructions (BMI2/POPCNT/AVX2) for your machine:
> ```powershell
> $env:RUSTFLAGS = "-C target-cpu=native"; cargo build --release -p cheesly-client
> ```

---

## Privacy & Permitted Use

- **100% Local Execution:** Screen capture, board detection, and chess engine analysis run strictly locally in volatile memory on your PC; screenshots are never written to disk or transmitted over any network.
- **Permitted Use:** Cheesly is designed as a read-only visual chess analysis, training, and post-game study companion. Users are solely responsible for complying with the Fair Play policies and Terms of Service of any chess platform or tournament. See [docs/LEGAL_AND_PRIVACY.md](docs/LEGAL_AND_PRIVACY.md) and [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) for full details.
