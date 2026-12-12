// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Persistent CLI configuration and named profiles.

use crate::output::OutputFormat;
use directories::ProjectDirs;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

pub const DEFAULT_BRIDGE_URL: &str = "http://127.0.0.1:3321";
pub const DEFAULT_ORIGIN: &str = "http://localhost";
pub const DEFAULT_TIMEOUT_SECS: u64 = 15;
pub const DEFAULT_PROFILE: &str = "default";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ProfileConfig {
    #[serde(default = "default_bridge_url")]
    pub bridge_url: String,
    #[serde(default = "default_origin")]
    pub origin: String,
    #[serde(default = "default_format_str")]
    pub format: String,
    #[serde(default = "default_timeout_secs")]
    pub timeout_secs: u64,
    #[serde(default)]
    pub no_color: bool,
}

fn default_bridge_url() -> String {
    DEFAULT_BRIDGE_URL.to_string()
}
fn default_origin() -> String {
    DEFAULT_ORIGIN.to_string()
}
fn default_format_str() -> String {
    "table".to_string()
}
fn default_timeout_secs() -> u64 {
    DEFAULT_TIMEOUT_SECS
}

impl Default for ProfileConfig {
    fn default() -> Self {
        Self {
            bridge_url: default_bridge_url(),
            origin: default_origin(),
            format: default_format_str(),
            timeout_secs: default_timeout_secs(),
            no_color: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CliConfigFile {
    #[serde(default = "default_profile_name")]
    pub active_profile: String,
    #[serde(default)]
    pub profiles: BTreeMap<String, ProfileConfig>,
}

fn default_profile_name() -> String {
    DEFAULT_PROFILE.to_string()
}

impl Default for CliConfigFile {
    fn default() -> Self {
        let mut profiles = BTreeMap::new();
        profiles.insert(DEFAULT_PROFILE.to_string(), ProfileConfig::default());
        Self {
            active_profile: DEFAULT_PROFILE.to_string(),
            profiles,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct GlobalOverrides {
    pub bridge_url: Option<String>,
    pub origin: Option<String>,
    pub format: Option<OutputFormat>,
    pub profile: Option<String>,
    pub timeout_secs: Option<u64>,
    pub quiet: bool,
    pub verbose: bool,
    pub no_color: bool,
    pub full: bool,
}

#[derive(Debug, Clone)]
pub struct RuntimeConfig {
    pub profile_name: String,
    pub bridge_url: String,
    pub origin: String,
    pub format: OutputFormat,
    pub format_explicit: bool,
    pub timeout_secs: u64,
    pub quiet: bool,
    pub verbose: bool,
    pub no_color: bool,
    pub full: bool,
}

pub fn config_file_path() -> PathBuf {
    if let Ok(custom) = std::env::var("HANDCASH_CLI_CONFIG") {
        if !custom.trim().is_empty() {
            return PathBuf::from(custom);
        }
    }
    if let Some(dirs) = ProjectDirs::from("io", "handcash", "handcash-cli") {
        return dirs.config_dir().join("config.json");
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
    PathBuf::from(home).join(".config").join("handcash-cli").join("config.json")
}

pub fn load_config_file() -> Result<CliConfigFile, String> {
    let path = config_file_path();
    if !path.exists() {
        return Ok(CliConfigFile::default());
    }
    let raw = fs::read_to_string(&path)
        .map_err(|e| format!("Failed to read config {}: {e}", path.display()))?;
    let mut cfg: CliConfigFile = serde_json::from_str(&raw)
        .map_err(|e| format!("Invalid JSON in {}: {e}", path.display()))?;
    if cfg.profiles.is_empty() {
        cfg.profiles
            .insert(DEFAULT_PROFILE.to_string(), ProfileConfig::default());
    }
    if cfg.active_profile.trim().is_empty() {
        cfg.active_profile = DEFAULT_PROFILE.to_string();
    }
    Ok(cfg)
}

pub fn save_config_file(cfg: &CliConfigFile) -> Result<PathBuf, String> {
    let path = config_file_path();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create config dir {}: {e}", parent.display()))?;
    }
    let raw = serde_json::to_string_pretty(cfg)
        .map_err(|e| format!("Failed to serialize config: {e}"))?;
    fs::write(&path, format!("{raw}\n"))
        .map_err(|e| format!("Failed to write config {}: {e}", path.display()))?;
    Ok(path)
}

pub fn resolve_runtime_config(overrides: &GlobalOverrides) -> Result<RuntimeConfig, String> {
    let file = load_config_file()?;
    let profile_name = overrides
        .profile
        .clone()
        .or_else(|| std::env::var("HANDCASH_PROFILE").ok().filter(|s| !s.trim().is_empty()))
        .unwrap_or_else(|| file.active_profile.clone());

    let profile = file
        .profiles
        .get(&profile_name)
        .cloned()
        .unwrap_or_default();

    let bridge_url = overrides
        .bridge_url
        .clone()
        .or_else(|| std::env::var("HANDCASH_BRIDGE_URL").ok().filter(|s| !s.trim().is_empty()))
        .unwrap_or(profile.bridge_url);

    let origin = overrides
        .origin
        .clone()
        .or_else(|| std::env::var("HANDCASH_ORIGIN").ok().filter(|s| !s.trim().is_empty()))
        .unwrap_or(profile.origin);

    let (format, format_explicit) = if let Some(fmt) = overrides.format {
        (fmt, true)
    } else if let Ok(env_fmt) = std::env::var("HANDCASH_FORMAT") {
        if env_fmt.trim().is_empty() {
            (OutputFormat::parse(&profile.format).unwrap_or(OutputFormat::Table), false)
        } else {
            (OutputFormat::parse(&env_fmt)?, true)
        }
    } else {
        (OutputFormat::parse(&profile.format).unwrap_or(OutputFormat::Table), false)
    };

    let timeout_secs = overrides.timeout_secs.unwrap_or(profile.timeout_secs).max(1);
    let env_no_color = std::env::var_os("NO_COLOR").is_some();
    let no_color = overrides.no_color || env_no_color || profile.no_color;

    Ok(RuntimeConfig {
        profile_name,
        bridge_url: bridge_url.trim_end_matches('/').to_string(),
        origin,
        format,
        format_explicit,
        timeout_secs,
        quiet: overrides.quiet,
        verbose: overrides.verbose,
        no_color,
        full: overrides.full,
    })
}

impl ProfileConfig {
    pub fn get_key(&self, key: &str) -> Result<String, String> {
        match key {
            "bridge_url" | "bridge-url" | "bridge" => Ok(self.bridge_url.clone()),
            "origin" => Ok(self.origin.clone()),
            "format" => Ok(self.format.clone()),
            "timeout_secs" | "timeout-secs" | "timeout" => Ok(self.timeout_secs.to_string()),
            "no_color" | "no-color" => Ok(self.no_color.to_string()),
            _ => Err(format!(
                "Unknown config key '{key}'. Valid keys: bridge_url, origin, format, timeout_secs, no_color"
            )),
        }
    }

    pub fn set_key(&mut self, key: &str, value: &str) -> Result<(), String> {
        match key {
            "bridge_url" | "bridge-url" | "bridge" => {
                let trimmed = value.trim().trim_end_matches('/');
                if !trimmed.starts_with("http://") && !trimmed.starts_with("https://") {
                    return Err("bridge_url must start with http:// or https://".to_string());
                }
                self.bridge_url = trimmed.to_string();
                Ok(())
            }
            "origin" => {
                let trimmed = value.trim();
                if !trimmed.starts_with("http://") && !trimmed.starts_with("https://") {
                    return Err("origin must start with http:// or https://".to_string());
                }
                self.origin = trimmed.to_string();
                Ok(())
            }
            "format" => {
                let parsed = OutputFormat::parse(value)?;
                self.format = parsed.as_str().to_string();
                Ok(())
            }
            "timeout_secs" | "timeout-secs" | "timeout" => {
                let secs: u64 = value
                    .trim()
                    .parse()
                    .map_err(|_| format!("Invalid timeout_secs '{value}': expected positive integer"))?;
                if secs == 0 {
                    return Err("timeout_secs must be >= 1".to_string());
                }
                self.timeout_secs = secs;
                Ok(())
            }
            "no_color" | "no-color" => {
                let b = match value.trim().to_ascii_lowercase().as_str() {
                    "true" | "1" | "yes" => true,
                    "false" | "0" | "no" => false,
                    _ => return Err(format!("Invalid boolean '{value}': expected true or false")),
                };
                self.no_color = b;
                Ok(())
            }
            _ => Err(format!(
                "Unknown config key '{key}'. Valid keys: bridge_url, origin, format, timeout_secs, no_color"
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_set_and_get_keys() {
        let mut p = ProfileConfig::default();
        p.set_key("bridge_url", "http://127.0.0.1:4444/").unwrap();
        assert_eq!(p.get_key("bridge_url").unwrap(), "http://127.0.0.1:4444");
        p.set_key("format", "json").unwrap();
        assert_eq!(p.get_key("format").unwrap(), "json");
        p.set_key("timeout_secs", "30").unwrap();
        assert_eq!(p.get_key("timeout_secs").unwrap(), "30");
        p.set_key("no_color", "true").unwrap();
        assert_eq!(p.get_key("no_color").unwrap(), "true");
        assert!(p.set_key("bridge_url", "ftp://bad").is_err());
        assert!(p.set_key("unknown", "x").is_err());
    }
}
