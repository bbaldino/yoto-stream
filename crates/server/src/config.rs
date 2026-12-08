//! Server configuration: a TOML file plus a few environment overrides.
//!
//! Secrets (the Home Assistant token, TTS API keys) are never stored in the config file itself.
//! Each one names an environment variable and/or a file to read at startup.

use std::{
    net::SocketAddr,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail};
use serde::Deserialize;

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default = "default_listen")]
    pub listen: SocketAddr,
    /// A request that starts a playback (no Range, or a range from byte 0) generates a fresh clip
    /// once the cached one for the same path and query is this many seconds old. Requests for
    /// later byte ranges always reuse the cached clip, so one playback never sees mixed audio.
    #[serde(default = "default_regen_after_secs")]
    pub regen_after_secs: u64,
    /// Cached clips not requested for this many seconds are dropped.
    #[serde(default = "default_keep_secs")]
    pub keep_secs: u64,
    /// How many recent requests `GET /debug/requests` keeps.
    #[serde(default = "default_request_log_len")]
    pub request_log_len: usize,
    pub tts: TtsConfig,
    #[serde(default)]
    pub home_assistant: Option<HaConfig>,
    #[serde(default)]
    pub content: ContentConfig,
}

fn default_listen() -> SocketAddr {
    "0.0.0.0:8790".parse().unwrap()
}
fn default_regen_after_secs() -> u64 {
    30
}
fn default_keep_secs() -> u64 {
    3600
}
fn default_request_log_len() -> usize {
    200
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "engine", rename_all = "lowercase", deny_unknown_fields)]
pub enum TtsConfig {
    /// Local Piper (`piper` CLI) piped through ffmpeg into MP3. Free, offline, no key.
    Piper {
        #[serde(default = "default_piper_bin")]
        binary: String,
        /// Path to the `.onnx` voice. Its `.onnx.json` must sit next to it.
        model: PathBuf,
        #[serde(default = "default_ffmpeg_bin")]
        ffmpeg: String,
        /// Speaking rate: >1 is slower (Piper's `--length-scale`).
        #[serde(default)]
        length_scale: Option<f32>,
    },
    /// Fish Audio (`POST https://api.fish.audio/v1/tts`), which returns MP3 directly.
    Fish {
        #[serde(default)]
        api_key: Secret,
        /// The voice model id. Empty uses Fish's default voice.
        #[serde(default)]
        reference_id: Option<String>,
        /// Sent as the `model` header, e.g. `s1`. Unset uses Fish's default.
        #[serde(default)]
        model: Option<String>,
        #[serde(default = "default_fish_url")]
        url: String,
    },
    /// Any OpenAI-compatible `/audio/speech` endpoint, e.g. OpenRouter, OpenAI or a local
    /// Kokoro-FastAPI. WAV is requested and re-encoded with ffmpeg, so every endpoint ends up as
    /// the same constant-bitrate MP3.
    Openai {
        /// Leave unset for a local server that needs no key.
        #[serde(default)]
        api_key: Secret,
        #[serde(default = "default_openai_base")]
        base_url: String,
        model: String,
        voice: String,
        #[serde(default = "default_ffmpeg_bin")]
        ffmpeg: String,
    },
}

fn default_piper_bin() -> String {
    "piper".into()
}
fn default_ffmpeg_bin() -> String {
    "ffmpeg".into()
}
fn default_fish_url() -> String {
    "https://api.fish.audio/v1/tts".into()
}
fn default_openai_base() -> String {
    "https://openrouter.ai/api/v1".into()
}

/// Where to find a secret: an environment variable is checked first, then a file.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Secret {
    #[serde(default)]
    pub env: Option<String>,
    #[serde(default)]
    pub file: Option<PathBuf>,
}

impl Secret {
    pub fn is_set(&self) -> bool {
        self.env.is_some() || self.file.is_some()
    }

