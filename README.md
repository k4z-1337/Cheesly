<div align="center">

# ♟️ Cheesly

**Lightweight Native Windows Chess Analysis HUD, Browser-Agnostic Local Vision & Remote Rust UCI Engine Platform**

![Version](https://img.shields.io/badge/version-1.2.5-4ade80?style=flat-square)
![Rust](https://img.shields.io/badge/rust-1.80%2B-f97316?style=flat-square&logo=rust&logoColor=white)
![Platform](https://img.shields.io/badge/client-Windows%20x86__64-3b82f6?style=flat-square)
![Server](https://img.shields.io/badge/server-Linux%20%7C%20Axum%20%7C%20PostgreSQL-8b5cf6?style=flat-square)
![Updates](https://img.shields.io/badge/updates-Ed25519%20Signed-eab308?style=flat-square)

</div>

---

## Overview

**Cheesly** is a split-architecture chess analysis and training platform written end-to-end in Rust:

1. **Cheesly Desktop Client (`cheesly.exe` + `cheesly-updater.exe`)** — An ultra-lightweight native Windows (`eframe`/`egui`) HUD that visually detects chessboards in **any browser or chess app** strictly in local RAM, validates legal chess positions locally, streams real-time MultiPV evaluations from your remote server over WSS, renders an animated click-through move-arrow overlay directly over the board, and automatically updates itself via Ed25519-signed manifests.
2. **Cheesly Remote Server (`cheesly-server` + remote-only `cheesly-uci`)** — A production Rust/Axum backend hosting a persistent pool of **Cheesly Engine 4.0** (our custom bitboard Rust UCI chess engine compiled with native CPU ISA extensions like BMI2/POPCNT/AVX2), streaming progressively deeper evaluations, WDL win probabilities, and cryptographically signed desktop updates.

> **Strict Separation:** No chess engine binary is bundled with the desktop client, and no screenshots, browser contents, or raw pixels ever leave your machine. Only validated chess FEN strings and analysis parameters travel over TLS/WSS.

---

## Live Demonstration

### Real-Time Multi-Arrow Overlay & Compact Analysis HUD

![Cheesly v1.2.5 Live Multi-Arrow Overlay and Compact HUD](docs/images/cheesly-demo-live.png)

### Dynamic Visual Arrow States

Cheesly's click-through Win32 layered overlay (`WDA_EXCLUDEFROMCAPTURE`) adapts dynamically to the engine's search state and filters out weak blunders automatically:

![Cheesly Dynamic Overlay Arrow States — Thinking Cyan, Finalized Multi-Arrow, and Forced Checkmate Gold](docs/images/cheesly-arrow-states.png)

| Arrow Color | Meaning | Behavior |
| :--- | :--- | :--- |
| 🟦 **Pulsing Sky Cyan** | **Thinking (`#1`)** | Rotating 4-arc orbital source beacon and traveling energy pulse while the remote engine deepens its search. |
| 🟩 **Emerald Green** | **Finalized Best Move (`#1`)** | Settled top recommendation with glowing corner-bracket reticles and lock-in shockwave ripple. Always rendered on top. |
| 🟨 **Solar Gold** | **Forced Checkmate (`#1`)** | Radiant golden arrow and concentric target lock ring (`Win 100%`). Automatically hides non-mate alternate arrows so forced mates stay unmistakable. |
| 🔵 **Vivid Royal Blue** | **Playable Alternate (`#2`)** | Slimmer `0.78×` secondary candidate arrow — shown only when within `1.50` pawns of `#1` (or cleanly winning in crushing positions). |
| 🟣 **Lavender-Purple** | **Playable Alternate (`#3`)** | Slimmer `0.66×` third candidate arrow — hidden automatically if it blunders material or walks into checkmate. |

---

## Key Features

### Desktop Client (`cheesly.exe`)
- **Zero-Injection Visual Recognition:** Browser-agnostic Windows GDI capture (`cheesly-capture`) works across Chrome, Edge, Firefox, Brave, Opera, and standalone chess apps — zero browser extensions, zero DOM injection, zero process memory reading.
- **Multi-Theme & Hot Mid-Match Detection:** Automatically recognizes classic green/wood, Neo, and high-brightness Light/Modern themes using adaptive 1D Otsu piece-color separation, eroded interior luminance sampling, drag-hover filtering, and hot mid-match start support from any move number or board orientation.
- **Live Player Win Chance `%` & Eval Bar:** Real-time WDL-backed expected score badge (`Win XX%`) synchronized with a horizontal evaluation bar from your chosen color's perspective.
- **Color-Coded MultiPV Lines & Auto-Scrolling Move History:** Top `#1 / #2 / #3` lines match the board arrow colors at a glance, paired with a chronological SAN Move History panel featuring auto-scroll and a `v Latest` jump button.
- **1-Click HUD Controls:** Instant **Arrow**, **Alt**, **Pin** (always-on-top), **White / Black**, **Turn Flip**, and **START / STOP** controls inside a compact dark-mode window.
- **Cryptographically Verified Auto-Updater:** Separate `cheesly-updater.exe` verifies Ed25519 manifest signatures, artifact SHA-256 checksums, platform/semver downgrade protection, safe zip extraction, startup health handshakes, and automatic rollback while preserving all user settings and SQLite data.

### Remote Analysis & Distribution Server (`cheesly-server`)
- **Custom Remote-Only Rust Engine (`cheesly-uci`):** Bitboard magic/PEXT move generation, 4-way clustered Transposition Table, staged move picking, continuation & correction histories, LMR/NMP/razoring/RFP/probcut, tapered evaluation, native WDL calculation, and true MultiPV (`1..=5`) isolation.
- **Managed Persistent Engine Pool:** Hardware-aware CPU/ISA detection, persistent worker recycling, bounded thread & hash allocation per instance, request queueing, backpressure, cancellation, crash recovery, and LRU position caching.
- **Real-Time WSS Streaming:** Exponential reconnect backoff, heartbeats, latency readout (`ms`), unique request IDs, stale-response rejection, and duplicate suppression.
- **Structured Telemetry & Diagnostics:** Remote JSONL engine diagnostics (`cargo xtask engine-logs`) + local client debug logs (`%LOCALAPPDATA%\k4z\Cheesly\data\logs\cheesly-debug.log`).
- **Production Security:** TLS/WSS, JWT device & user sessions, Argon2id password hashing, RBAC (Admin vs. Client), rate limiting, security headers, and PostgreSQL audit logging.

---

## Architecture

```mermaid
flowchart LR
    subgraph Desktop["Windows Desktop Client (Lightweight, Local RAM Only)"]
        CAP["cheesly-capture<br/>GDI Capture + WDA_EXCLUDEFROMCAPTURE<br/>Multi-Arrow Layered Overlay"]
        VIS["cheesly-vision + cheesly-core<br/>Board Grid, Multi-Theme Classifier<br/>& Legal FEN Validator"]
        HUD["cheesly-ui (eframe/egui)<br/>Compact HUD, Win %, History"]
        ANA["cheesly-analysis<br/>Persistent WSS Client"]
        UPD["cheesly-updater<br/>Ed25519 Verifier & Rollback"]
        DB[("cheesly-storage<br/>Local SQLite")]

        CAP -->|In-Memory Frame| VIS
        VIS -->|Validated FEN Only| HUD
        HUD --> ANA
        HUD --> CAP
        HUD --> DB
        HUD --> UPD
    end

    subgraph Server["Remote Linux Server (Axum + Tokio + PostgreSQL)"]
        API["cheesly-server<br/>REST /api/v1/* & WSS /api/v1/ws<br/>Auth, Rate Limits, Signed Releases"]
        POOL["cheesly-engine<br/>Persistent Worker Pool & LRU Cache"]
        UCI["cheesly-uci (Cheesly Engine 4.0)<br/>Native BMI2/AVX2 Rust UCI Workers"]
        PG[("PostgreSQL<br/>Users, Audit Logs, Billing")]
        REL[("Release Store<br/>Signed Manifests & Zips")]

        API --> POOL
        POOL --> UCI
        API --> PG
        API --> REL
    end

    ANA <-->|"WSS (FEN & MultiPV Streams Only)"| API
    UPD <-->|"HTTPS (Ed25519 Signed Manifests)"| API
```

---

## Workspace Structure

```text
Cheesly/
├── Cargo.toml                        # Workspace root (v1.2.5)
├── .env.example                      # Environment template (never commit real .env)
├── assets/
│   └── client_config.json            # Public client endpoints + Ed25519 public key ONLY
├── crates/
│   ├── cheesly-core/                 # Legal chess rules, FEN, SAN/UCI, PGN, shared config
│   ├── cheesly-protocol/             # Versioned REST, WSS, and signed update manifest schemas
│   ├── cheesly-security/             # Ed25519 signing/verification, SHA-256, JWT, Argon2id, safe zip
│   ├── cheesly-storage/              # Client SQLite persistence (preferences, profiles, update state)
│   ├── cheesly-capture/              # Windows GDI screen capture + Win32 animated multi-arrow overlay
│   ├── cheesly-vision/               # Chessboard localization, multi-theme classifier & state tracker
│   ├── cheesly-chess-engine/         # Remote-only Rust UCI chess engine (Cheesly Engine 4.0)
│   ├── cheesly-engine/               # Server-side persistent UCI worker pool, caching & diagnostics
│   ├── cheesly-analysis/             # Resilient desktop WSS client with reconnect & stale rejection
│   ├── cheesly-updater/              # Signed update manager + standalone cheesly-updater.exe
│   ├── cheesly-ui/                   # Native egui HUD, Win Chance %, Move History & Settings
│   ├── cheesly-client/               # Windows desktop application entrypoint (cheesly.exe)
│   └── cheesly-server/               # Axum HTTP/WSS backend, PostgreSQL, portal & release hosting
├── deployment/
│   ├── cheesly-server.service        # Isolated systemd unit
│   ├── cheesly.logrotate             # Log rotation config
│   └── deploy_remote.sh              # End-to-end remote Ubuntu build & deployment script
├── docs/
│   ├── ARCHITECTURE.md               # Detailed system & security architecture
│   ├── LEGAL_AND_PRIVACY.md          # Terms, privacy & permitted use documentation
│   └── images/                       # README demonstration visuals
├── tests/                            # End-to-end integration & real-screenshot regression suite
└── xtask/                            # Single-command build, signing, release & server ops CLI
```

---

## Getting Started

### Prerequisites
- **Rust 1.80+** (`rustup` with `x86_64-pc-windows-msvc` on Windows)
- **PostgreSQL 14+** (on the remote Linux server)
- **SSH access** to your Linux deployment host (configured via `.env`)

### 1. Configure Environment
Copy `.env.example` to `.env` and fill in your server, database, and domain settings (`.env` and `keys/` are excluded from Git via `.gitignore`):

```powershell
Copy-Item .env.example .env
```

### 2. Generate Isolated Ed25519 Update Signing Keypair
```powershell
cargo xtask keygen --key-id primary-2026
```
This keeps the Ed25519 private signing key isolated locally under `keys/` and writes only the public verification key into `assets/client_config.json`.

### 3. Run Locally & Execute Tests
```powershell
# Run full workspace unit & integration tests
cargo test --workspace

# Run the desktop client in release mode
cargo run --release -p cheesly-client

# Verify headless client startup & config integrity
.\target\release\cheesly.exe --headless-verify
```

---

## Deployment & Release Pipeline (`cargo xtask`)

Cheesly includes a complete automation suite in `xtask/`:

```powershell
# Deploy remote server, native CPU-optimized cheesly-uci, PostgreSQL schema & systemd service
cargo xtask deploy-server

# Single-command release: fmt -> clippy (-D warnings) -> tests -> Windows release build ->
# package zip -> SHA-256 -> Ed25519 sign -> upload -> verify -> atomic manifest publish
cargo xtask release --version 1.2.5 --channel stable --notes "Release notes here"

# Server monitoring & operations
cargo xtask server-status
cargo xtask server-logs --lines 100
cargo xtask engine-logs --lines 60
cargo xtask server-restart
cargo xtask rollback-server
cargo xtask rollback-release --channel stable --version 1.2.4
```

---

## API Routes

All server endpoints are versioned under `/api/v1`:

| Method | Route | Description |
| :--- | :--- | :--- |
| `GET` | `/api/v1/health` | Service liveness & uptime check |
| `GET` | `/api/v1/status` | Server status, worker pool metrics & active connections |
| `GET` | `/api/v1/engine/info` | Remote `cheesly-uci` hardware ISA, core count & limits |
| `POST` | `/api/v1/auth/device` | Desktop client session bootstrap |
| `POST` | `/api/v1/analyze` | Synchronous HTTP FEN analysis |
| `POST` | `/api/v1/analyze/cancel` | Cancel an active analysis job by `request_id` |
| `GET` | `/api/v1/ws` | Persistent WSS real-time MultiPV analysis stream |
| `GET` | `/api/v1/updates/latest` | Fetch Ed25519-signed latest manifest for channel/platform |
| `GET` | `/api/v1/updates/releases` | List retained releases & metadata |
| `GET` | `/api/v1/updates/download/{version}/{platform}` | Stream verified release archive |
| `GET` | `/api/v1/updates/changelog` | Channel release notes history |

Administrative release upload, atomic manifest publish, rollback, and engine-debug endpoints are isolated behind dedicated admin authentication (`X-Admin-Token` / Admin RBAC).

---

## Privacy, Security & Permitted Use

- **Local-Only Vision:** Screen capture and board recognition execute strictly in local volatile memory; screenshots are never written to disk or sent over the network.
- **Zero Embedded Secrets:** Deployment credentials, SSH keys, database passwords, and Ed25519 update-signing private keys are strictly excluded from client builds and version control.
- **Permitted Use:** Cheesly is designed as a read-only visual chess analysis, training, and post-game study tool. Users are solely responsible for complying with the Fair Play policies and Terms of Service of any chess platform or tournament. See [docs/LEGAL_AND_PRIVACY.md](docs/LEGAL_AND_PRIVACY.md) and [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) for full details.
