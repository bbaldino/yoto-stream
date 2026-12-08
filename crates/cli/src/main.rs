//! `yoto`: a small CLI for the Yoto developer API (https://yoto.dev).
//!
//! UNTESTED against the live API: it was written from the documentation before a developer app
//! existed. `--dry-run` prints every request instead of sending it and needs no sign-in.

mod auth;
mod playlist;

use std::{path::PathBuf, time::Duration};

use anyhow::{Context, Result, bail};
use clap::{Args, Parser, Subcommand};
use playlist::{Common, TrackSpec};
use reqwest::Method;
use serde_json::Value;
use sha2::{Digest, Sha256};

const API: &str = "https://api.yotoplay.com";
const LABS_API: &str = "https://labs.api.yotoplay.com";

#[derive(Parser)]
#[command(
    name = "yoto",
    about = "Yoto developer API tool: playlists with streaming, uploaded and TTS tracks"
)]
struct Cli {
    /// Print the requests (method, URL, JSON body) instead of sending them. No sign-in needed.
    #[arg(long, global = true)]
    dry_run: bool,
    /// OAuth client id of your yoto.dev app. Else read from ~/.config/yoto/client_id.
    #[arg(long, env = "YOTO_CLIENT_ID", global = true)]
    client_id: Option<String>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Sign in, check or forget tokens.
    #[command(subcommand)]
    Auth(AuthCmd),
    /// List your MYO cards.
    List,
    /// Show one card's full content JSON.
    Get { card_id: String },
    /// Delete a card.
    Delete { card_id: String },
    /// Create or update a playlist of streaming tracks (one chapter per --url).
    Stream(StreamArgs),
    /// Upload local audio files and create or update a playlist with them.
    Upload(UploadArgs),
    /// Create or update a playlist spoken by Yoto's Labs TTS (ElevenLabs).
    Tts(TtsArgs),
    /// List your players (needs the family:devices:view scope).
    Devices,
}

#[derive(Subcommand)]
enum AuthCmd {
    /// Browser sign-in (Authorization Code + PKCE, loopback redirect).
    Login {
        /// Port for the redirect. Register http://127.0.0.1:<port>/callback on your app.
        #[arg(long, default_value_t = 8787)]
        port: u16,
        #[arg(long, default_value = auth::DEFAULT_SCOPES)]
        scope: String,
        /// Don't listen for the redirect; paste the URL the browser tried to open instead. For
        /// when the browser is on another machine.
        #[arg(long)]
        paste: bool,
    },
    /// Say whether you are signed in (never prints tokens).
    Status,
    /// Delete the saved tokens.
    Logout,
}

#[derive(Args)]
struct CommonArgs {
    /// Playlist title (1-140 characters).
    #[arg(long)]
    title: String,
    /// Update this existing card (5 characters) instead of creating a new one. Replaces its
    /// chapters unless --append is given.
    #[arg(long)]
    card_id: Option<String>,
    /// Keep the card's existing chapters and add the new ones after them (needs --card-id).
    #[arg(long, requires = "card_id")]
    append: bool,
    /// Chapter/track icon, `yoto:#<mediaId>`.
    #[arg(long, default_value = playlist::DEFAULT_ICON)]
    icon: String,
    #[arg(long)]
    description: Option<String>,
}

#[derive(Args)]
struct StreamArgs {
    #[command(flatten)]
    common: CommonArgs,
    /// Stream URL. Repeat for several chapters (e.g. a LAN URL and a public URL).
    #[arg(long = "url", required = true)]
    urls: Vec<String>,
    /// Chapter titles, in the same order as --url. Defaults to "Track N".
    #[arg(long = "track-title")]
    track_titles: Vec<String>,
    /// Track format, as in Yoto's streaming example.
    #[arg(long, default_value = "mp3")]
    format: String,
    /// Seconds after which the player forgets its position and restarts the card from the top.
    /// Short, because each playback of a generated URL is new audio.
    #[arg(long, default_value_t = 60)]
    resume_timeout: u64,
}

