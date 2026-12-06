//! Request bodies for `POST /content` and the Labs TTS job. Pure functions, so they are tested
//! without the network.
//!
//! Shapes follow https://yoto.dev/reference/card-content-schema.md,
//! https://yoto.dev/myo/streaming-tracks.md and https://yoto.dev/myo/labs-tts.md.

use anyhow::{Result, bail};
use serde_json::{Value, json};

/// The icon in Yoto's own streaming-track example. Every chapter needs a `display.icon16x16`;
/// pass `--icon` to use another (`yoto:#<mediaId>` from an icon upload or the public icon list).
pub const DEFAULT_ICON: &str = "yoto:#ZuVmuvnoFiI4el6pBPvq0ofcgQ18HjrCmdPEE7GCnP8";

/// Labs TTS limit per track (https://yoto.dev/myo/labs-tts.md).
pub const TTS_MAX_CHARS: usize = 3000;

#[derive(Debug, Clone)]
pub struct Common {
    pub title: String,
    pub card_id: Option<String>,
    pub icon: String,
    pub description: Option<String>,
    pub resume_timeout: Option<u64>,
}

/// A chapter with one track. Each chapter is separately playable from Home Assistant as
/// `yoto://card/<cardId>/<chapterKey>`.
#[derive(Debug, Clone, PartialEq)]
pub struct TrackSpec {
    pub title: String,
    pub track_url: String,
    /// `stream`, `audio` or `elevenlabs`.
    pub kind: &'static str,
    pub format: Option<String>,
    pub duration: Option<f64>,
    pub file_size: Option<u64>,
    pub channels: Option<String>,
}

pub fn validate_card_id(id: &str) -> Result<()> {
    if id.len() != 5 || !id.chars().all(|c| c.is_ascii_alphanumeric()) {
        bail!("card ids are exactly 5 letters or digits, got {id:?}");
    }
    Ok(())
}

pub fn validate_title(t: &str) -> Result<()> {
    let n = t.chars().count();
    if n == 0 || n > 140 {
        bail!("titles must be 1 to 140 characters, got {n}");
    }
    Ok(())
}

fn key(i: usize) -> String {
    format!("{:02}", i + 1)
}

pub fn chapter(index: usize, t: &TrackSpec, icon: &str) -> Value {
    let display = json!({ "icon16x16": icon });
    let mut track = json!({
        "key": "01",
        "title": t.title,
        "trackUrl": t.track_url,
        "type": t.kind,
        "overlayLabel": (index + 1).to_string(),
        "display": display,
    });
    if let Some(f) = &t.format {
        track["format"] = json!(f);
    }
    if let Some(d) = t.duration {
        track["duration"] = json!(d);
    }
    if let Some(s) = t.file_size {
        track["fileSize"] = json!(s);
    }
    if let Some(c) = &t.channels {
        track["channels"] = json!(c);
    }
    let mut ch = json!({
        "key": key(index),
        "title": t.title,
        "overlayLabel": (index + 1).to_string(),
        "display": display,
        "tracks": [track],
    });
    if let Some(d) = t.duration {
        ch["duration"] = json!(d);
    }
    if let Some(s) = t.file_size {
        ch["fileSize"] = json!(s);
    }
    ch
}

/// Builds the `POST /content` body. `existing` holds chapters already on the card (for
/// `--append`); new chapters are numbered after them.
pub fn content_body(common: &Common, tracks: &[TrackSpec], existing: &[Value]) -> Result<Value> {
    validate_title(&common.title)?;
    if let Some(id) = &common.card_id {
        validate_card_id(id)?;
    }
    if tracks.is_empty() {
        bail!("nothing to add");
    }
    let mut chapters: Vec<Value> = existing.to_vec();
    for t in tracks {
        let i = chapters.len();
        chapters.push(chapter(i, t, &common.icon));
    }
    let mut config = json!({});
    if let Some(r) = common.resume_timeout {
        config["resumeTimeout"] = json!(r);
    }
    let mut body = json!({
        "title": common.title,
        "content": {
            "playbackType": "linear",
            "config": config,
            "chapters": chapters,
        },
        "metadata": {},
    });
    if let Some(d) = &common.description {
        body["metadata"]["description"] = json!(d);
    }
    if let Some(id) = &common.card_id {
        body["cardId"] = json!(id);
    }
    Ok(body)
}

pub fn stream_track(title: &str, url: &str, format: &str) -> Result<TrackSpec> {
    let parsed = url::Url::parse(url)?;
    if !matches!(parsed.scheme(), "http" | "https") {
        bail!("stream URLs must be http or https: {url}");
    }
    Ok(TrackSpec {
        title: title.to_string(),
        track_url: url.to_string(),
        kind: "stream",
        format: Some(format.to_string()),
        duration: None,
        file_size: None,
        channels: None,
    })
}

pub fn tts_track(title: &str, text: &str) -> Result<TrackSpec> {
    let n = text.chars().count();
    if n == 0 || n > TTS_MAX_CHARS {
        bail!("TTS text must be 1 to {TTS_MAX_CHARS} characters, got {n}");
    }
    Ok(TrackSpec {
        title: title.to_string(),
        // Labs TTS puts the text to speak in trackUrl.
        track_url: text.to_string(),
        kind: "elevenlabs",
        format: None,
        duration: None,
        file_size: None,
        channels: None,
    })
}

