# yoto-stream

Fresh, generated audio on the kids' Yoto players.

1. **A Yoto playlist (card) has a streaming track** whose URL points at this service, e.g.
   `http://<server>:8790/yoto/morning`.
2. **The service makes new audio for each playback** with text-to-speech: a morning briefing with
   the weather and the family calendar from Home Assistant, an announcement, a bedtime wind-down,
   or a rotating story.
3. **Home Assistant starts the playlist** on a player with `media_player.play_media`.

The repo has two parts:

| Part | What it is |
|---|---|
| `crates/server` → `yoto-stream` | HTTP service that serves MP3 at fixed `/yoto/*` URLs |
| `crates/cli` → `yoto` | CLI for the [Yoto developer API](https://yoto.dev): sign-in, streaming-track playlists, uploading audio files, Yoto's own Labs TTS playlists |

`docs/first-test-plan.md` is the plan for the first test on real players. Its question: does
the player fetch the URL itself (so a LAN address works), or does Yoto's cloud fetch it?

## Endpoints

| Path | Says |
|---|---|
| `GET /yoto/test` | "This is a test… It is 7:05 PM on…". The time shows the clip is fresh |
| `GET /yoto/morning` | Greeting, date, current weather, today's forecast, today's calendar events |
| `GET /yoto/announce?text=…` | The given text (max `announce_max_chars`, default 600) |
| `GET /yoto/announce` | The text last set with `POST /yoto/announce {"text": "…"}` (404 until set) |
| `GET /yoto/bedtime` | Wind-down: tomorrow's date and events, slow breathing, good night |
| `GET /yoto/story` | One story per day, rotating (built-in, or `.txt` files in `stories_dir`) |
| `GET /debug/requests` | The last 200 requests as JSON: peer, forwarded-for headers, Range, User-Agent, status |
| `GET /healthz` | `ok` |

**Response format:** every audio response is `audio/mpeg`. The MP3 is constant bitrate,
128 kbps, 44.1 kHz mono, with `Accept-Ranges: bytes` and `Cache-Control: no-store`.

**Range requests get a correct `206`.** Yoto players are reported to fetch in many small ranges
(see the test plan).

**Clip caching:** a clip is generated when a playback starts (a request with no Range, or a
range from byte 0) and kept in memory.
- Later ranges in the same playback get the same bytes.
- A new playback more than `regen_after_secs` (30 s) after the last one generates fresh audio.
- Clips idle for `keep_secs` (1 h) are dropped.

Every request is logged as one line (`peer=… fwd=… ua=… range=… status=… bytes=… ms=…`) so you
can see who fetched it.

## Running

**Local (needs `piper` and `ffmpeg`):**

```sh
uv tool install piper-tts                     # provides `piper`
mkdir -p ~/.local/share/piper
~/.local/share/uv/tools/piper-tts/bin/python -m piper.download_voices en_US-lessac-medium \
    --data-dir ~/.local/share/piper
cp config.example.toml config.toml            # edit: HA url, calendars, engine
HA_TOKEN=… cargo run -p server --release      # reads ./config.toml, or $YOTO_STREAM_CONFIG
curl -o /tmp/a.mp3 'http://localhost:8790/yoto/announce?text=Dinner%27s%20ready'
```

**Docker:**

```sh
echo 'HA_TOKEN=…' > .env
docker compose up -d --build
```

- **What the image contains:** the server, Piper, the `en_US-lessac-medium` voice and ffmpeg
  (about 860 MB, mostly Python and ffmpeg).
- **Its built-in config** (`docker/config.toml`) uses Piper and `weather.forecast_home`.
- **Before using it, set the Home Assistant URL.** The config points at
  `http://homeassistant.local:8123`, which does not resolve from the container here. Mount your
  own `config.toml` with the right URL (see `compose.yaml`).

### TTS engines

Set `[tts] engine` in the config. The other engines are commented out in `config.example.toml`.

| Engine | Cost | Notes |
|---|---|---|
| `piper` (default) | free, local | ~0.5 s for a sentence, ~0.9 s for a 20 s story on a desktop CPU. Clear, a bit robotic |
| `fish` | paid per character | [Fish Audio](https://docs.fish.audio/api-reference/endpoint/openapi-v1/text-to-speech) `POST /v1/tts`, MP3 out. `reference_id` picks a voice (e.g. a cloned one). Key from `FISH_API_KEY` or `~/.config/fish-audio/api_key` |
| `openai` | free (local) or paid | Any OpenAI-compatible `/audio/speech`: the a Kokoro-FastAPI server (`http://kokoro.example:8880/v1`, no key) or [OpenRouter](https://openrouter.ai/docs/api/api-reference/speech/create-audio-speech). Key from env or `~/.config/openrouter/key` |

**Why Piper is the default:** it is free, works offline, and is fast enough that the player
isn't left waiting. Switch to Fish for a nicer voice once streaming is proven.

**Secrets** (the HA token and API keys) are read at startup from an environment variable or a
file named in the config. They never go in the config file itself.

### Home Assistant

- **Weather:** `weather.forecast_home` (met.no, which supports daily forecasts). The briefing uses
  the current state plus `weather.get_forecasts`.
- **Calendar:** HA has no family calendar yet; the only `calendar.*` entities are Radarr and
  Sonarr. Add one (for example with the Google Calendar integration) and list it under
  `calendars`. Until then the briefing leaves the calendar out.
- **Errors:** if HA can't be reached, the briefing still plays without the parts it couldn't fetch.
- **Playing a card** from HA's Yoto integration (core `yoto`, `media_player.*`):
  ```yaml
  action: media_player.play_media
  target: { entity_id: media_player.<kid>_yoto }
  data: { media_content_id: "yoto://card/<cardId>/01", media_content_type: music }
  ```
  Use the chapter form (`/01`). A bare `yoto://card/<cardId>` keeps the card's resume point.

## The `yoto` CLI

```sh
cargo install --path crates/cli                 # installs `yoto`
yoto auth login                                 # browser sign-in; tokens -> ~/.config/yoto/tokens.json (0600)
yoto auth status                                # never prints tokens
yoto stream --title "Morning" --url http://<server>:8790/yoto/morning
yoto stream --title "Test" --url http://<lan>/yoto/test --track-title LAN \
                           --url https://<public>/yoto/test --track-title Public
yoto stream --title "Morning" --card-id AbC12 --url …            # replace the card's chapters
yoto stream --title "Extras" --card-id AbC12 --append --url …    # add chapters after the existing ones
yoto upload --title "Songs" song1.mp3 song2.m4a                  # upload, wait for transcoding, make the card
yoto tts --title "Dinner" --text "Dinner's ready!" --wait        # Yoto Labs TTS (ElevenLabs)
yoto list | yoto get AbC12 | yoto delete AbC12 | yoto devices
yoto --dry-run <any command>                    # print the requests instead of sending them
```

**Defaults on stream playlists:**
- `format: "mp3"`.
- `config.resumeTimeout: 60`. Each playback is new audio, so an old resume point is meaningless.
- The icon from Yoto's streaming example. Pass `--icon yoto:#<mediaId>` to use another.

## What you need to do (one-time)

1. **Register a developer app** at <https://dashboard.yoto.dev/> (sign in with the Yoto account
   that owns the players).
   - Make it a **public client**. PKCE is used and no client secret is needed.
   - Add the allowed callback/redirect URL `http://127.0.0.1:8787/callback`. Use a different
     port with `yoto auth login --port N` if 8787 is taken.
   - **Scopes:**
     - `user:content:manage` (create cards, upload media)
     - `offline_access` (refresh tokens)
     - `family:devices:view` (the `devices` command)
     - Optional: `family:devices:control`, only for direct player control later. Apps with
       device control/manage scopes "will not be verified" but still work for your own account.
2. **Put the client id where the CLI finds it:** `mkdir -p ~/.config/yoto && echo '<client id>' > ~/.config/yoto/client_id`
   (or set `YOTO_CLIENT_ID`). The client id is not secret, but it's kept out of the repo anyway.
3. **Sign in:** `yoto auth login`. If your browser is on another machine, use `yoto auth login --paste`: approve in the browser, then paste the `127.0.0.1:8787/callback?code=…` URL it fails to load.
4. **Set up the service config:**
   - Create a Home Assistant long-lived token (profile > Security) for the service and put it in
     `.env` (`HA_TOKEN=…`) or `~/.config/yoto-stream/ha_token`.
   - Set the HA URL in `config.toml`.
5. **Optional:**
   - Add the family calendar to HA and list it under `calendars`.
   - For Fish voices, create `~/.config/fish-audio/api_key` (it doesn't exist on this machine yet).
6. **Run the first test:** `docs/first-test-plan.md`.

## Verified vs untested

**Verified (2026-12-05):**
- `cargo test`: 37 unit tests.
  - Server: text building, HA response parsing, Range parsing, the clip cache, the routes
    (200/206/416/HEAD/404), and announcement set/auth.
  - CLI: request bodies, PKCE against the RFC 7636 example, the authorize URL, callback parsing, token file mode 0600 (dir 0700).
- **Server running locally with Piper:**
  - `/yoto/announce`, `/test`, `/morning`, `/bedtime` and `/story` each returned `200 audio/mpeg`.
  - `ffprobe` reads every clip as MP3, 44.1 kHz mono, 128 kbps. `ffmpeg -f null` decodes each
    with no errors.
  - Range `bytes=0-0` → `206`, `Content-Range: bytes 0-0/N`. `bytes=-128` → `206`.
  - `HEAD` returns `Content-Length` and no body.
- **The Docker image builds**, and the container serves a valid MP3 from `/yoto/announce`.
  `/yoto/morning` falls back cleanly when HA is unreachable.
- **`yoto --dry-run`** prints the expected bodies for `stream`, `upload`, `tts` and `auth login`.

**Untested:**
- **The `yoto` CLI against the live API.** It was written from the yoto.dev docs because no
  developer app exists yet. This includes sign-in, token refresh, `POST /content`, the upload and
  transcode flow, the Labs TTS job and its status endpoint (found only in older Labs docs), and
  `devices`.
- **Anything on real players** (no live tests tonight): whether LAN URLs work, how players use
  Range, and the Mini.
- **Fish and OpenAI-compatible TTS.** They were built to the documented APIs but not called, to
  avoid spending.
- **The morning briefing against the real HA:** weather and calendar parsing are only unit-tested
  against documented response shapes.

## Sources

- Yoto developer docs:
  - [streaming tracks](https://yoto.dev/myo/streaming-tracks/)
  - [card content schema](https://yoto.dev/reference/card-content-schema.md)
  - [playlists](https://yoto.dev/myo/how-playlists-work.md)
  - [uploading](https://yoto.dev/myo/uploading-to-cards.md)
  - [Labs TTS](https://yoto.dev/myo/labs-tts.md)
  - [CLI auth (PKCE, loopback)](https://yoto.dev/authentication/headless-cli-auth.md)
  - [device code deprecated](https://yoto.dev/authentication/device-code-migration.md)
  - [scopes](https://yoto.dev/authentication/scopes.md)
  - [create/update content](https://yoto.dev/api/content/createOrUpdateContent/)
  - [upload URL](https://yoto.dev/api/media/getAnUploadUrl/)
  - [Satellite card blog post](https://yoto.dev/blog/satellite-card/)
  - [llms.txt index](https://yoto.dev/llms.txt)
- [yotoplay/examples](https://github.com/yotoplay/examples) and
  [yotoplay/yoto-sdk](https://github.com/yotoplay/yoto-sdk).
- Player fetch behaviour and the Mini report:
  [yoto-audiobookshelf-bridge](https://github.com/mylacc/yoto-audiobookshelf-bridge) and
  [its issue #2](https://github.com/mylacc/yoto-audiobookshelf-bridge/issues/2).
- [Yoto: why some podcasts stopped working](https://yoto.space/news/post/why-some-podcasts-have-stopped-working-on-yoto-players-4sAOaq990GT2mdt).
- [Home Assistant core Yoto media player](https://github.com/home-assistant/core/blob/dev/homeassistant/components/yoto/media_player.py)
  (`yoto://card/<id>[/<chapter>[/<track>]]`).
- [Fish Audio TTS API](https://docs.fish.audio/api-reference/endpoint/openapi-v1/text-to-speech),
  [OpenRouter speech API](https://openrouter.ai/docs/api/api-reference/speech/create-audio-speech).