    pub fn resolve(&self, what: &str) -> Result<String> {
        if let Some(name) = &self.env
            && let Ok(v) = std::env::var(name)
            && !v.trim().is_empty()
        {
            return Ok(v.trim().to_string());
        }
        if let Some(path) = &self.file {
            let path = expand_home(path);
            let v = std::fs::read_to_string(&path)
                .with_context(|| format!("reading {what} from {}", path.display()))?;
            let v = v.trim();
            if v.is_empty() {
                bail!("{what} file {} is empty", path.display());
            }
            return Ok(v.to_string());
        }
        bail!("no {what} configured: set its `env` or `file`")
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HaConfig {
    /// Base URL, e.g. `http://homeassistant.local:8123`.
    pub url: String,
    /// A long-lived access token (HA profile page, Security tab).
    pub token: Secret,
    /// A `weather.*` entity that supports `weather.get_forecasts`.
    #[serde(default)]
    pub weather_entity: Option<String>,
    /// `calendar.*` entities read for the morning briefing and bedtime ("tomorrow").
    #[serde(default)]
    pub calendars: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContentConfig {
    /// Who the briefing greets, e.g. "kids". Empty greets nobody by name.
    #[serde(default)]
    pub listener: String,
    /// A directory of `.txt` stories for `/yoto/story`. One story per file; the first line is the
    /// title. Unset (or empty) uses the built-in stories.
    #[serde(default)]
    pub stories_dir: Option<PathBuf>,
    /// The longest text `/yoto/announce` accepts, in characters.
    #[serde(default = "default_announce_max")]
    pub announce_max_chars: usize,
    /// When set, `POST /yoto/announce` requires `Authorization: Bearer <token>`. Set it before
    /// the service is reachable from outside the LAN.
    #[serde(default)]
    pub announce_token: Option<Secret>,
}

impl Default for ContentConfig {
    fn default() -> Self {
        Self {
            listener: String::new(),
            stories_dir: None,
            announce_max_chars: default_announce_max(),
            announce_token: None,
        }
    }
}

fn default_announce_max() -> usize {
    600
}

impl Config {
    pub fn parse(text: &str) -> Result<Self> {
        Ok(toml::from_str(text)?)
    }

    /// Loads `$YOTO_STREAM_CONFIG` (default `config.toml`) and applies `YOTO_STREAM_LISTEN`.
    pub fn load() -> Result<Self> {
        let path = std::env::var("YOTO_STREAM_CONFIG").unwrap_or_else(|_| "config.toml".into());
        let text = std::fs::read_to_string(&path).with_context(|| format!("reading {path}"))?;
        let mut cfg = Self::parse(&text).with_context(|| format!("parsing {path}"))?;
        if let Ok(listen) = std::env::var("YOTO_STREAM_LISTEN") {
            cfg.listen = listen.parse().context("YOTO_STREAM_LISTEN")?;
        }
        Ok(cfg)
    }
}

pub fn expand_home(path: &Path) -> PathBuf {
    if let Ok(rest) = path.strip_prefix("~")
        && let Some(home) = std::env::var_os("HOME")
    {
        return PathBuf::from(home).join(rest);
    }
    path.to_path_buf()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_example_config() {
        let cfg = Config::parse(include_str!("../../../config.example.toml")).unwrap();
        assert!(matches!(cfg.tts, TtsConfig::Piper { .. }));
        let ha = cfg.home_assistant.unwrap();
        assert_eq!(ha.weather_entity.as_deref(), Some("weather.forecast_home"));
    }

    #[test]
    fn parses_minimal_fish_config() {
        let cfg = Config::parse(
            r#"
            [tts]
            engine = "fish"
            api_key = { env = "FISH_API_KEY", file = "~/.config/fish-audio/api_key" }
            "#,
        )
        .unwrap();
        assert_eq!(cfg.listen.port(), 8790);
        assert!(cfg.home_assistant.is_none());
        let TtsConfig::Fish { api_key, url, .. } = cfg.tts else {
            panic!()
        };
        assert_eq!(api_key.env.as_deref(), Some("FISH_API_KEY"));
        assert!(url.starts_with("https://api.fish.audio"));
    }

    #[test]
    fn secret_prefers_env_then_file() {
        let dir = std::env::temp_dir().join(format!("yoto-stream-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("secret");
        std::fs::write(&file, "from-file\n").unwrap();
        let s = Secret {
            env: Some("YOTO_STREAM_TEST_UNSET_VAR".into()),
            file: Some(file),
        };
        assert_eq!(s.resolve("test").unwrap(), "from-file");
        let none = Secret::default();
        assert!(none.resolve("test").is_err());
    }
}
