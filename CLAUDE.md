# yoto-stream: project context

Generated audio for Yoto players. A Yoto card has a `type: "stream"` track that points at this
service, and the service speaks fresh text on each playback. Home Assistant starts the card.
Read `README.md` first. The first real-player test is in `docs/first-test-plan.md`.

**Household specifics** (kids' names, entity ids, hosts) are in `CLAUDE.local.md`. That file is
gitignored. Committed files use placeholders like `media_player.<kid>_yoto`.

## Layout

A Cargo workspace (edition 2024):

- **`crates/server`** (bin `yoto-stream`): axum.
  - `config.rs`: the TOML config. A `Secret` is an env var or a file.
  - `tts.rs`: the `TtsEngine` enum (Piper via ffmpeg, Fish, OpenAI-compatible). Each returns
    complete MP3 bytes.
  - `ha.rs`: `HaClient`, read-only. Weather state, `weather.get_forecasts`, `/api/calendars/*`.
  - `content.rs`: pure text builders. Unit-test new wording there.
  - `clip.rs`: `ClipCache` plus Range parsing.
    - A clip regenerates only on a playback-start request (no Range, or `bytes=0-…`) older than
      `regen_after_secs`.
    - Mid-file ranges always reuse the cached clip, because players fetch in many small ranges.
  - `app.rs`: routes and the access log. The log records who fetched what, which answers the
    LAN-vs-cloud question.
- **`crates/cli`** (bin `yoto`): the Yoto developer API.
  - `auth.rs`: PKCE with a loopback redirect. Tokens go to `~/.config/yoto/tokens.json`, mode 0600.
  - `playlist.rs`: pure body builders.
  - `main.rs`: clap and the HTTP calls. `--dry-run` prints the requests.
  - It is **untested against the live API**. Say so if you change it, until someone runs it for real.

## Rules

- **Dependencies:** add them with `cargo add`; never hand-edit versions.
- **Formatting:** `cargo +nightly fmt`.
- **Acronym casing:** `TtsEngine`, `HaClient`.
- **Secrets:** never print, log or commit tokens or API keys. Error messages include provider
  response bodies, which carry no secrets. Keep it that way.
- **Testing on players:** don't play anything on them from automation without the user asking.
