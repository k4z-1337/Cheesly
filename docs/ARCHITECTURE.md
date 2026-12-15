# Cheesly Architecture & Security Documentation

## Overview
Cheesly is a **100% local, standalone Windows chess analysis application** written end-to-end in Rust, with an optional server crate retained for self-hosted release distribution:

1. **Cheesly Standalone Desktop Client (`cheesly.exe` + optional `cheesly-updater.exe`)**:
   - Native Windows GUI (`eframe`/`egui`) with zero account/login or server requirement
   - **In-Process Local Chess Engine (`cheesly-chess-engine` + `LocalAnalysisEngine`):** Runs **Cheesly Engine 4.0** (custom bitboard Rust engine with 4-way clustered TT, staged move picking, continuation & correction histories, MultiPV `1..=5`, native WDL, LRU position cache, and instant preemption) directly inside `cheesly.exe` on a configurable background CPU thread pool (`Threads`, `Hash MB`, `Depth`, `Think ms`, `Lines`)
   - Browser-agnostic Windows GDI screen capture (`cheesly-capture`) working across Chrome, Edge, Firefox, Brave, Opera, and standalone chess apps
   - Click-through `WDA_EXCLUDEFROMCAPTURE` Win32 layered multi-arrow overlay (`cheesly-capture::overlay`) rendering primary `#1` moves (Emerald Green / Solar Gold Checkmate / Animated Thinking Cyan) plus playable `#2` Royal Blue and `#3` Lavender-Purple candidate arrows
   - Local RAM chessboard grid detection, adaptive multi-theme recognition (Classic, Neo, Light/Modern), hot mid-match start, orientation tracking, drag-hover filtering, and legal-move-validated FEN extraction (`cheesly-vision` + `cheesly-core`)
   - Local SQLite persistence (`cheesly-storage`) preserving preferences, calibration profiles, custom themes, and optional update state
   - Optional Ed25519-verified updater (`cheesly-updater`, disabled by default for 100% offline startup) with SHA-256 verification, startup health handshakes, and automatic rollback
   - **100% offline by default:** never uploads screenshots, browser DOM contents, FENs, or telemetry to any external server.

2. **Optional Self-Hosted Server (`cheesly-server`)**:
   - Retained in the workspace for optional remote hosting, signed release distribution, and `cargo xtask` deployment/release workflows.

## Local Build & Test Commands
```powershell
# Run the full test suite (100% offline)
cargo test --workspace

# Build optimized standalone Windows executable
cargo build --release -p cheesly-client

# Verify startup, SQLite persistence & local Cheesly Engine 4.0 sanity search
.\target\release\cheesly.exe --headless-verify

# Launch Cheesly desktop client directly
cargo run --release -p cheesly-client
```
