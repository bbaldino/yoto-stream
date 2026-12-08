//! Pluggable text-to-speech. Every engine returns a complete MP3 file.

use std::{path::PathBuf, process::Stdio, time::Duration};

use anyhow::{Context, Result, bail};
use bytes::Bytes;
use serde_json::json;
use tokio::{io::AsyncWriteExt, process::Command};

use crate::config::{TtsConfig, expand_home};

pub enum TtsEngine {
    Piper(PiperTts),
    Fish(FishTts),
    OpenAi(OpenAiTts),
    /// Returns fixed bytes. For tests only.
    #[cfg(test)]
    Fake(Bytes),
}

impl TtsEngine {
    /// Builds the engine, reading any API key now so a missing key fails at startup.
    pub fn from_config(cfg: &TtsConfig) -> Result<Self> {
        let http = || {
            reqwest::Client::builder()
                .timeout(Duration::from_secs(120))
                .build()
                .expect("http client")
        };
        Ok(match cfg {
            TtsConfig::Piper {
                binary,
                model,
                ffmpeg,
                length_scale,
            } => {
                let model = expand_home(model);
                let sample_rate = piper_sample_rate(&model)?;
                Self::Piper(PiperTts {
                    binary: binary.clone(),
                    model,
                    ffmpeg: ffmpeg.clone(),
                    sample_rate,
                    length_scale: *length_scale,
                })
            }
            TtsConfig::Fish {
                api_key,
                reference_id,
                model,
                url,
            } => Self::Fish(FishTts {
                http: http(),
                url: url.clone(),
                api_key: api_key.resolve("Fish Audio API key")?,
                reference_id: reference_id.clone().filter(|s| !s.is_empty()),
                model: model.clone().filter(|s| !s.is_empty()),
            }),
            TtsConfig::Openai {
                api_key,
                base_url,
                model,
                voice,
                ffmpeg,
            } => Self::OpenAi(OpenAiTts {
                http: http(),
                url: format!("{}/audio/speech", base_url.trim_end_matches('/')),
                api_key: if api_key.is_set() {
                    Some(api_key.resolve("TTS API key")?)
                } else {
                    None
                },
                model: model.clone(),
                voice: voice.clone(),
                ffmpeg: ffmpeg.clone(),
            }),
        })
    }

    pub fn name(&self) -> &'static str {
        match self {
            Self::Piper(_) => "piper",
            Self::Fish(_) => "fish",
            Self::OpenAi(_) => "openai",
            #[cfg(test)]
            Self::Fake(_) => "fake",
        }
    }

    /// Speaks `text` and returns MP3 bytes.
    pub async fn synthesize(&self, text: &str) -> Result<Bytes> {
        let mp3 = match self {
            Self::Piper(p) => p.synthesize(text).await?,
            Self::Fish(f) => f.synthesize(text).await?,
            Self::OpenAi(o) => o.synthesize(text).await?,
            #[cfg(test)]
            Self::Fake(b) => b.clone(),
        };
        if !looks_like_mp3(&mp3) {
            bail!(
                "{} returned {} bytes that are not MP3",
                self.name(),
                mp3.len()
            );
        }
        Ok(mp3)
    }
}

/// True for an ID3 tag or an MPEG audio frame sync at the start.
pub fn looks_like_mp3(b: &[u8]) -> bool {
    b.starts_with(b"ID3") || (b.len() >= 2 && b[0] == 0xFF && (b[1] & 0xE0) == 0xE0)
}

pub struct PiperTts {
    binary: String,
    model: PathBuf,
    ffmpeg: String,
    sample_rate: u32,
    length_scale: Option<f32>,
}

/// Piper writes raw 16-bit mono PCM at the rate in the voice's `.onnx.json`.
fn piper_sample_rate(model: &std::path::Path) -> Result<u32> {
    let json_path = PathBuf::from(format!("{}.json", model.display()));
    let text = std::fs::read_to_string(&json_path)
        .with_context(|| format!("reading Piper voice config {}", json_path.display()))?;
    let v: serde_json::Value = serde_json::from_str(&text)?;
    v["audio"]["sample_rate"]
        .as_u64()
        .map(|r| r as u32)
        .context("voice config has no audio.sample_rate")
}

impl PiperTts {
    async fn synthesize(&self, text: &str) -> Result<Bytes> {
        let mut piper = Command::new(&self.binary);
        piper.arg("-m").arg(&self.model).arg("--output-raw");
        if let Some(ls) = self.length_scale {
            piper.arg("--length-scale").arg(ls.to_string());
        }
        let pcm = run_piped(piper, text.as_bytes().to_vec())
            .await
            .context("piper")?;
        let mut ffmpeg = Command::new(&self.ffmpeg);
        ffmpeg.args(ffmpeg_mp3_args(self.sample_rate));
        let mp3 = run_piped(ffmpeg, pcm).await.context("ffmpeg")?;
        Ok(Bytes::from(mp3))
    }
}

