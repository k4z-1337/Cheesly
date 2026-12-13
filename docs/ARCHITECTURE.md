# Cheesly Architecture & Security Documentation

## Overview
Cheesly consists of two strictly isolated Rust applications within one Cargo workspace sharing core chess, protocol, and cryptographic verification crates:

1. **Cheesly Desktop Client (`cheesly.exe` + `cheesly-updater.exe`)**:
   - Native Windows GUI (`eframe`/`egui`) designed for minimal CPU/RAM overhead
   - Browser-agnostic Windows GDI screen capture (`cheesly-capture`) working across Chrome, Edge, Firefox, Brave, Opera, and standalone chess apps
   - Click-through `WDA_EXCLUDEFROMCAPTURE` Win32 layered multi-arrow overlay (`cheesly-capture::overlay`) rendering primary `#1` moves (Emerald Green / Solar Gold Checkmate / Animated Thinking Cyan) plus playable `#2` Royal Blue and `#3` Lavender-Purple candidate arrows
   - Local RAM chessboard grid detection, adaptive multi-theme recognition (Classic, Neo, Light/Modern), hot mid-match start, orientation tracking, drag-hover filtering, and legal-move-validated FEN extraction (`cheesly-vision` + `cheesly-core`)
   - Persistent WSS real-time client (`cheesly-analysis`) with exponential reconnect backoff, heartbeats, latency telemetry, request cancellation, stale response rejection, and duplicate suppression
   - Local SQLite persistence (`cheesly-storage`) preserving preferences, calibration profiles, move history state, custom themes, auth sessions, and update recovery metadata across upgrades
   - Ed25519-verified automatic updater (`cheesly-updater`) with background downloads, SHA-256 verification, staging, health handshake verification, and automatic rollback
   - **Never bundles any local chess engine binary, `.env`, SSH keys, database credentials, or update signing private keys.**
   - **Never saves or uploads screenshots, browser DOM contents, or raw screen pixels.**

2. **Cheesly Remote Server (`cheesly-server` + remote-only `cheesly-uci`)**:
   - Rust + Axum + Tokio + PostgreSQL + structured `tracing` + JSONL engine telemetry
   - Custom Rust UCI chess engine (**Cheesly Engine 4.0**, `crates/cheesly-chess-engine`) compiled natively for the server CPU (`target-cpu=native` with BMI2 PEXT/POPCNT/AVX2) running strictly server-side in a persistent multi-worker pool (`cheesly-engine`) with bounded thread/hash caps, MultiPV streaming, WDL probabilities, request queueing, backpressure, cancellation, crash recovery, automatic worker recycling, and LRU position caching
   - Authenticated REST & WebSocket APIs (`/api/v1/...`) with Argon2id passwords, JWT sessions, RBAC (Admin vs Client), daily quotas, rate limiting, security headers, billing/invoicing, and PostgreSQL audit logging
   - Cryptographically verified release upload, atomic manifest publishing, release retention, and rollback endpoints hosted behind TLS/Cloudflare

## Release & Deployment Commands
```powershell
# Generate isolated Ed25519 update signing keypair
cargo xtask keygen

# Deploy backend server & native CPU-optimized cheesly-uci to remote Linux host
cargo xtask deploy-server

# Single-command validated build, sign, upload, verify, and atomic publish
cargo xtask release --version 1.2.5 --channel stable --notes "Release highlights"

# Remote server operations & diagnostics
cargo xtask server-status
cargo xtask server-logs --lines 100
cargo xtask engine-logs --lines 60
cargo xtask server-restart
cargo xtask rollback-server
cargo xtask rollback-release --channel stable --version 1.2.4
```
