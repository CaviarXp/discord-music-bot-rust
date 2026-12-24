# Rust Discord Music Bot

This repository is being built in stages with Rust, Serenity, Poise,
lavalink-rs, Lavalink, and PostgreSQL.

## Current stage: queue and playback commands

The project includes the Docker services and the Rust bot's first complete
playback-command stage:

- Lavalink 4.2.2 as a separate audio service
- A pinned YouTube source snapshot with SABR support and a self-hosted yt-cipher
- YouTube TV-client OAuth for videos that require sign-in
- Spotify track and playlist links matched to YouTube Music / YouTube by artist and title (with optional `music-library/spotify-links.json` overrides)
- DuncteBot's source plugin for optional TikTok support
- PostgreSQL with a persistent volume
- Health checks and an internal Docker network; no service ports are published
- A Serenity + Poise bot connected to Lavalink, with `/play` for a search,
  direct URL, or playlist
- A per-server queue capped at 500 tracks, with `/pause`, `/resume`, `/skip`,
  `/queue`, `/stop`, `/volume`, `/loop`, `/afk`, and `/ping`
- `/loop` choices for the current track, the full queue, or off
- Lavalink track-end handling that advances to the next queued track
- Automatic reload for YouTube live streams that end early with `Finished`
  while still live (stops if the broadcast ends or fails repeatedly)
- Automatic voice disconnect after five minutes with no active or queued tracks,
  unless `/afk` is enabled for that server
- Persistent `/afk` voice-channel settings, restored when the bot container
  restarts using the `bot_state` Docker volume

The bot starts at 10% volume. `/queue` and `/ping` respond only to the
command user. `/ping` shows the Discord response time and gateway heartbeat
latency.

## Spotify links

Paste a Spotify track link (`open.spotify.com/track/...`, `intl-.../track/...`,
`embed/track/...`, or `spotify:track:...`) or playlist link into `/play`:

- For a **track link**, the bot fetches the song title, artist(s), and duration
  from the Spotify Web API when `ENABLE_SPOTIFY=true` is configured, or falls
  back to Spotify's public embed page without credentials.
- For a **playlist link**, set `ENABLE_SPOTIFY=true`, `SPOTIFY_CLIENT_ID`,
  `SPOTIFY_CLIENT_SECRET`, and optionally `SPOTIFY_MARKET` in your private
  `.env`.
- The bot searches YouTube Music (`ytmsearch:`) and YouTube (`ytsearch:`) via
  Lavalink using the title and artist(s), picks the closest match (filtering out
  covers, karaoke, remixes, live versions, slowed/sped-up edits, and streams
  unless requested), and plays the matched YouTube URL.
- Playlist tracks without a confident YouTube match are skipped and reported.
  Single tracks without a confident match return a clickable YouTube search link.

Optionally, explicit track or playlist ID overrides in
`music-library/spotify-links.json` are still honored when present (mounted read
only at `/music`).

## Start Stage 1

1. Start Docker Desktop and wait for the engine to be ready.
2. In this folder, make a private .env file:

       Copy-Item .env.example .env

3. Replace the example Discord token and Lavalink, cipher, and PostgreSQL
   passwords with private values. Keep .env private. `DISCORD_GUILD_ID` is
   optional; setting it registers the commands in that server immediately, while
   leaving it blank registers the command globally.
4. Start the services and wait for their health checks:

       docker compose up -d --build --wait
       docker compose ps

5. If a service is not healthy, inspect its logs:

       docker compose logs --tail=100 bot lavalink yt-cipher postgres

All four services should show healthy. If Docker reports that it cannot
connect to docker_engine, Docker Desktop is not running yet.

To check playback, join a voice channel and run `/play <song name>` or provide
a direct playable-source URL. The bot should join voice and play the first
resolved track at 10% volume. While it plays, run `/play` again; the bot should
add that request to the queue. Try `/queue`, `/skip`, and a playlist URL to
check queue display, advancement, and playlist enqueueing. Run `/afk` while
you are in voice to keep the bot there while idle; run `/afk` again to leave.
Use `/loop` with `current track` to repeat the current song, `queue` to repeat
the playlist, or `off` to return to normal playback. `/stop` also turns looping
off. Loop mode resets when the bot restarts.
With `/afk` enabled, restart the bot container with:

    docker compose restart bot

After it reconnects, it should rejoin the saved voice channel. Without `/afk`,
it should leave five minutes after the queue becomes empty.

To stop the services while keeping the PostgreSQL data volume:

       docker compose down

## Source switches

- ENABLE_YOUTUBE=true enables the YouTube source plugin.
- Spotify links use the local library described above.
- ENABLE_TIKTOK=false leaves TikTok off by default because the upstream plugin
  describes that source as frequently breaking. Set it to true to try it.

Each switch is independent, so an unavailable source does not disable the
others. YouTube playback still depends on YouTube's current access controls and
stream format behavior; the SABR snapshot and cipher server improve coverage
but cannot guarantee every YouTube track. For login-required videos, the first
Lavalink startup will show a YouTube device sign-in code. After signing in,
save the refresh token as `YOUTUBE_OAUTH_REFRESH_TOKEN` in the private `.env`
file. Lavalink reads it on future starts and skips the device flow. Keep the
token private; do not paste it into chat or share Lavalink logs.

For YouTube live streams that stop after ~30 seconds, `youtube-source` also
supports `YOUTUBE_PO_TOKEN` and `YOUTUBE_VISITOR_DATA` in `.env` (applied to
`WEB` and `WEBEMBEDDED` when both are set). Leave both blank to disable, and
recreate `lavalink` with `docker compose up -d --wait lavalink` after editing
`.env`. Keep both values private.

## Build plan

1. Docker Compose and Lavalink configuration
2. Discord voice connection and one-track playback (`/play`)
3. Per-server queues and slash commands (`/play`, `/pause`, `/resume`, `/skip`,
   `/queue`, `/stop`, `/volume`, `/loop`, `/afk`, `/ping`)
4. PostgreSQL persistence and multi-node Lavalink failover
5. Sharding

After each stage, test it before moving to the next one.
