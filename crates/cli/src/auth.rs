//! OAuth for the Yoto API: Authorization Code with PKCE and a loopback redirect, as recommended
//! for CLIs in https://yoto.dev/authentication/headless-cli-auth.md (the device-code flow is
//! deprecated: https://yoto.dev/authentication/device-code-migration.md).
//!
//! Tokens are kept in `~/.config/yoto/tokens.json` with mode 0600 and are never printed.

use std::{
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    path::PathBuf,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, bail};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const AUTH_BASE: &str = "https://login.yotoplay.com";
pub const AUDIENCE: &str = "https://api.yotoplay.com";
pub const DEFAULT_SCOPES: &str = "user:content:manage family:devices:view offline_access";

#[derive(Serialize, Deserialize, Clone)]
pub struct Tokens {
    pub access_token: String,
    pub refresh_token: Option<String>,
    /// Unix seconds.
    pub expires_at: u64,
    #[serde(default)]
    pub scope: Option<String>,
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    refresh_token: Option<String>,
    expires_in: Option<u64>,
    scope: Option<String>,
}

pub fn config_dir() -> Result<PathBuf> {
    Ok(dirs::config_dir().context("no config dir")?.join("yoto"))
}

fn tokens_path() -> Result<PathBuf> {
    Ok(config_dir()?.join("tokens.json"))
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

/// The client id: `--client-id` / `$YOTO_CLIENT_ID`, else `~/.config/yoto/client_id`.
pub fn client_id(flag: Option<String>) -> Result<String> {
    if let Some(id) = flag.filter(|s| !s.trim().is_empty()) {
        return Ok(id.trim().to_string());
    }
    let path = config_dir()?.join("client_id");
    let id = std::fs::read_to_string(&path).with_context(|| {
        format!(
            "no client id: pass --client-id, set YOTO_CLIENT_ID, or write it to {}",
            path.display()
        )
    })?;
    Ok(id.trim().to_string())
}

pub fn load_tokens() -> Result<Option<Tokens>> {
    let path = tokens_path()?;
    match std::fs::read_to_string(&path) {
        Ok(s) => Ok(Some(serde_json::from_str(&s).context("tokens.json")?)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// Writes the token file with mode 0600 (and the directory with 0700) from the start, so the
/// tokens are never readable by others even briefly.
pub fn save_tokens(t: &Tokens) -> Result<()> {
    let dir = config_dir()?;
    std::fs::create_dir_all(&dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
    }
    let path = tokens_path()?;
    let tmp = path.with_extension("json.tmp");
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(&tmp)?;
    f.write_all(serde_json::to_string_pretty(t)?.as_bytes())?;
    f.sync_all()?;
    std::fs::rename(&tmp, &path)?;
    Ok(())
}

pub fn delete_tokens() -> Result<bool> {
    match std::fs::remove_file(tokens_path()?) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

fn random_b64(n: usize) -> String {
    let mut buf = vec![0u8; n];
    getrandom::fill(&mut buf).expect("random");
    URL_SAFE_NO_PAD.encode(buf)
}

pub fn pkce_challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

pub fn authorize_url(
    client_id: &str,
    redirect: &str,
    scope: &str,
    challenge: &str,
    state: &str,
) -> String {
    let mut u = url::Url::parse(&format!("{AUTH_BASE}/authorize")).unwrap();
    u.query_pairs_mut()
        .append_pair("audience", AUDIENCE)
        .append_pair("scope", scope)
        .append_pair("response_type", "code")
        .append_pair("client_id", client_id)
        .append_pair("code_challenge", challenge)
        .append_pair("code_challenge_method", "S256")
        .append_pair("redirect_uri", redirect)
        .append_pair("state", state);
    u.to_string()
}

/// Parses the `code` from the redirect's request line, checking `state`.
pub fn parse_callback(request_line: &str, expected_state: &str) -> Result<String> {
    let target = request_line
        .split_whitespace()
        .nth(1)
        .context("bad request line")?;
    parse_redirect_url(&format!("http://localhost{target}"), expected_state)
}

/// Parses the `code` from the full redirect URL (as pasted from the browser), checking `state`.
pub fn parse_redirect_url(redirect_url: &str, expected_state: &str) -> Result<String> {
    let u = url::Url::parse(redirect_url.trim()).context("that doesn't look like a URL")?;
    let mut code = None;
    let mut state = None;
    for (k, v) in u.query_pairs() {
        match k.as_ref() {
            "code" => code = Some(v.into_owned()),
            "state" => state = Some(v.into_owned()),
            "error" => bail!("authorization failed: {v}"),
            _ => {}
        }
    }
    if state.as_deref() != Some(expected_state) {
        bail!("state mismatch in the redirect; try again");
    }
    code.context("no code in the redirect")
}

/// Runs the browser login. Prints a URL to open; waits for the redirect on 127.0.0.1:`port`.
/// With `paste`, nothing listens: the browser's redirect fails to load (e.g. when the browser is
/// on another machine) and the user pastes the URL it tried to open.
pub async fn login(
    http: &reqwest::Client,
    client_id: &str,
    port: u16,
    scope: &str,
    paste: bool,
) -> Result<()> {
    let redirect = format!("http://127.0.0.1:{port}/callback");
    let verifier = random_b64(32);
    let state = random_b64(16);
    let url = authorize_url(
        client_id,
        &redirect,
        scope,
        &pkce_challenge(&verifier),
        &state,
    );
    let code = if paste {
        eprintln!("Open this URL in any browser to sign in to Yoto:\n\n  {url}\n");
        eprintln!(
            "After you approve, the browser goes to {redirect}?code=... and fails to load. \
             That's expected.\nCopy that whole URL from the address bar and paste it here:"
        );
        let mut line = String::new();
        std::io::stdin().read_line(&mut line)?;
        parse_redirect_url(&line, &state)?
    } else {
        wait_for_redirect(port, &redirect, &url, state).await?
    };
    let tokens = token_request(
        http,
        &[
            ("grant_type", "authorization_code"),
            ("client_id", client_id),
            ("code_verifier", &verifier),
            ("code", &code),
            ("redirect_uri", &redirect),
        ],
    )
    .await?;
    save_tokens(&tokens)?;
    eprintln!(
        "Signed in. Tokens saved to {} (mode 0600).",
        tokens_path()?.display()
    );
    Ok(())
}

/// Listens on 127.0.0.1:`port` for the browser's redirect and returns its `code`.
async fn wait_for_redirect(port: u16, redirect: &str, url: &str, state: String) -> Result<String> {
    let listener = TcpListener::bind(("127.0.0.1", port))
        .with_context(|| format!("listening on 127.0.0.1:{port} for the redirect"))?;
    eprintln!("Open this URL to sign in to Yoto (redirect: {redirect}):\n\n  {url}\n");
    let _ = std::process::Command::new("xdg-open")
        .arg(url)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
    eprintln!(
        "Waiting for the redirect... (browser on another machine? use `yoto auth login --paste`)"
    );
    tokio::task::spawn_blocking(move || -> Result<String> {
        loop {
            let (mut stream, _) = listener.accept()?;
            let mut line = String::new();
            BufReader::new(&stream).read_line(&mut line)?;
            if !line.contains("/callback") {
                let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n");
                continue;
            }
            let result = parse_callback(&line, &state);
            let msg = match &result {
                Ok(_) => "Signed in. You can close this tab.",
                Err(_) => "Sign-in failed. Check the terminal.",
            };
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{msg}",
                msg.len()
            );
            return result;
        }
    })
    .await?
}

async fn token_request(http: &reqwest::Client, form: &[(&str, &str)]) -> Result<Tokens> {
    let resp = http
        .post(format!("{AUTH_BASE}/oauth/token"))
        .form(form)
        .send()
        .await?;
    let status = resp.status();
    if !status.is_success() {
        // The error body is the server's message (e.g. invalid_grant); it holds no token.
        let body = resp.text().await.unwrap_or_default();
        bail!(
            "token request failed ({status}): {}",
            body.chars().take(300).collect::<String>()
        );
    }
    let t: TokenResponse = resp.json().await?;
    Ok(Tokens {
        access_token: t.access_token,
        refresh_token: t.refresh_token,
        expires_at: now() + t.expires_in.unwrap_or(3600),
        scope: t.scope,
    })
}

/// Returns a valid access token, refreshing (and saving the new, single-use refresh token) when
/// the current one expires within a minute.
pub async fn access_token(http: &reqwest::Client, client_id: &str) -> Result<String> {
    let Some(t) = load_tokens()? else {
        bail!("not signed in: run `yoto auth login`")
    };
    if t.expires_at > now() + 60 {
        return Ok(t.access_token);
    }
    let Some(refresh) = t.refresh_token.clone() else {
        bail!("token expired and there is no refresh token: run `yoto auth login`")
    };
    let mut new = token_request(
        http,
        &[
            ("grant_type", "refresh_token"),
            ("client_id", client_id),
            ("refresh_token", &refresh),
        ],
    )
    .await
    .context("refreshing the token (run `yoto auth login` if this keeps failing)")?;
    if new.refresh_token.is_none() {
        new.refresh_token = Some(refresh);
    }
    if new.scope.is_none() {
        new.scope = t.scope;
    }
    save_tokens(&new)?;
    Ok(new.access_token)
}

pub fn status() -> Result<String> {
    Ok(match load_tokens()? {
        None => "not signed in".into(),
        Some(t) => {
            let left = t.expires_at as i64 - now() as i64;
            let exp = if left > 0 {
                format!(
                    "access token valid for {}",
                    fmt_dur(Duration::from_secs(left as u64))
                )
            } else {
                "access token expired".into()
            };
            format!(
                "signed in; {exp}; refresh token: {}; scope: {}",
                if t.refresh_token.is_some() {
                    "present"
                } else {
                    "none"
                },
                t.scope.as_deref().unwrap_or("?")
            )
        }
    })
}

fn fmt_dur(d: Duration) -> String {
    let s = d.as_secs();
    if s >= 3600 {
        format!("{}h{:02}m", s / 3600, (s % 3600) / 60)
    } else {
        format!("{}m", s / 60)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_matches_rfc7636_example() {
        // RFC 7636 appendix B.
        assert_eq!(
            pkce_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }

    #[test]
    fn authorize_url_has_required_params() {
        let u = authorize_url(
            "cid",
            "http://127.0.0.1:8787/callback",
            DEFAULT_SCOPES,
            "ch",
            "st",
        );
        let parsed = url::Url::parse(&u).unwrap();
        assert_eq!(parsed.host_str(), Some("login.yotoplay.com"));
        assert_eq!(parsed.path(), "/authorize");
        let q: std::collections::HashMap<_, _> = parsed.query_pairs().into_owned().collect();
        assert_eq!(q["audience"], "https://api.yotoplay.com");
        assert_eq!(q["response_type"], "code");
        assert_eq!(q["code_challenge_method"], "S256");
        assert_eq!(q["redirect_uri"], "http://127.0.0.1:8787/callback");
        assert!(q["scope"].contains("offline_access"));
    }

    #[test]
    fn callback_parsing() {
        assert_eq!(
            parse_callback("GET /callback?code=abc&state=xyz HTTP/1.1", "xyz").unwrap(),
            "abc"
        );
        assert!(parse_callback("GET /callback?code=abc&state=bad HTTP/1.1", "xyz").is_err());
        assert!(
            parse_callback(
                "GET /callback?error=access_denied&state=xyz HTTP/1.1",
                "xyz"
            )
            .is_err()
        );
    }

    #[test]
    fn pasted_redirect_parsing() {
        assert_eq!(
            parse_redirect_url(
                "  http://127.0.0.1:8787/callback?code=abc&state=xyz\n",
                "xyz"
            )
            .unwrap(),
            "abc"
        );
        assert!(
            parse_redirect_url("http://127.0.0.1:8787/callback?code=abc&state=bad", "xyz").is_err()
        );
        assert!(parse_redirect_url("not a url", "xyz").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn token_file_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("yoto-cli-test-{}", std::process::id()));
        // The only test that touches the environment, so there is no race.
        unsafe { std::env::set_var("XDG_CONFIG_HOME", &dir) };
        let t = Tokens {
            access_token: "ACCESSVALUE".into(),
            refresh_token: Some("REFRESHVALUE".into()),
            expires_at: now() + 3600,
            scope: None,
        };
        save_tokens(&t).unwrap();
        let mode = std::fs::metadata(dir.join("yoto/tokens.json"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
        let dmode = std::fs::metadata(dir.join("yoto"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(dmode & 0o777, 0o700);
        assert!(
            status()
                .unwrap()
                .starts_with("signed in; access token valid")
        );
        let st = status().unwrap();
        assert!(!st.contains("ACCESSVALUE") && !st.contains("REFRESHVALUE"));
        assert!(delete_tokens().unwrap());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
