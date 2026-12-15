<div align="center">

# ♟️ Cheesly

**100% Local Native Windows Chess Analysis HUD, Browser-Agnostic RAM Vision & In-Process Rust Chess Engine**

![Version](https://img.shields.io/badge/version-1.3.1-4ade80?style=flat-square)
[![Download Latest](https://img.shields.io/github/v/release/k4z-1337/Cheesly?label=Download%20Windows%20x64&color=22c55e&style=flat-square)](https://github.com/k4z-1337/Cheesly/releases/latest)
![Rust](https://img.shields.io/badge/rust-1.80%2B-f97316?style=flat-square&logo=rust&logoColor=white)
![Platform](https://img.shields.io/badge/platform-Windows%20x86__64-3b82f6?style=flat-square)
![Engine](https://img.shields.io/badge/engine-Local%20In--Process%20Rust-8b5cf6?style=flat-square)
![Offline](https://img.shields.io/badge/network-100%25%20Offline-eab308?style=flat-square)

</div>

---

## Overview

**Cheesly** is a self-contained, **100% local** native Windows chess analysis and study HUD written end-to-end in Rust — zero server, zero accounts, zero internet access, and zero external engine binaries:

- **In-Process Local Chess Engine (`Cheesly Engine 4.0`)** — Custom bitboard Rust chess engine (`crates/cheesly-chess-engine`) compiled directly into `cheesly.exe` on a configurable CPU thread pool with a persistent 4-way transposition table, LRU position cache, MultiPV (`1..=5`), native WDL probabilities, and instant preemption.
- **Browser-Agnostic Local RAM Vision** — Visually detects chessboards in **any browser or chess app** strictly in volatile memory (zero browser extensions, zero DOM injection, zero screenshots saved to disk).
- **Animated Multi-Arrow Overlay & Compact HUD** — Click-through (`WDA_EXCLUDEFROMCAPTURE`) layered candidate arrows rendered directly over the board alongside live player Win Chance `%`, evaluation bar, color-coded MultiPV lines, and auto-scrolling Move History.

> **100% Local & Private:** Screen capture, piece classification, legal FEN validation, and engine search all execute locally in RAM on your PC. Cheesly makes zero network connections.

---

## Live Demonstration

### Real-Time Multi-Arrow Overlay & Compact Analysis HUD

![Cheesly Local Engine Multi-Arrow Overlay and Compact HUD](docs/images/cheesly-demo-live.png)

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

---

## Architecture

```mermaid
flowchart LR
    subgraph Desktop["Cheesly Standalone Windows Client (100% Local, Zero Network Dependencies)"]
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
├── Cargo.toml                        # Workspace root (v1.3.1 — 100% local crates)
├── .github/workflows/release.yml     # Automated Windows x86_64 GitHub Release CI
├── crates/
│   ├── cheesly-core/                 # Legal chess rules, FEN, SAN/UCI, PGN
│   ├── cheesly-chess-engine/         # Custom bitboard Rust chess engine (Cheesly Engine 4.0)
│   ├── cheesly-capture/              # Windows GDI screen capture + Win32 animated multi-arrow overlay
│   ├── cheesly-vision/               # Chessboard localization, multi-theme classifier & state tracker
│   ├── cheesly-storage/              # Local SQLite persistence (preferences, profiles, themes)
│   ├── cheesly-analysis/             # In-process LocalAnalysisEngine coordinator & LRU cache
│   ├── cheesly-ui/                   # Native egui HUD, Win Chance %, Move History & Settings
│   └── cheesly-client/               # Standalone Windows desktop executable (cheesly.exe)
├── docs/
│   ├── ARCHITECTURE.md               # System architecture overview
│   ├── LEGAL_AND_PRIVACY.md          # Privacy & permitted use documentation
│   └── images/                       # README demonstration visuals
└── tests/                            # Offline local E2E & real-screenshot regression suite
```

---

## Download (Ready-to-Run Windows Binary)

Grab the prebuilt Windows executable directly from the **[Releases](https://github.com/k4z-1337/Cheesly/releases/latest)** page — no Rust toolchain or setup required:

1. Download **`cheesly.exe`** (or **`Cheesly-v1.3.1-windows-x86_64.zip`**) from [Latest Release](https://github.com/k4z-1337/Cheesly/releases/latest).
2. Double-click `cheesly.exe`.
3. Select **White** or **Black** and press **START** with a chessboard open in any browser.

---

## Quick Start (Build from Source)

### Prerequisites
- **Rust 1.80+** (`rustup` with `x86_64-pc-windows-msvc` on Windows)

```powershell
# 1. Run full offline workspace tests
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
