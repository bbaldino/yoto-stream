# First test: who fetches the stream URL?

**Question:** when a Yoto player plays a `type: "stream"` track, does the **player** fetch the
`trackUrl` itself, or does **Yoto's cloud** fetch it?

- **The player fetches it:** a LAN address such as `http://192.168.x.y:8790/yoto/morning` works.
  Nothing needs to be exposed to the internet.
- **The cloud fetches or proxies it:** the URL must be reachable from the public internet, and
  probably over HTTPS.

## What we already know (from research on 2026-12-05)

- **Yoto's docs don't say.** The [streaming tracks guide](https://yoto.dev/myo/streaming-tracks/)
  only says audio "is streamed from a URL when the track is played". All its examples use https.
  The [Satellite card post](https://yoto.dev/blog/satellite-card/) says the URL "will be requested
  every time the card is inserted".
- **Community evidence says the player fetches directly:**
  - The [yoto-audiobookshelf-bridge README](https://github.com/mylacc/yoto-audiobookshelf-bridge)
    serves players on `http://<lan-ip>:8090` over plain HTTP. It says "Nothing is uploaded to Yoto".
  - Its [issue #2](https://github.com/mylacc/yoto-audiobookshelf-bridge/issues/2) (2026-11-29)
    shows the player's own User-Agent (`Yoto 4th Gen; YotoOS v1.0.29`) and its Range requests
    arriving at the server.
  - If this holds, the LAN chapter below plays, and the log shows the player's LAN IP.
- **One known exception:** the Yoto *app's* "Add stream" button checks the URL from Yoto's side.
  It is reported to fail for URLs that aren't public ([yoto.space](https://yoto.space/ideas-wall/post/local-network-server-support-Phw8Xra9FfgohqF)).
  Playlists created through the API skip that check. So also watch the log at the moment the
  playlist is created.

## Before the test (one-time)

1. **Register a developer app and sign in.** See the README section "What you need to do". Then run:
   ```sh
   yoto auth login
   yoto auth status
   ```
2. **Run the service on a LAN host** the players can reach (the Docker host, or a desktop):
   ```sh
   docker compose up -d --build        # or: YOTO_STREAM_CONFIG=config.toml cargo run -p server --release
   curl -s -o /tmp/t.mp3 http://<server-lan-ip>:8790/yoto/test && ffprobe -v error -show_format /tmp/t.mp3
   ```
3. **Find the players' LAN IPs** (router/UniFi client list, or DHCP leases). Write them down. They
   are how you'll recognise the players in the log. Also note the house's public IP:
   `curl -s https://ifconfig.me`.
4. **Optional: a temporary public HTTPS URL** for the comparison chapter. Pick one option and
   remove it afterwards. Nothing has been created yet.
   - **Cloudflare quick tunnel (easiest, nothing to clean up in DNS):**
     `cloudflared tunnel --url http://<server-lan-ip>:8790`.
     - It prints a random `https://<words>.trycloudflare.com` URL that lasts as long as the process runs.
     - No account, DNS record or port forward is needed.
     - Requests arrive from cloudflared, so the real client address is in the
       `CF-Connecting-IP` / `X-Forwarded-For` headers. The service logs both (`fwd=`).
   - **Nginx Proxy Manager + a Cloudflare DNS name:**
     - Add an NPM proxy host, e.g. `yoto-test.<your-domain>` → `http://<server-lan-ip>:8790`,
       with a Let's Encrypt certificate.
     - Add the DNS record in Cloudflare, plus whatever port forward the existing NPM setup
       already uses.
     - If the record is proxied (orange cloud), Cloudflare sets `CF-Connecting-IP`. If it is
       DNS-only, NPM sets `X-Real-IP` / `X-Forwarded-For`.
     - Delete the proxy host and DNS record after the test.
   - **Either way, before exposing anything:**
     - Set `announce_token` in `config.toml`. Without it, anyone could make the players say anything.
     - Only `/yoto/*` needs to be reachable. You can block `/debug/*` at the proxy.

## The test

1. **Create one card with two chapters:** chapter 01 on the LAN URL, chapter 02 on the public URL.
   Use `/yoto/test`, which speaks the current time, so you can tell a freshly generated clip from a
   cached one.
   ```sh
   yoto --dry-run stream --title "yoto-stream test" \
     --url http://<server-lan-ip>:8790/yoto/test --track-title "LAN" \
     --url https://<public-host>/yoto/test       --track-title "Public"
   # check the body, then run it again without --dry-run; note the card id it prints
   ```
   No public URL yet? Create the card with only the LAN chapter. That alone answers the main question.
2. **Watch the log the whole time**, starting before the card is created:
   ```sh
   docker compose logs -f yoto-stream | grep request     # or the terminal running cargo run
   curl -s http://<server-lan-ip>:8790/debug/requests | jq   # the last 200 requests, as JSON
   ```
   - Any request right after `yoto stream` returns, before anything plays, is Yoto's cloud
     validating or pre-fetching the URL. Note its IP and User-Agent.
3. **Play chapter 01 (LAN) on one player from Home Assistant** (Developer tools > Actions):
   ```yaml
   action: media_player.play_media
   target:
     entity_id: media_player.<kid>_yoto      # real ids are in CLAUDE.local.md
   data:
     media_content_id: yoto://card/<cardId>/01
     media_content_type: music
   ```
   - Use the chapter form (`/01`), not the bare card (`yoto://card/<cardId>`). Home Assistant's
     Yoto integration starts a chapter from 0, but a bare card play keeps its resume point.
     That matters when every playback is new audio.
4. **Play chapter 02 (public)** the same way with `/02`.
5. **Record each request:** time, `peer`, `fwd`, `ua`, `range`, `status`, `bytes`. Also note
   whether audio played, and whether the spoken time matched the clock.

## How to read the result

| What you see | Meaning |
|---|---|
| Chapter 01 plays; the log shows `peer=<player LAN IP>` | **The player fetches directly. LAN URLs work.** |
| Chapter 02 plays; `fwd` shows the house's public IP | The player fetches the public URL too (via the tunnel). Same conclusion. |
| Chapter 02 plays; `fwd` is a cloud IP (look it up, e.g. `whois`; AWS eu-west-2 would fit Yoto's MQTT region) and the UA isn't a player's | **Yoto's cloud fetches it.** You need a public HTTPS URL. |
| Chapter 01 doesn't play and **no** request arrives | The player didn't fetch it, so something upstream did, or nothing did. Check chapter 02's log line to tell which. |
| Chapter 01 doesn't play but requests from the player do arrive | The player fetches directly but dislikes something about the response. Check `status`/`range` and see the Mini section below. |
| A request arrives only when the card is created | Yoto validates URLs at creation. Note whether a LAN-only card was rejected or saved. |

Also note the User-Agent the players send. On a "Yoto Player" with firmware v2.23.5 it may
differ from the 4th-gen string quoted above.

## Yoto Mini: what to watch for

- **The one concrete report this week** is
  [yoto-audiobookshelf-bridge#2](https://github.com/mylacc/yoto-audiobookshelf-bridge/issues/2)
  (2026-11-29, "Yoto Mini (4th gen)").
  - **How that player fetched:** it didn't download the file. It sent `bytes=0-0`, `0-40959`, a
    probe of the last ~128 bytes, then hundreds of 2–4 KB ranges a minute as its buffer drained.
  - **Symptoms:** stutter, skipping to the next track after a long stall, and a wrong resume
    position.
  - **Cause:** the server took ~125 ms per range because it re-encoded each one.
  - **Fix:** encode once and serve ranges from that file.
- **This service already works the way the fix does:**
  - Each clip is generated once and kept in memory.
  - Every range is answered from those same bytes in about a millisecond, with a proper `206` and `Content-Range`.
  - The MP3 is constant bitrate (128 kbps, 44.1 kHz mono), so byte offsets map evenly to time.
- **Still watch for:**
  - **Many small `range=` requests in the log.** This is expected on a Mini or 4th-gen player.
    Check they are all `status=206` with a few ms each.
  - **A resume mid-file** (`range=bytes=1697791-` after pause or re-insert). That range is served
    from the cached clip if it is less than `keep_secs` (1 h) old. Otherwise a fresh clip is made
    and the player resumes partway into it.
  - **"There was a problem playing this content".** In that report it followed a plain `200`
    answer to a Range request. This service always answers a Range with `206`.
- **Our hardware:** Home Assistant reports both kids' players as model "Yoto Player", firmware
  v2.23.5, not Minis. If a Mini is used later, repeat steps 3–5 on it.

## After the test

- Stop the quick tunnel, or delete the NPM proxy host and the Cloudflare DNS record.
- Record the answer in the README ("Verified vs untested").
- If LAN works, consider making the playlists permanent: `/yoto/morning`, `/yoto/bedtime`,
  `/yoto/story`, and `/yoto/announce` with no `?text=`. HA sets the announcement text first:
  ```yaml
  # configuration.yaml
  rest_command:
    yoto_announce:
      url: http://<server-lan-ip>:8790/yoto/announce
      method: POST
      content_type: application/json
      payload: '{"text": {{ text | tojson }}}'
  # then, in a script:  rest_command.yoto_announce (text: "Dinner's ready!")
  #                     media_player.play_media (yoto://card/<announceCardId>/01)
  ```