#[derive(Args)]
struct UploadArgs {
    #[command(flatten)]
    common: CommonArgs,
    /// Audio files, one chapter each.
    #[arg(required = true)]
    files: Vec<PathBuf>,
    /// Ask Yoto to loudness-normalise while transcoding.
    #[arg(long)]
    loudnorm: bool,
}

#[derive(Args)]
struct TtsArgs {
    #[command(flatten)]
    common: CommonArgs,
    /// Text to speak, up to 3000 characters. Repeat for several chapters.
    #[arg(long = "text", required = true)]
    texts: Vec<String>,
    #[arg(long = "track-title")]
    track_titles: Vec<String>,
    /// ElevenLabs voice id (Yoto's example uses JBFqnCBsd6RMkjVDRZzb).
    #[arg(long, default_value = "JBFqnCBsd6RMkjVDRZzb")]
    voice_id: String,
    /// Wait for the TTS job to finish and print the card id.
    #[arg(long)]
    wait: bool,
}

struct Api {
    http: reqwest::Client,
    dry_run: bool,
    client_id: Option<String>,
}

impl Api {
    async fn token(&self) -> Result<String> {
        let cid = auth::client_id(self.client_id.clone())?;
        auth::access_token(&self.http, &cid).await
    }

    /// Sends a JSON request. In dry-run mode prints it and returns `Value::Null`.
    async fn call(&self, method: Method, url: &str, body: Option<&Value>) -> Result<Value> {
        if self.dry_run {
            println!("{method} {url}");
            if let Some(b) = body {
                println!("{}", serde_json::to_string_pretty(b)?);
            }
            println!();
            return Ok(Value::Null);
        }
        let mut req = self
            .http
            .request(method.clone(), url)
            .bearer_auth(self.token().await?);
        if let Some(b) = body {
            req = req.json(b);
        }
        let resp = req
            .send()
            .await
            .with_context(|| format!("{method} {url}"))?;
        let status = resp.status();
        let text = resp.text().await?;
        if !status.is_success() {
            bail!(
                "{method} {url} returned {status}: {}",
                text.chars().take(500).collect::<String>()
            );
        }
        if text.trim().is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_str(&text).with_context(|| format!("{method} {url}: response is not JSON"))
    }
}

fn common(c: &CommonArgs, resume_timeout: Option<u64>) -> Common {
    Common {
        title: c.title.clone(),
        card_id: c.card_id.clone(),
        icon: c.icon.clone(),
        description: c.description.clone(),
        resume_timeout,
    }
}

/// The i-th --track-title; else the playlist title for a single track, or "Track N".
fn track_title(titles: &[String], i: usize, count: usize, playlist_title: &str) -> String {
    match titles.get(i) {
        Some(t) => t.clone(),
        None if count == 1 => playlist_title.to_string(),
        None => format!("Track {}", i + 1),
    }
}

/// Chapters already on the card, for --append.
async fn existing_chapters(api: &Api, c: &CommonArgs) -> Result<Vec<Value>> {
    if !c.append {
        return Ok(vec![]);
    }
    let id = c.card_id.as_deref().unwrap();
    playlist::validate_card_id(id)?;
    let v = api
        .call(Method::GET, &format!("{API}/content/{id}"), None)
        .await?;
    if api.dry_run {
        println!("(dry run: existing chapters of {id} would be kept before the new ones)\n");
    }
    Ok(v["card"]["content"]["chapters"]
        .as_array()
        .cloned()
        .unwrap_or_default())
}

async fn save_content(api: &Api, body: &Value) -> Result<()> {
    let v = api
        .call(Method::POST, &format!("{API}/content"), Some(body))
        .await?;
    if !api.dry_run {
        let card = &v["card"];
        println!(
            "card {} saved: {} ({} chapter(s))",
            card["cardId"].as_str().unwrap_or("?"),
            card["title"].as_str().unwrap_or("?"),
            card["content"]["chapters"]
                .as_array()
                .map_or(0, |c| c.len())
        );
        if let Some(id) = card["cardId"].as_str() {
            println!(
                "Home Assistant media_content_id: yoto://card/{id}/01  (chapter 02 is .../02, etc.)"
            );
        }
    }
    Ok(())
}

