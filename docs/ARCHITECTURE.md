# Cheesly Architecture

## Overview
Cheesly is a **100% local, standalone Windows chess analysis application** written end-to-end in Rust with zero server, network, or external binary dependencies:

- **Native Windows GUI (`cheesly-client` + `cheesly-ui`)**: Compact `eframe`/`egui` HUD with 1-click `Arrow`, `Alt`, `Pin`, `White`/`Black`, `START`/`STOP`, Win Chance `%`, evaluation bar, color-coded MultiPV lines, and auto-scrolling Move History.
- **In-Process Local Chess Engine (`cheesly-chess-engine` + `cheesly-analysis`)**: Runs **Cheesly Engine 4.0** (custom bitboard Rust engine with 4-way clustered TT, Lazy SMP multithreading, staged move picking, continuation & correction histories, MultiPV `1..=5`, native WDL, LRU position cache, and sub-millisecond preemption) directly inside `cheesly.exe` on a configurable CPU thread pool (`Threads`, `Hash MB`, `Depth`, `Think ms`, `Lines`).
- **Screen Capture & Multi-Arrow Overlay (`cheesly-capture`)**: Browser-agnostic Windows GDI capture working across Chrome, Edge, Firefox, Brave, Opera, and standalone chess apps, paired with a click-through `WDA_EXCLUDEFROMCAPTURE` Win32 layered overlay drawing `#1` Emerald Green / Solar Gold Checkmate / Animated Thinking Cyan plus playable `#2` Royal Blue and `#3` Lavender-Purple candidate arrows.
- **Local RAM Vision & Legal Rules (`cheesly-vision` + `cheesly-core`)**: Chessboard localization, adaptive multi-theme classification (Classic, Neo, Light/Modern), hot mid-match start, orientation tracking, drag-hover filtering, and legal-move-validated FEN extraction strictly in volatile RAM.
- **Local Persistence (`cheesly-storage`)**: SQLite database storing user preferences, calibration profiles, themes, and saved games locally under `%LOCALAPPDATA%\cheesly\Cheesly\data`.

## Local Build & Test Commands
```powershell
# Run the full test suite (100% offline)
cargo test --workspace

# Build optimized standalone Windows executable
cargo build --release -p cheesly-client

# Verify startup, SQLite persistence & local Cheesly Engine 4.0 sanity search
.\target\release\cheesly.exe --headless-verify

# Launch Cheesly directly
.\target\release\cheesly.exe
```
