/* Copyright 2026 Justin Madru <justin.jdm64@gmail.com>
 * SPDX-License-Identifier: Apache-2.0
 */

use std::{
    error::Error,
    path::PathBuf,
    sync::{Mutex, PoisonError},
};

static SESSION_DIR: Mutex<Option<PathBuf>> = Mutex::new(None);

pub struct Dirs;

impl Dirs {
    pub fn set_sessions_dir(path: Option<PathBuf>) {
        *SESSION_DIR.lock().unwrap_or_else(PoisonError::into_inner) = path;
    }

    fn session_dir_override() -> Option<PathBuf> {
        SESSION_DIR
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    ///
    /// --- Config Dirs ---
    ///
    pub fn config_dir() -> Result<PathBuf, Box<dyn Error>> {
        let Some(path) = dirs::config_dir() else {
            return Err("unable to find config dir".into());
        };
        Ok(path.join("gaius"))
    }

    pub fn config_file() -> Result<PathBuf, Box<dyn Error>> {
        Ok(Self::config_dir()?.join("config.toml"))
    }

    pub fn skills_dir() -> Result<Vec<PathBuf>, Box<dyn Error>> {
        let mut global_dirs = vec![];
        global_dirs.push(Self::config_dir()?.join("skills"));
        if let Some(home) = dirs::home_dir() {
            global_dirs.push(home.join(".agents/skills"));
        }

        Ok(global_dirs)
    }

    pub fn display_prefs_file() -> Result<PathBuf, Box<dyn Error>> {
        Ok(Self::config_dir()?.join("prefs_display.json"))
    }

    ///
    /// --- Data Dirs ---
    ///
    pub fn data_dir() -> Result<PathBuf, Box<dyn Error>> {
        let Some(path) = dirs::data_dir() else {
            return Err("unable to find data dir".into());
        };
        Ok(path.join("gaius"))
    }

    pub fn sessions_dir() -> Result<PathBuf, Box<dyn Error>> {
        if let Some(path) = Self::session_dir_override() {
            return Ok(path);
        }
        Ok(Self::data_dir()?.join("sessions"))
    }

    pub fn auth_file(provider: &str) -> Result<PathBuf, Box<dyn Error>> {
        Self::validate_provider(provider)?;
        Ok(Self::data_dir()?.join(format!("auth_{provider}.json")))
    }

    pub fn session_file(session_id: &str) -> Result<PathBuf, Box<dyn Error>> {
        Self::validate_session_id(session_id)?;
        Ok(Self::sessions_dir()?.join(format!("{}.mpk", session_id)))
    }

    pub fn validate_session_id(session_id: &str) -> Result<(), Box<dyn Error>> {
        if session_id.is_empty() {
            return Err("Session id cannot be empty".into());
        }

        if session_id.contains('/') || session_id.contains('\\') {
            return Err("Session id cannot contain path separators".into());
        }

        Ok(())
    }

    pub fn validate_provider(provider: &str) -> Result<(), Box<dyn Error>> {
        if provider.is_empty() {
            return Err("Provider name cannot be empty".into());
        }

        if provider.contains('/') || provider.contains('\\') {
            return Err("Provider name cannot contain path separators".into());
        }

        if provider == "." || provider == ".." {
            return Err("Provider name cannot be a path component".into());
        }

        Ok(())
    }

    ///
    /// --- Cache Dirs ---
    ///
    pub fn cache_dir() -> Result<PathBuf, Box<dyn Error>> {
        let Some(path) = dirs::cache_dir() else {
            return Err("unable to find data dir".into());
        };
        Ok(path.join("gaius"))
    }

    pub fn models_cache() -> Result<PathBuf, Box<dyn Error>> {
        Ok(Self::cache_dir()?.join("models_cache.json"))
    }

    pub fn models_recent() -> Result<PathBuf, Box<dyn Error>> {
        Ok(Dirs::cache_dir()?.join("models_recent.json"))
    }

    pub fn prompt_history_file() -> Result<PathBuf, Box<dyn Error>> {
        Ok(Self::cache_dir()?.join("prompt_history.json"))
    }

    pub fn last_agent() -> Result<PathBuf, Box<dyn Error>> {
        Ok(Self::cache_dir()?.join("last_agent.json"))
    }
}