/// Builds the audio track for an uploaded file from the transcode result
/// (`transcode.transcodedSha256` and `transcode.transcodedInfo`).
pub fn uploaded_track(title: &str, transcode: &Value) -> Result<TrackSpec> {
    let Some(sha) = transcode["transcodedSha256"].as_str() else {
        bail!("transcode has no transcodedSha256 yet");
    };
    let info = &transcode["transcodedInfo"];
    Ok(TrackSpec {
        title: info["metadata"]["title"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or(title)
            .to_string(),
        track_url: format!("yoto:#{sha}"),
        kind: "audio",
        format: info["format"].as_str().map(String::from),
        duration: info["duration"].as_f64(),
        file_size: info["fileSize"].as_u64(),
        channels: match &info["channels"] {
            Value::String(s) => Some(s.clone()),
            Value::Number(n) if n.as_u64() == Some(1) => Some("mono".into()),
            Value::Number(_) => Some("stereo".into()),
            _ => None,
        },
    })
}

pub fn audio_mime(path: &std::path::Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .as_deref()
    {
        Some("mp3") => "audio/mpeg",
        Some("m4a") | Some("aac") => "audio/mp4",
        Some("ogg") | Some("opus") => "audio/ogg",
        Some("wav") => "audio/wav",
        Some("flac") => "audio/flac",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn common() -> Common {
        Common {
            title: "Dynamic".into(),
            card_id: None,
            icon: DEFAULT_ICON.into(),
            description: Some("yoto-stream".into()),
            resume_timeout: Some(60),
        }
    }

    #[test]
    fn stream_body_matches_documented_shape() {
        let tracks = vec![
            stream_track("LAN", "http://192.0.2.10:8790/yoto/test", "mp3").unwrap(),
            stream_track("Public", "https://yoto.example.com/yoto/test", "mp3").unwrap(),
        ];
        let body = content_body(&common(), &tracks, &[]).unwrap();
        assert_eq!(body["title"], "Dynamic");
        assert!(body.get("cardId").is_none());
        assert_eq!(body["content"]["config"]["resumeTimeout"], 60);
        let chapters = body["content"]["chapters"].as_array().unwrap();
        assert_eq!(chapters.len(), 2);
        assert_eq!(chapters[1]["key"], "02");
        assert_eq!(chapters[1]["display"]["icon16x16"], DEFAULT_ICON);
        let t = &chapters[0]["tracks"][0];
        assert_eq!(t["type"], "stream");
        assert_eq!(t["format"], "mp3");
        assert_eq!(t["key"], "01");
        assert_eq!(t["trackUrl"], "http://192.0.2.10:8790/yoto/test");
        assert!(t.get("duration").is_none());
    }

    #[test]
    fn update_and_append() {
        let mut c = common();
        c.card_id = Some("ab12C".into());
        let existing = vec![json!({"key": "01", "title": "old"})];
        let tracks = vec![stream_track("New", "https://x.example/a", "mp3").unwrap()];
        let body = content_body(&c, &tracks, &existing).unwrap();
        assert_eq!(body["cardId"], "ab12C");
        assert_eq!(body["content"]["chapters"][0]["title"], "old");
        assert_eq!(body["content"]["chapters"][1]["key"], "02");
    }

    #[test]
    fn validation() {
        assert!(validate_card_id("abc12").is_ok());
        assert!(validate_card_id("abc1").is_err());
        assert!(validate_card_id("ab-12").is_err());
        assert!(validate_title("").is_err());
        assert!(validate_title(&"x".repeat(141)).is_err());
        assert!(stream_track("x", "ftp://h/a.mp3", "mp3").is_err());
        assert!(stream_track("x", "not a url", "mp3").is_err());
        assert!(tts_track("x", &"a".repeat(3001)).is_err());
        assert!(content_body(&common(), &[], &[]).is_err());
    }

    #[test]
    fn tts_body() {
        let t = tts_track("Hello", "Hello there!").unwrap();
        let body = content_body(&common(), &[t], &[]).unwrap();
        let track = &body["content"]["chapters"][0]["tracks"][0];
        assert_eq!(track["type"], "elevenlabs");
        assert_eq!(track["trackUrl"], "Hello there!");
    }

    #[test]
    fn uploaded_track_from_transcode() {
        let tr = json!({
            "transcodedSha256": "abc",
            "transcodedInfo": {"duration": 12.5, "fileSize": 2048, "channels": 2, "format": "opus",
                               "metadata": {"title": ""}}
        });
        let t = uploaded_track("song", &tr).unwrap();
        assert_eq!(t.track_url, "yoto:#abc");
        assert_eq!(t.kind, "audio");
        assert_eq!(t.title, "song");
        assert_eq!(t.channels.as_deref(), Some("stereo"));
        assert_eq!(t.duration, Some(12.5));
        assert!(uploaded_track("x", &json!({})).is_err());
    }
}