/// Raw PCM in, constant-bitrate MP3 out. CBR keeps byte offsets proportional to time, which
/// matters because players seek and resume with Range requests. `-write_xing 0` because a pipe
/// can't be rewound to fill in the Xing header, and an unfilled one confuses duration estimates.
pub fn ffmpeg_mp3_args(input_rate: u32) -> Vec<String> {
    let rate = input_rate.to_string();
    mp3_encode_args(&["-f", "s16le", "-ar", &rate, "-ac", "1"])
}

/// Any self-describing audio (e.g. WAV) in, the same MP3 as [`ffmpeg_mp3_args`] out.
pub fn ffmpeg_file_to_mp3_args() -> Vec<String> {
    mp3_encode_args(&[])
}

fn mp3_encode_args(input_format: &[&str]) -> Vec<String> {
    ["-hide_banner", "-loglevel", "error"]
        .iter()
        .chain(input_format)
        .chain(&[
            "-i",
            "pipe:0",
            "-ar",
            "44100",
            "-ac",
            "1",
            "-codec:a",
            "libmp3lame",
            "-b:a",
            "128k",
            "-write_xing",
            "0",
            "-id3v2_version",
            "0",
            "-f",
            "mp3",
            "pipe:1",
        ])
        .map(|s| s.to_string())
        .collect()
}

/// Runs a command with `input` on stdin and returns stdout. Writes and reads concurrently, so a
/// large output can't deadlock against an unread pipe.
async fn run_piped(mut cmd: Command, input: Vec<u8>) -> Result<Vec<u8>> {
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .context("spawning")?;
    let mut stdin = child.stdin.take().unwrap();
    let writer = tokio::spawn(async move {
        let _ = stdin.write_all(&input).await;
        // Dropping stdin closes it, which tells the process the input is complete.
    });
    let out = child.wait_with_output().await?;
    let _ = writer.await;
    if !out.status.success() {
        bail!(
            "exited with {}: {}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    if out.stdout.is_empty() {
        bail!("produced no output");
    }
    Ok(out.stdout)
}

pub struct FishTts {
    http: reqwest::Client,
    url: String,
    api_key: String,
    reference_id: Option<String>,
    model: Option<String>,
}

impl FishTts {
    async fn synthesize(&self, text: &str) -> Result<Bytes> {
        let mut body = json!({ "text": text, "format": "mp3", "mp3_bitrate": 128 });
        if let Some(id) = &self.reference_id {
            body["reference_id"] = json!(id);
        }
        let mut req = self
            .http
            .post(&self.url)
            .bearer_auth(&self.api_key)
            .json(&body);
        if let Some(model) = &self.model {
            req = req.header("model", model);
        }
        read_audio(
            req.send().await.context("Fish Audio request")?,
            "Fish Audio",
        )
        .await
    }
}

pub struct OpenAiTts {
    http: reqwest::Client,
    url: String,
    api_key: Option<String>,
    model: String,
    voice: String,
    ffmpeg: String,
}

impl OpenAiTts {
    /// Asks for WAV, which every OpenAI-compatible server offers (some, like omnivoice, offer
    /// only WAV/PCM), then encodes the MP3 locally.
    async fn synthesize(&self, text: &str) -> Result<Bytes> {
        let body = json!({
            "model": self.model,
            "input": text,
            "voice": self.voice,
            "response_format": "wav",
        });
        let mut req = self.http.post(&self.url).json(&body);
        if let Some(key) = &self.api_key {
            req = req.bearer_auth(key);
        }
        let wav = read_audio(req.send().await.context("TTS request")?, "TTS endpoint").await?;
        let mut ffmpeg = Command::new(&self.ffmpeg);
        ffmpeg.args(ffmpeg_file_to_mp3_args());
        let mp3 = run_piped(ffmpeg, wav.to_vec()).await.context("ffmpeg")?;
        Ok(Bytes::from(mp3))
    }
}

async fn read_audio(resp: reqwest::Response, who: &str) -> Result<Bytes> {
    let status = resp.status();
    if !status.is_success() {
        let body = resp.text().await.unwrap_or_default();
        // The error body is the provider's message; it never contains our key.
        bail!(
            "{who} returned {status}: {}",
            body.chars().take(300).collect::<String>()
        );
    }
    Ok(resp.bytes().await?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_mp3() {
        assert!(looks_like_mp3(b"ID3\x04\0\0"));
        assert!(looks_like_mp3(&[0xFF, 0xFB, 0x90, 0x00]));
        assert!(!looks_like_mp3(b"RIFF....WAVE"));
        assert!(!looks_like_mp3(b"{\"error\":1}"));
        assert!(!looks_like_mp3(b""));
    }

    #[test]
    fn ffmpeg_file_args_let_ffmpeg_detect_the_input() {
        let args = ffmpeg_file_to_mp3_args().join(" ");
        assert!(args.starts_with("-hide_banner -loglevel error -i pipe:0"));
        assert!(args.contains("-b:a 128k"));
    }

    #[test]
    fn ffmpeg_args_are_cbr_mono_mp3() {
        let args = ffmpeg_mp3_args(22050).join(" ");
        assert!(args.contains("-ar 22050 -ac 1 -i pipe:0"));
        assert!(args.contains("-b:a 128k"));
        assert!(args.ends_with("-f mp3 pipe:1"));
    }
}
