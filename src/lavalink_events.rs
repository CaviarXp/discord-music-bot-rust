use std::{sync::Arc, time::Duration};

use lavalink_rs::{
    client::LavalinkClient,
    model::{
        events::{TrackEnd, TrackEndReason, TrackException, TrackStart, TrackStuck},
        track::{TrackData, TrackLoadData},
        BoxFuture,
    },
};

use crate::{PlaybackLoopMode, SharedState};

const IDLE_DISCONNECT_AFTER: Duration = Duration::from_secs(5 * 60);
const RAPID_RETRY_BACKOFF_STEP: Duration = Duration::from_millis(500);

fn youtube_live_uri(track: &TrackData) -> Option<&str> {
    if !track.info.is_stream || !track.info.source_name.eq_ignore_ascii_case("youtube") {
        return None;
    }
    let uri = track.info.uri.as_deref()?;
    (uri.starts_with("https://") || uri.starts_with("http://")).then_some(uri)
}

pub fn track_start<'a>(
    client: LavalinkClient,
    _session_id: String,
    event: &'a TrackStart,
) -> BoxFuture<'a, ()> {
    Box::pin(async move {
        let uri = event.track.info.uri.as_deref().unwrap_or("");
        tracing::info!(
            guild_id = %event.guild_id,
            title = %event.track.info.title,
            is_stream = event.track.info.is_stream,
            uri,
            "track started"
        );
        if let Ok(shared) = client.data::<SharedState>() {
            let _playback_guard = shared.lock_guild(event.guild_id.0).await;
            if let Some(live_uri) = youtube_live_uri(&event.track) {
                shared
                    .mark_live_track_started(event.guild_id.0, live_uri)
                    .await;
            } else {
                shared.cancel_live_reload(event.guild_id.0).await;
            }
            shared.bump_idle_generation(event.guild_id.0).await;
        }
    })
}

pub fn track_exception<'a>(
    _client: LavalinkClient,
    _session_id: String,
    event: &'a TrackException,
) -> BoxFuture<'a, ()> {
    Box::pin(async move {
        tracing::warn!(
            guild_id = %event.guild_id,
            title = %event.track.info.title,
            is_stream = event.track.info.is_stream,
            uri = event.track.info.uri.as_deref().unwrap_or(""),
            severity = %event.exception.severity,
            message = %event.exception.message,
            cause = %event.exception.cause,
            "track exception"
        );
    })
}

pub fn track_stuck<'a>(
    _client: LavalinkClient,
    _session_id: String,
    event: &'a TrackStuck,
) -> BoxFuture<'a, ()> {
    Box::pin(async move {
        tracing::warn!(
            guild_id = %event.guild_id,
            title = %event.track.info.title,
            is_stream = event.track.info.is_stream,
            uri = event.track.info.uri.as_deref().unwrap_or(""),
            threshold_ms = event.threshold_ms,
            "track stuck"
        );
    })
}

pub fn track_end<'a>(
    client: LavalinkClient,
    _session_id: String,
    event: &'a TrackEnd,
) -> BoxFuture<'a, ()> {
    Box::pin(async move {
        let guild_id = event.guild_id;
        let reason = event.reason.clone();
        tracing::info!(
            guild_id = %guild_id,
            reason = ?reason,
            title = %event.track.info.title,
            is_stream = event.track.info.is_stream,
            uri = event.track.info.uri.as_deref().unwrap_or(""),
            "track ended"
        );
        let default_continue = bool::from(reason.clone());
        let Ok(shared) = client.data::<SharedState>() else {
            if let Some(player) = client.get_player_context(guild_id) {
                let _ = player.finish(default_continue);
            }
            tracing::error!("Lavalink shared state is unavailable; loop handling was skipped");
            return;
        };

        let _playback_guard = shared.lock_guild(guild_id.0).await;
        if reason == TrackEndReason::Finished {
            if let Some(live_uri) = youtube_live_uri(&event.track) {
                if let Some((expected_generation, attempt)) =
                    shared.plan_live_reload(guild_id.0, live_uri).await
                {
                    if let Some(player) = client.get_player_context(guild_id) {
                        if let Err(error) = player.finish(false) {
                            tracing::error!(
                                guild_id = %guild_id,
                                ?error,
                                "failed to pause queue advance while reloading live stream"
                            );
                        }
                        shared.bump_idle_generation(guild_id.0).await;
                        let uri = live_uri.to_owned();
                        let client = client.clone();
                        let shared = Arc::clone(&shared);
                        tokio::spawn(async move {
                            reload_live_stream(
                                client,
                                shared,
                                guild_id,
                                uri,
                                expected_generation,
                                attempt,
                                default_continue,
                            )
                            .await;
                        });
                        return;
                    }
                } else {
                    tracing::warn!(
                        guild_id = %guild_id,
                        uri = live_uri,
                        "stopping live stream auto-reload after repeated rapid ends"
                    );
                }
            } else {
                shared.cancel_live_reload(guild_id.0).await;
            }
        } else {
            shared.cancel_live_reload(guild_id.0).await;
        }

        let loop_mode = shared.playback_loop_mode(guild_id.0).await;
        if let Some(player) = client.get_player_context(guild_id) {
            let should_continue = if reason == TrackEndReason::Finished {
                match loop_mode {
                    PlaybackLoopMode::CurrentTrack => {
                        if let Err(error) = player.get_queue().push_to_front(event.track.clone()) {
                            tracing::error!(guild_id = %guild_id, ?error, "could not requeue current track");
                        }
                        true
                    }
                    PlaybackLoopMode::Queue => {
                        if let Err(error) = player.get_queue().push_to_back(event.track.clone()) {
                            tracing::error!(guild_id = %guild_id, ?error, "could not add finished track to loop queue");
                        }
                        true
                    }
                    PlaybackLoopMode::Off => default_continue,
                }
            } else {
                default_continue
            };
            if let Err(error) = player.finish(should_continue) {
                tracing::error!(
                    guild_id = %guild_id,
                    ?error,
                    "failed to advance the Lavalink queue after track end"
                );
            }
        }

        let generation = shared.bump_idle_generation(guild_id.0).await;
        schedule_idle_disconnect(client, shared, guild_id, generation);
    })
}

