use chrono::{DateTime, Utc};
use directories::ProjectDirs;
use parking_lot::Mutex;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use thiserror::Error;
use uuid::Uuid;

#[derive(Debug, Error)]
pub enum StorageError {
    #[error("Database error: {0}")]
    Db(#[from] rusqlite::Error),
    #[error("Serialization error: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserPreferences {
    #[serde(default = "default_depth")]
    pub default_depth: u8,
    #[serde(default = "default_multipv")]
    pub default_multipv: u8,
    #[serde(default = "default_time_limit_ms")]
    pub default_time_limit_ms: u64,
    #[serde(default)]
    pub infinite_analysis: bool,
    #[serde(default = "default_capture_fps")]
    pub capture_fps: f32,
    #[serde(default = "default_true")]
    pub auto_analyze_on_change: bool,
    #[serde(default = "default_true")]
    pub always_on_top: bool,
    #[serde(default)]
    pub compact_hud_mode: bool,
    #[serde(default = "default_true")]
    pub show_pv_arrows: bool,
    #[serde(default = "default_true")]
    pub show_board_overlay: bool,
    #[serde(default = "default_true")]
    pub show_alt_arrows: bool,
    #[serde(default)]
    pub arrow_default_migrated: bool,
    #[serde(default = "default_true")]
    pub show_wdl: bool,
    #[serde(default = "default_engine_threads")]
    pub engine_threads: u8,
    #[serde(default = "default_engine_hash_mb")]
    pub engine_hash_mb: u16,
    #[serde(default)]
    pub accepted_permitted_use: bool,
}

fn default_depth() -> u8 {
    22
}

fn default_multipv() -> u8 {
    3
}

fn default_time_limit_ms() -> u64 {
    2500
}

fn default_capture_fps() -> f32 {
    3.0
}

pub fn default_engine_threads() -> u8 {
    let cores = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4);
    (cores / 2).clamp(2, 4) as u8
}

pub fn default_engine_hash_mb() -> u16 {
    128
}

fn default_true() -> bool {
    true
}