async fn upload_file(api: &Api, path: &PathBuf, loudnorm: bool) -> Result<TrackSpec> {
    let bytes = tokio::fs::read(path)
        .await
        .with_context(|| format!("reading {}", path.display()))?;
    let sha = Sha256::digest(&bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("audio");
    let title = path
        .file_stem()
        .and_then(|n| n.to_str())
        .unwrap_or("audio")
        .to_string();
    let mut u = url::Url::parse(&format!("{API}/media/transcode/audio/uploadUrl"))?;
    u.query_pairs_mut()
        .append_pair("sha256", &sha)
        .append_pair("filename", name);
    let v = api.call(Method::GET, u.as_str(), None).await?;
    if api.dry_run {
        println!(
            "PUT <upload.uploadUrl>   ({} bytes, Content-Type: {})\n\nGET {API}/media/upload/<upload.uploadId>/transcoded?loudnorm={loudnorm}   (poll until transcode.transcodedSha256)\n",
            bytes.len(),
            playlist::audio_mime(path)
        );
        return Ok(TrackSpec {
            title,
            track_url: "yoto:#<transcodedSha256>".into(),
            kind: "audio",
            format: Some("<from transcodedInfo>".into()),
            duration: None,
            file_size: None,
            channels: None,
        });
    }
    let upload_id = v["upload"]["uploadId"]
        .as_str()
        .context("no upload.uploadId")?
        .to_string();
    match v["upload"]["uploadUrl"].as_str() {
        Some(put_url) => {
            eprintln!("uploading {} ({} bytes)...", path.display(), bytes.len());
            let resp = api
                .http
                .put(put_url)
                .header("Content-Type", playlist::audio_mime(path))
                .body(bytes)
                .send()
                .await?;
            if !resp.status().is_success() {
                bail!("upload of {} failed: {}", path.display(), resp.status());
            }
        }
        None => eprintln!(
            "{} is already on Yoto's servers; skipping the upload",
            path.display()
        ),
    }
    let poll = format!("{API}/media/upload/{upload_id}/transcoded?loudnorm={loudnorm}");
    for _ in 0..180 {
        let v = api.call(Method::GET, &poll, None).await?;
        if v["transcode"]["transcodedSha256"].is_string() {
            return playlist::uploaded_track(&title, &v["transcode"]);
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    bail!(
        "transcoding {} did not finish within 3 minutes",
        path.display()
    )
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    let api = Api {
        http: reqwest::Client::builder()
            .timeout(Duration::from_secs(300))
            .build()?,
        dry_run: cli.dry_run,
        client_id: cli.client_id.clone(),
    };
    match cli.cmd {
        Cmd::Auth(AuthCmd::Login { port, scope, paste }) => {
            let cid = auth::client_id(cli.client_id)?;
            if cli.dry_run {
                let u = auth::authorize_url(
                    &cid,
                    &format!("http://127.0.0.1:{port}/callback"),
                    &scope,
                    "<pkce-challenge>",
                    "<state>",
                );
                println!(
                    "GET {u}\n\nPOST {}/oauth/token  (form: grant_type=authorization_code, client_id, code_verifier, code, redirect_uri)",
                    auth::AUTH_BASE
                );
                return Ok(());
            }
            auth::login(&api.http, &cid, port, &scope, paste).await?;
        }
        Cmd::Auth(AuthCmd::Status) => println!("{}", auth::status()?),
        Cmd::Auth(AuthCmd::Logout) => {
            println!(
                "{}",
                if auth::delete_tokens()? {
                    "tokens deleted"
                } else {
                    "no tokens saved"
                }
            )
        }
        Cmd::List => {
            let v = api
                .call(Method::GET, &format!("{API}/content/mine"), None)
                .await?;
            for c in v["cards"].as_array().into_iter().flatten() {
                println!(
                    "{}  {}",
                    c["cardId"].as_str().unwrap_or("?"),
                    c["title"].as_str().unwrap_or("")
                );
            }
        }
        Cmd::Get { card_id } => {
            playlist::validate_card_id(&card_id)?;
            let v = api
                .call(Method::GET, &format!("{API}/content/{card_id}"), None)
                .await?;
            if !api.dry_run {
                println!("{}", serde_json::to_string_pretty(&v)?);
            }
        }
        Cmd::Delete { card_id } => {
            playlist::validate_card_id(&card_id)?;
            api.call(Method::DELETE, &format!("{API}/content/{card_id}"), None)
                .await?;
            if !api.dry_run {
                println!("deleted {card_id}");
            }
        }
        Cmd::Stream(a) => {
            let n = a.urls.len();
            let tracks = a
                .urls
                .iter()
                .enumerate()
                .map(|(i, u)| {
                    playlist::stream_track(
                        &track_title(&a.track_titles, i, n, &a.common.title),
                        u,
                        &a.format,
                    )
                })
                .collect::<Result<Vec<_>>>()?;
            let existing = existing_chapters(&api, &a.common).await?;
            let body = playlist::content_body(
                &common(&a.common, Some(a.resume_timeout)),
                &tracks,
                &existing,
            )?;
            save_content(&api, &body).await?;
        }
        Cmd::Upload(a) => {
            let c = common(&a.common, None);
            playlist::validate_title(&c.title)?;
            let mut tracks = Vec::new();
            for f in &a.files {
                tracks.push(upload_file(&api, f, a.loudnorm).await?);
            }
            let existing = existing_chapters(&api, &a.common).await?;
            save_content(&api, &playlist::content_body(&c, &tracks, &existing)?).await?;
        }
        Cmd::Tts(a) => {
            let n = a.texts.len();
            let tracks = a
                .texts
                .iter()
                .enumerate()
                .map(|(i, t)| {
                    playlist::tts_track(&track_title(&a.track_titles, i, n, &a.common.title), t)
                })
                .collect::<Result<Vec<_>>>()?;
            if a.common.append {
                bail!("--append is not supported for TTS playlists");
            }
            let body = playlist::content_body(&common(&a.common, None), &tracks, &[])?;
            let mut u = url::Url::parse(&format!("{LABS_API}/content/job"))?;
            u.query_pairs_mut().append_pair("voiceId", &a.voice_id);
            let v = api.call(Method::POST, u.as_str(), Some(&body)).await?;
            if api.dry_run {
                if a.wait {
                    println!(
                        "GET {LABS_API}/content/job/<job.jobId>   (poll until status is completed or failed)"
                    );
                }
                return Ok(());
            }
            let job_id = v["job"]["jobId"]
                .as_str()
                .context("no job.jobId in the response")?
                .to_string();
            println!(
                "TTS job {job_id}: {}",
                v["job"]["status"].as_str().unwrap_or("?")
            );
            if a.wait {
                // The job-status endpoint is from Yoto's older Labs docs; the current page only
                // says the job can be checked with its jobId.
                for _ in 0..120 {
                    tokio::time::sleep(Duration::from_secs(3)).await;
                    let v = api
                        .call(
                            Method::GET,
                            &format!("{LABS_API}/content/job/{job_id}"),
                            None,
                        )
                        .await?;
                    match v["job"]["status"].as_str() {
                        Some("completed") => {
                            let id = v["job"]["result"]["cardId"].as_str().unwrap_or("?");
                            println!("done: card {id}  (Home Assistant: yoto://card/{id})");
                            return Ok(());
                        }
                        Some("failed") => bail!("TTS job failed: {}", v["job"]["error"]),
                        s => eprintln!("  {}", s.unwrap_or("?")),
                    }
                }
                bail!("TTS job still running after 6 minutes; check your library later");
            }
        }
        Cmd::Devices => {
            let v = api
                .call(Method::GET, &format!("{API}/device-v2/devices/mine"), None)
                .await?;
            for d in v["devices"].as_array().into_iter().flatten() {
                println!(
                    "{}  {}  type={} family={} online={}",
                    d["deviceId"].as_str().unwrap_or("?"),
                    d["name"].as_str().unwrap_or(""),
                    d["deviceType"].as_str().unwrap_or("?"),
                    d["deviceFamily"].as_str().unwrap_or("?"),
                    d["online"]
                );
            }
        }
    }
    Ok(())
}