async fn reload_live_stream(
    client: LavalinkClient,
    shared: Arc<SharedState>,
    guild_id: lavalink_rs::model::GuildId,
    uri: String,
    expected_generation: u64,
    attempt: u32,
    default_continue: bool,
) {
    if attempt > 0 {
        tokio::time::sleep(RAPID_RETRY_BACKOFF_STEP.saturating_mul(attempt)).await;
    }

    let reloaded = match client.load_tracks(guild_id, &uri).await {
        Ok(loaded) => match loaded.data {
            Some(TrackLoadData::Track(track)) if track.info.is_stream => Some(track),
            Some(TrackLoadData::Track(_)) => {
                tracing::info!(
                    guild_id = %guild_id,
                    uri,
                    "live stream appears to have ended; not auto-reloading"
                );
                None
            }
            other => {
                tracing::warn!(
                    guild_id = %guild_id,
                    uri,
                    has_data = other.is_some(),
                    "could not reload live stream as an active stream"
                );
                None
            }
        },
        Err(error) => {
            tracing::warn!(
                guild_id = %guild_id,
                uri,
                ?error,
                "failed to reload live stream from Lavalink"
            );
            None
        }
    };

    let _guard = shared.lock_guild(guild_id.0).await;
    if shared.live_generation(guild_id.0).await != expected_generation {
        return;
    }
    let Some(player) = client.get_player_context(guild_id) else {
        shared.cancel_live_reload(guild_id.0).await;
        return;
    };

    if let Some(track) = reloaded {
        match player.play(&track).await {
            Ok(_) => {
                shared.bump_idle_generation(guild_id.0).await;
                tracing::info!(
                    guild_id = %guild_id,
                    uri,
                    attempt,
                    "reloaded YouTube live stream"
                );
                return;
            }
            Err(error) => {
                tracing::warn!(
                    guild_id = %guild_id,
                    uri,
                    ?error,
                    "Lavalink failed to restart reloaded live stream"
                );
            }
        }
    }

    shared.cancel_live_reload(guild_id.0).await;
    if let Err(error) = player.finish(default_continue) {
        tracing::error!(
            guild_id = %guild_id,
            ?error,
            "failed to advance the Lavalink queue after live reload ended"
        );
    }
    let generation = shared.bump_idle_generation(guild_id.0).await;
    schedule_idle_disconnect(client, shared, guild_id, generation);
}

fn schedule_idle_disconnect(
    client: LavalinkClient,
    shared: Arc<SharedState>,
    guild_id: lavalink_rs::model::GuildId,
    generation: u64,
) {
    tokio::spawn(async move {
        tokio::time::sleep(IDLE_DISCONNECT_AFTER).await;
        let _guard = shared.lock_guild(guild_id.0).await;
        if shared.idle_generation(guild_id.0).await != generation {
            return;
        }

        let Some(player) = client.get_player_context(guild_id) else {
            return;
        };
        let state = match player.get_player().await {
            Ok(state) => state,
            Err(error) => {
                tracing::debug!(guild_id = %guild_id, ?error, "could not inspect idle Lavalink player");
                return;
            }
        };
        let queued = match player.get_queue().get_count().await {
            Ok(queued) => queued,
            Err(error) => {
                tracing::debug!(guild_id = %guild_id, ?error, "could not inspect idle Lavalink queue");
                return;
            }
        };

        if state.track.is_some() || queued > 0 || shared.afk_channel(guild_id.0).await.is_some() {
            return;
        }

        shared
            .set_playback_loop_mode(guild_id.0, PlaybackLoopMode::Off)
            .await;

        let voice_update = serde_json::json!({
            "op": 4,
            "d": {
                "guild_id": guild_id.to_string(),
                "channel_id": null,
                "self_mute": false,
                "self_deaf": false,
            }
        });
        shared
            .serenity_context
            .shard
            .websocket_message(tungstenite::Message::Text(voice_update.to_string()));
        if let Err(error) = client.delete_player(guild_id).await {
            tracing::warn!(guild_id = %guild_id, ?error, "failed to delete idle Lavalink player");
        }
        tracing::info!(guild_id = %guild_id, "disconnected after five idle minutes");
    });
}

#[cfg(test)]
mod tests {
    use lavalink_rs::model::track::TrackInfo;

    use super::*;

    fn track(source: &str, is_stream: bool, uri: Option<&str>) -> TrackData {
        TrackData {
            info: TrackInfo {
                source_name: source.to_owned(),
                is_stream,
                uri: uri.map(str::to_owned),
                ..Default::default()
            },
            ..Default::default()
        }
    }

    #[test]
    fn matches_only_youtube_live_http_urls() {
        let live = track(
            "youtube",
            true,
            Some("https://www.youtube.com/watch?v=d7bFb3RpvSw"),
        );
        assert_eq!(
            youtube_live_uri(&live),
            Some("https://www.youtube.com/watch?v=d7bFb3RpvSw")
        );

        let vod = track(
            "youtube",
            false,
            Some("https://www.youtube.com/watch?v=dEeYiUu5Wsw"),
        );
        assert!(youtube_live_uri(&vod).is_none());

        let other_live = track("http", true, Some("https://example.com/stream.mp3"));
        assert!(youtube_live_uri(&other_live).is_none());
    }
}