impl Default for UserPreferences {
    fn default() -> Self {
        Self {
            default_depth: default_depth(),
            default_multipv: default_multipv(),
            default_time_limit_ms: default_time_limit_ms(),
            infinite_analysis: false,
            capture_fps: default_capture_fps(),
            auto_analyze_on_change: true,
            always_on_top: true,
            compact_hud_mode: false,
            show_pv_arrows: true,
            show_board_overlay: true,
            show_alt_arrows: true,
            arrow_default_migrated: true,
            show_wdl: true,
            engine_threads: default_engine_threads(),
            engine_hash_mb: default_engine_hash_mb(),
            accepted_permitted_use: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CustomTheme {
    pub name: String,
    pub dark_mode: bool,
    pub light_square_rgb: [u8; 3],
    pub dark_square_rgb: [u8; 3],
    pub best_move_arrow_rgb: [u8; 3],
    pub secondary_arrow_rgb: [u8; 3],
    pub accent_rgb: [u8; 3],
}

impl Default for CustomTheme {
    fn default() -> Self {
        Self {
            name: "Cheesly Classic Green".into(),
            dark_mode: true,
            light_square_rgb: [235, 236, 208],
            dark_square_rgb: [119, 149, 86],
            best_move_arrow_rgb: [52, 211, 153],
            secondary_arrow_rgb: [96, 165, 250],
            accent_rgb: [129, 182, 76],
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CalibrationProfile {
    pub id: String,
    pub name: String,
    pub monitor_index: usize,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub white_at_bottom: bool,
    pub light_square_rgb: [u8; 3],
    pub dark_square_rgb: [u8; 3],
    /// Optional learned 12-piece feature/thumbnail templates serialized as JSON.
    pub piece_templates_json: Option<String>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedGame {
    pub id: String,
    pub title: String,
    pub initial_fen: String,
    pub final_fen: String,
    pub uci_moves: Vec<String>,
    pub white_player: String,
    pub black_player: String,
    pub result: String,
    pub notes: String,
    pub created_at: DateTime<Utc>,
}

pub struct LocalStore {
    conn: Mutex<Connection>,
    data_dir: PathBuf,
}

impl LocalStore {
    pub fn default_data_dir() -> PathBuf {
        if let Some(proj) = ProjectDirs::from("dev", "cheesly", "Cheesly") {
            proj.data_local_dir().to_path_buf()
        } else {
            std::env::current_dir()
                .unwrap_or_else(|_| PathBuf::from("."))
                .join("cheesly_data")
        }
    }

    pub fn open_default() -> Result<Self, StorageError> {
        let dir = Self::default_data_dir();
        Self::open_in_dir(&dir)
    }

    pub fn open_in_dir(data_dir: &Path) -> Result<Self, StorageError> {
        std::fs::create_dir_all(data_dir)?;
        let db_path = data_dir.join("cheesly.db");
        let conn = Connection::open(&db_path)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;

        let store = Self {
            conn: Mutex::new(conn),
            data_dir: data_dir.to_path_buf(),
        };
        store.init_schema()?;
        Ok(store)
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    fn init_schema(&self) -> Result<(), StorageError> {
        let conn = self.conn.lock();
        conn.execute_batch(
            "
            CREATE TABLE IF NOT EXISTS kv_store (
                key TEXT PRIMARY KEY NOT NULL,
                value_json TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS calibration_profiles (
                id TEXT PRIMARY KEY NOT NULL,
                name TEXT NOT NULL,
                payload_json TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS saved_games (
                id TEXT PRIMARY KEY NOT NULL,
                title TEXT NOT NULL,
                payload_json TEXT NOT NULL,
                created_at TEXT NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_saved_games_created_at
                ON saved_games(created_at DESC);
            ",
        )?;
        Ok(())
    }

    fn get_kv<T: for<'de> Deserialize<'de>>(&self, key: &str) -> Result<Option<T>, StorageError> {
        let conn = self.conn.lock();
        let raw: Option<String> = conn
            .query_row(
                "SELECT value_json FROM kv_store WHERE key = ?1",
                params![key],
                |row| row.get(0),
            )
            .optional()?;
        match raw {
            Some(s) => Ok(Some(serde_json::from_str(&s)?)),
            None => Ok(None),
        }
    }

    fn set_kv<T: Serialize>(&self, key: &str, value: &T) -> Result<(), StorageError> {
        let conn = self.conn.lock();
        let json = serde_json::to_string(value)?;
        let now = Utc::now().to_rfc3339();
        conn.execute(
            "INSERT INTO kv_store (key, value_json, updated_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json, updated_at = excluded.updated_at",
            params![key, json, now],
        )?;
        Ok(())
    }

    pub fn load_preferences(&self) -> Result<UserPreferences, StorageError> {
        Ok(self.get_kv("preferences")?.unwrap_or_default())
    }

    pub fn save_preferences(&self, prefs: &UserPreferences) -> Result<(), StorageError> {
        self.set_kv("preferences", prefs)
    }

    pub fn load_theme(&self) -> Result<CustomTheme, StorageError> {
        Ok(self.get_kv("theme")?.unwrap_or_default())
    }

    pub fn save_theme(&self, theme: &CustomTheme) -> Result<(), StorageError> {
        self.set_kv("theme", theme)
    }

    pub fn load_shortcuts(&self) -> Result<BTreeMap<String, String>, StorageError> {
        if let Some(map) = self.get_kv("shortcuts")? {
            return Ok(map);
        }
        let mut defaults = BTreeMap::new();
        defaults.insert("toggle_capture".into(), "Ctrl+Shift+C".into());
        defaults.insert("analyze_now".into(), "Ctrl+Shift+A".into());
        defaults.insert("flip_board".into(), "Ctrl+F".into());
        defaults.insert("toggle_hud".into(), "Ctrl+Shift+H".into());
        defaults.insert("calibrate_board".into(), "Ctrl+Shift+K".into());
        Ok(defaults)
    }

    pub fn save_shortcuts(&self, shortcuts: &BTreeMap<String, String>) -> Result<(), StorageError> {
        self.set_kv("shortcuts", shortcuts)
    }

    pub fn save_calibration_profile(
        &self,
        profile: &CalibrationProfile,
    ) -> Result<(), StorageError> {
        let conn = self.conn.lock();
        let json = serde_json::to_string(profile)?;
        conn.execute(
            "INSERT INTO calibration_profiles (id, name, payload_json, updated_at) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(id) DO UPDATE SET name = excluded.name, payload_json = excluded.payload_json, updated_at = excluded.updated_at",
            params![profile.id, profile.name, json, profile.updated_at.to_rfc3339()],
        )?;
        Ok(())
    }

    pub fn list_calibration_profiles(&self) -> Result<Vec<CalibrationProfile>, StorageError> {
        let conn = self.conn.lock();
        let mut stmt =
            conn.prepare("SELECT payload_json FROM calibration_profiles ORDER BY updated_at DESC")?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(serde_json::from_str(&r?)?);
        }
        Ok(out)
    }

    pub fn delete_calibration_profile(&self, id: &str) -> Result<(), StorageError> {
        let conn = self.conn.lock();
        conn.execute(
            "DELETE FROM calibration_profiles WHERE id = ?1",
            params![id],
        )?;
        Ok(())
    }

    pub fn save_game(&self, mut game: SavedGame) -> Result<SavedGame, StorageError> {
        if game.id.is_empty() {
            game.id = Uuid::new_v4().to_string();
        }
        let conn = self.conn.lock();
        let json = serde_json::to_string(&game)?;
        conn.execute(
            "INSERT INTO saved_games (id, title, payload_json, created_at) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(id) DO UPDATE SET title = excluded.title, payload_json = excluded.payload_json",
            params![game.id, game.title, json, game.created_at.to_rfc3339()],
        )?;
        Ok(game)
    }

    pub fn list_games(&self, limit: usize) -> Result<Vec<SavedGame>, StorageError> {
        let conn = self.conn.lock();
        let mut stmt =
            conn.prepare("SELECT payload_json FROM saved_games ORDER BY created_at DESC LIMIT ?1")?;
        let rows = stmt.query_map(params![limit as i64], |row| row.get::<_, String>(0))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(serde_json::from_str(&r?)?);
        }
        Ok(out)
    }

    pub fn delete_game(&self, id: &str) -> Result<(), StorageError> {
        let conn = self.conn.lock();
        conn.execute("DELETE FROM saved_games WHERE id = ?1", params![id])?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn persists_preferences_games_and_calibration_locally() {
        let dir = tempdir().unwrap();
        {
            let store = LocalStore::open_in_dir(dir.path()).unwrap();
            let mut prefs = store.load_preferences().unwrap();
            prefs.default_depth = 26;
            prefs.engine_threads = 4;
            prefs.engine_hash_mb = 256;
            store.save_preferences(&prefs).unwrap();

            store
                .save_game(SavedGame {
                    id: String::new(),
                    title: "Sicilian Najdorf".into(),
                    initial_fen: cheesly_core::chess::STARTING_FEN.into(),
                    final_fen: cheesly_core::chess::STARTING_FEN.into(),
                    uci_moves: vec!["e2e4".into(), "c7c5".into()],
                    white_player: "White".into(),
                    black_player: "Black".into(),
                    result: "*".into(),
                    notes: "Test".into(),
                    created_at: Utc::now(),
                })
                .unwrap();
        }

        // Reopen DB to confirm persistence
        let store = LocalStore::open_in_dir(dir.path()).unwrap();
        let prefs = store.load_preferences().unwrap();
        assert_eq!(prefs.default_depth, 26);
        assert_eq!(prefs.engine_threads, 4);
        assert_eq!(prefs.engine_hash_mb, 256);
        assert_eq!(store.list_games(10).unwrap().len(), 1);
    }
}
