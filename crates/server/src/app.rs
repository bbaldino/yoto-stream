//! HTTP routes, the access log, and the glue between content, TTS and the clip cache.

use std::{
    collections::{HashMap, VecDeque},
    net::SocketAddr,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use anyhow::Result;
use axum::{
    Json, Router,
    body::Body,
    extract::{ConnectInfo, Query, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::get,
};
use bytes::Bytes;
use chrono::{Duration as ChronoDuration, Local, NaiveTime};
use serde::Serialize;

use crate::{
    clip::{ClipCache, RangeReq, parse_range, starts_playback},
    config::{Config, HaConfig},
    content::{self, CalEvent, Story},
    ha::HaClient,
    tts::TtsEngine,
};

pub struct AppState {
    pub tts: TtsEngine,
    pub ha: Option<(HaClient, HaConfig)>,
    pub listener: String,
    pub stories: Vec<Story>,
    pub announce_max_chars: usize,
    /// The announcement set by `POST /yoto/announce`, with a version that bumps on every change.
    pub announcement: Mutex<Option<(u64, String)>>,
    /// When set, `POST /yoto/announce` needs `Authorization: Bearer <token>`.
    pub announce_token: Option<String>,
    pub clips: ClipCache,
    pub requests: Mutex<VecDeque<RequestRecord>>,
    pub request_log_len: usize,
}

impl AppState {
    pub fn from_config(cfg: &Config) -> Result<Self> {
        let tts = TtsEngine::from_config(&cfg.tts)?;
        let ha = match &cfg.home_assistant {
            Some(h) => {
                let token = h.token.resolve("Home Assistant token")?;
                Some((HaClient::new(&h.url, token), h.clone()))
            }
            None => None,
        };
        let stories = match &cfg.content.stories_dir {
            Some(dir) => {
                let s = content::load_stories(&crate::config::expand_home(dir))?;
                if s.is_empty() {
                    content::builtin_stories()
                } else {
                    s
                }
            }
            None => content::builtin_stories(),
        };
        Ok(Self {
            tts,
            ha,
            listener: cfg.content.listener.clone(),
            stories,
            announce_max_chars: cfg.content.announce_max_chars,
            announcement: Mutex::new(None),
            announce_token: match &cfg.content.announce_token {
                Some(s) => Some(s.resolve("announce token")?),
                None => None,
            },
            clips: ClipCache::new(
                Duration::from_secs(cfg.regen_after_secs),
                Duration::from_secs(cfg.keep_secs),
            ),
            requests: Mutex::new(VecDeque::new()),
            request_log_len: cfg.request_log_len,
        })
    }
}

type Shared = Arc<AppState>;

pub fn router(state: Shared) -> Router {
    Router::new()
        .route("/healthz", get(|| async { "ok" }))
        .route("/debug/requests", get(recent_requests))
        .route("/yoto/test", get(clip_handler))
        .route("/yoto/morning", get(clip_handler))
        .route("/yoto/announce", get(clip_handler).post(set_announcement))
        .route("/yoto/bedtime", get(clip_handler))
        .route("/yoto/story", get(clip_handler))
        // axum answers HEAD on GET routes with the same headers and no body.
        .layer(middleware::from_fn_with_state(state.clone(), access_log))
        .with_state(state)
}

/// One line per request in the log, plus a copy in memory for `GET /debug/requests`. The point
/// is to see *who* fetches the audio: a Yoto player's LAN address, or a cloud address.
#[derive(Debug, Clone, Serialize)]
pub struct RequestRecord {
    pub at: String,
    pub peer: String,
    pub forwarded_for: Option<String>,
    pub method: String,
    pub uri: String,
    pub range: Option<String>,
    pub user_agent: Option<String>,
    pub status: u16,
    pub bytes: Option<u64>,
    pub ms: u128,
}

fn header_str(h: &HeaderMap, name: &str) -> Option<String> {
    h.get(name).and_then(|v| v.to_str().ok()).map(String::from)
}

async fn access_log(
    State(state): State<Shared>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    req: Request,
    next: Next,
) -> Response {
    let start = Instant::now();
    let h = req.headers();
    // Behind a proxy the peer is the proxy, so keep every client-address header there is.
    let forwarded_for = ["cf-connecting-ip", "x-forwarded-for", "x-real-ip"]
        .iter()
        .filter_map(|n| header_str(h, n).map(|v| format!("{n}={v}")))
        .reduce(|a, b| format!("{a}; {b}"));
    let mut rec = RequestRecord {
        at: Local::now().to_rfc3339(),
        peer: peer.to_string(),
        forwarded_for,
        method: req.method().to_string(),
        uri: req.uri().to_string(),
        range: header_str(h, "range"),
        user_agent: header_str(h, "user-agent"),
        status: 0,
        bytes: None,
        ms: 0,
    };
    let resp = next.run(req).await;
    rec.status = resp.status().as_u16();
    rec.bytes = axum::body::HttpBody::size_hint(resp.body()).exact();
    rec.ms = start.elapsed().as_millis();
    if rec.uri != "/healthz" {
        tracing::info!(
            peer = %rec.peer,
            fwd = rec.forwarded_for.as_deref().unwrap_or("-"),
            method = %rec.method,
            uri = %rec.uri,
            range = rec.range.as_deref().unwrap_or("-"),
            ua = rec.user_agent.as_deref().unwrap_or("-"),
            status = rec.status,
            bytes = rec.bytes.unwrap_or(0),
            ms = rec.ms as u64,
            "request"
        );
        let mut log = state.requests.lock().unwrap();
        log.push_back(rec);
        while log.len() > state.request_log_len {
            log.pop_front();
        }
    }
    resp
}

async fn recent_requests(State(state): State<Shared>) -> Json<Vec<RequestRecord>> {
    Json(state.requests.lock().unwrap().iter().cloned().collect())
}

#[derive(serde::Deserialize)]
struct AnnounceBody {
    text: String,
}

/// Sets the text that `GET /yoto/announce` (with no `?text=`) speaks. Home Assistant calls this
/// with a `rest_command`, then plays the card whose stream URL is `/yoto/announce`.
async fn set_announcement(
    State(state): State<Shared>,
    headers: HeaderMap,
    Json(body): Json<AnnounceBody>,
) -> Response {
    if let Some(token) = &state.announce_token {
        let sent = headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "));
        if sent != Some(token.as_str()) {
            return text_error(StatusCode::UNAUTHORIZED, "bad or missing bearer token");
        }
    }
    let text = body.text.trim();
    if text.is_empty() {
        return text_error(StatusCode::BAD_REQUEST, "empty text");
    }
    if text.chars().count() > state.announce_max_chars {
        return text_error(StatusCode::BAD_REQUEST, "text too long");
    }
    let mut a = state.announcement.lock().unwrap();
    let version = a.as_ref().map_or(1, |(v, _)| v + 1);
    *a = Some((version, text.to_string()));
    tracing::info!(version, chars = text.chars().count(), "announcement set");
    StatusCode::NO_CONTENT.into_response()
}

fn text_error(status: StatusCode, msg: &str) -> Response {
    (status, msg.to_string()).into_response()
}

async fn clip_handler(
    State(state): State<Shared>,
    uri: axum::http::Uri,
    Query(q): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Response {
    let path = uri.path().to_string();
    let range_hdr = headers.get(header::RANGE).and_then(|v| v.to_str().ok());
    let mut key = uri.to_string();

    // Validate before generating anything.
    let announce_text = if path == "/yoto/announce" {
        match q.get("text").map(|t| t.trim()).filter(|t| !t.is_empty()) {
            Some(text) => {
                if text.chars().count() > state.announce_max_chars {
                    return text_error(StatusCode::BAD_REQUEST, "text too long");
                }
                Some(text.to_string())
            }
            // No ?text=: play the announcement last set with POST /yoto/announce. The version
            // goes in the cache key so a new announcement is never served from an old clip.
            None => {
                let current = state.announcement.lock().unwrap().clone();
                match current {
                    Some((version, text)) => {
                        key = format!("{key}#v{version}");
                        Some(text)
                    }
                    None => {
                        return text_error(
                            StatusCode::NOT_FOUND,
                            "no announcement set: pass ?text= or POST /yoto/announce first",
                        );
                    }
                }
            }
        }
    } else {
        None
    };

    let st = state.clone();
    let make = || async move {
        let text = match path.as_str() {
            "/yoto/announce" => announce_text.unwrap(),
            "/yoto/test" => content::test_text(Local::now()),
            "/yoto/morning" => morning(&st).await,
            "/yoto/bedtime" => bedtime(&st).await,
            "/yoto/story" => story(&st),
            _ => unreachable!(),
        };
        let t = Instant::now();
        let mp3 = st.tts.synthesize(&text).await?;
        tracing::info!(
            path,
            engine = st.tts.name(),
            chars = text.chars().count(),
            bytes = mp3.len(),
            ms = t.elapsed().as_millis() as u64,
            "generated clip"
        );
        Ok::<Bytes, anyhow::Error>(mp3)
    };
    let mp3 = match state
        .clips
        .get(&key, starts_playback(range_hdr), make)
        .await
    {
        Ok((b, _)) => b,
        Err(e) => {
            tracing::error!("generating {key}: {e:#}");
            return text_error(StatusCode::BAD_GATEWAY, "could not generate audio");
        }
    };
    audio_response(mp3, range_hdr)
}

pub fn audio_response(mp3: Bytes, range: Option<&str>) -> Response {
    let len = mp3.len() as u64;
    let mut resp = match parse_range(range, len) {
        RangeReq::Full => Response::new(Body::from(mp3)),
        RangeReq::Partial(s, e) => {
            let mut r = Response::new(Body::from(mp3.slice(s as usize..=e as usize)));
            *r.status_mut() = StatusCode::PARTIAL_CONTENT;
            r.headers_mut().insert(
                header::CONTENT_RANGE,
                HeaderValue::from_str(&format!("bytes {s}-{e}/{len}")).unwrap(),
            );
            r
        }
        RangeReq::Unsatisfiable => {
            let mut r = Response::new(Body::empty());
            *r.status_mut() = StatusCode::RANGE_NOT_SATISFIABLE;
            r.headers_mut().insert(
                header::CONTENT_RANGE,
                HeaderValue::from_str(&format!("bytes */{len}")).unwrap(),
            );
            return r;
        }
    };
    let h = resp.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("audio/mpeg"));
    h.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

async fn calendar_events(st: &AppState, day_offset: i64) -> Option<Vec<CalEvent>> {
    let (client, cfg) = st.ha.as_ref()?;
    if cfg.calendars.is_empty() {
        return None;
    }
    let day = Local::now().date_naive() + ChronoDuration::days(day_offset);
    let start = day
        .and_time(NaiveTime::MIN)
        .and_local_timezone(Local)
        .earliest()?;
    let end = start + ChronoDuration::days(1);
    let mut all = Vec::new();
    for cal in &cfg.calendars {
        match client.events(cal, start, end).await {
            Ok(mut ev) => all.append(&mut ev),
            Err(e) => tracing::warn!("calendar {cal}: {e:#}"),
        }
    }
    Some(all)
}

async fn morning(st: &AppState) -> String {
    let mut weather = None;
    let mut forecast = None;
    if let Some((client, cfg)) = &st.ha
        && let Some(entity) = &cfg.weather_entity
    {
        let (w, f) = tokio::join!(client.weather_now(entity), client.forecast_today(entity));
        weather = w
            .map_err(|e| tracing::warn!("weather {entity}: {e:#}"))
            .ok();
        forecast = f
            .map_err(|e| tracing::warn!("forecast {entity}: {e:#}"))
            .ok()
            .flatten();
    }
    let events = calendar_events(st, 0).await;
    content::morning_text(
        Local::now(),
        &st.listener,
        weather.as_ref(),
        forecast.as_ref(),
        events.as_deref(),
    )
}

async fn bedtime(st: &AppState) -> String {
    let tomorrow = calendar_events(st, 1).await;
    content::bedtime_text(Local::now(), &st.listener, tomorrow.as_deref())
}

fn story(st: &AppState) -> String {
    match content::story_for_day(&st.stories, Local::now().date_naive()) {
        Some(s) => content::story_text(s),
        None => "There are no stories yet.".into(),
    }
}

#[cfg(test)]
mod tests {
    use axum::http::Request;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    use super::*;

    fn fake_mp3() -> Bytes {
        let mut v = vec![0xFF, 0xFB, 0x90, 0x00];
        v.extend((0..996u32).map(|i| (i % 251) as u8));
        Bytes::from(v)
    }

    pub(super) fn test_state_pub() -> Shared {
        test_state()
    }

    fn test_state() -> Shared {
        Arc::new(AppState {
            tts: TtsEngine::Fake(fake_mp3()),
            ha: None,
            listener: String::new(),
            stories: content::builtin_stories(),
            announce_max_chars: 20,
            announcement: Mutex::new(None),
            announce_token: Some("sekrit".into()),
            clips: ClipCache::new(Duration::from_secs(30), Duration::from_secs(60)),
            requests: Mutex::new(VecDeque::new()),
            request_log_len: 10,
        })
    }

    async fn call(state: Shared, req: Request<Body>) -> Response {
        let peer: SocketAddr = "192.0.2.50:40000".parse().unwrap();
        let mut req = req;
        req.extensions_mut().insert(ConnectInfo(peer));
        router(state).oneshot(req).await.unwrap()
    }

    #[tokio::test]
    async fn announce_serves_mp3() {
        let st = test_state();
        let resp = call(
            st.clone(),
            Request::get("/yoto/announce?text=Dinner%27s%20ready")
                .header("user-agent", "Yoto 4th Gen")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(resp.headers()[header::CONTENT_TYPE], "audio/mpeg");
        assert_eq!(resp.headers()[header::ACCEPT_RANGES], "bytes");
        let body = resp.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(body, fake_mp3());
        let log = st.requests.lock().unwrap();
        assert_eq!(log.len(), 1);
        assert_eq!(log[0].peer, "192.0.2.50:40000");
        assert_eq!(log[0].user_agent.as_deref(), Some("Yoto 4th Gen"));
    }

    #[tokio::test]
    async fn announce_validates_text() {
        let st = test_state();
        let resp = call(
            st.clone(),
            Request::get("/yoto/announce").body(Body::empty()).unwrap(),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
        let resp = call(
            st,
            Request::get("/yoto/announce?text=this%20is%20much%20longer%20than%20twenty")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn range_requests_get_206() {
        let st = test_state();
        let resp = call(
            st.clone(),
            Request::get("/yoto/story")
                .header("range", "bytes=0-0")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(resp.headers()[header::CONTENT_RANGE], "bytes 0-0/1000");
        let resp = call(
            st.clone(),
            Request::get("/yoto/story")
                .header("range", "bytes=-128")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(resp.headers()[header::CONTENT_RANGE], "bytes 872-999/1000");
        let body = resp.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(body, fake_mp3().slice(872..));
        let resp = call(
            st,
            Request::get("/yoto/story")
                .header("range", "bytes=5000-")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::RANGE_NOT_SATISFIABLE);
    }

    #[tokio::test]
    async fn head_has_length_and_no_body() {
        let resp = call(
            test_state(),
            Request::head("/yoto/test").body(Body::empty()).unwrap(),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(resp.headers()[header::CONTENT_LENGTH], "1000");
        let body = resp.into_body().collect().await.unwrap().to_bytes();
        assert!(body.is_empty());
    }

    #[tokio::test]
    async fn morning_and_bedtime_work_without_home_assistant() {
        for path in ["/yoto/morning", "/yoto/bedtime"] {
            let resp = call(
                test_state(),
                Request::get(path).body(Body::empty()).unwrap(),
            )
            .await;
            assert_eq!(resp.status(), StatusCode::OK, "{path}");
        }
    }

    #[tokio::test]
    async fn unknown_path_is_404() {
        let resp = call(
            test_state(),
            Request::get("/yoto/nope").body(Body::empty()).unwrap(),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    }
}

#[cfg(test)]
mod announce_tests {
    use axum::http::Request;
    use tower::ServiceExt;

    use super::{tests::test_state_pub, *};

    fn post(text: &str, token: Option<&str>) -> Request<Body> {
        let mut b = Request::post("/yoto/announce").header("content-type", "application/json");
        if let Some(t) = token {
            b = b.header("authorization", format!("Bearer {t}"));
        }
        b.body(Body::from(serde_json::json!({ "text": text }).to_string()))
            .unwrap()
    }

    async fn send(st: Shared, mut req: Request<Body>) -> Response {
        req.extensions_mut()
            .insert(ConnectInfo("192.0.2.2:1".parse::<SocketAddr>().unwrap()));
        router(st).oneshot(req).await.unwrap()
    }

    #[tokio::test]
    async fn post_sets_announcement_and_bumps_version() {
        let st = test_state_pub();
        assert_eq!(
            send(st.clone(), post("Dinner!", None)).await.status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            send(st.clone(), post("Dinner!", Some("wrong")))
                .await
                .status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            send(st.clone(), post("Dinner!", Some("sekrit")))
                .await
                .status(),
            StatusCode::NO_CONTENT
        );
        let get = || Request::get("/yoto/announce").body(Body::empty()).unwrap();
        assert_eq!(send(st.clone(), get()).await.status(), StatusCode::OK);
        assert_eq!(
            send(st.clone(), post("Bath time!", Some("sekrit")))
                .await
                .status(),
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            st.announcement.lock().unwrap().clone(),
            Some((2, "Bath time!".to_string()))
        );
        assert_eq!(send(st.clone(), get()).await.status(), StatusCode::OK);
        let long = "x".repeat(21);
        assert_eq!(
            send(st, post(&long, Some("sekrit"))).await.status(),
            StatusCode::BAD_REQUEST
        );
    }
}
