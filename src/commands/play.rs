use std::time::Duration;

use anyhow::Result;
use lavalink_rs::model::track::TrackLoadData;
use poise::serenity_prelude::CreateEmbed;

use crate::{commands::guild_play_lock, spotify, CommandContext, Error};

const MAX_TRACKS_PER_PLAYER: usize = 500;

#[poise::command(slash_command)]
pub async fn play(
    ctx: CommandContext<'_>,
    #[description = "A song name, playlist, or direct track URL"] query: String,
) -> Result<(), Error> {
    ctx.defer().await?;

    let Some(guild_id) = ctx.guild_id() else {
        ctx.say("Use `/play` in a server where I can join a voice channel.")
            .await?;
        return Ok(());
    };

    let channel_id = {
        let guild = ctx.serenity_context().cache.guild(guild_id);
        guild
            .as_ref()
            .and_then(|guild| guild.voice_states.get(&ctx.author().id))
            .and_then(|voice_state| voice_state.channel_id)
    };
    let Some(channel_id) = channel_id else {
        ctx.say("Join a voice channel first, then run `/play` again.")
            .await?;
        return Ok(());
    };

    let spotify_link = match spotify::parse_link(&query) {
        Ok(link) => link,
        Err(message) => {
            ctx.say(message).await?;
            return Ok(());
        }
    };
    let (mut tracks, playlist_title, skipped) = if let Some(link) = spotify_link {
        match spotify::resolve(
            &ctx.data().lavalink,
            &ctx.data().http_client,
            ctx.data().spotify_catalog.as_ref(),
            guild_id,
            link,
            MAX_TRACKS_PER_PLAYER,
        )
        .await
        {
            Ok(resolved) => (resolved.tracks, resolved.playlist_title, resolved.skipped),
            Err(message) => {
                ctx.say(message).await?;
                return Ok(());
            }
        }
    } else {
        let query = query.trim();
        let identifier = if query.starts_with("https://") || query.starts_with("http://") {
            query.to_owned()
        } else {
            format!("ytsearch:{query}")
        };
        let loaded = match ctx.data().lavalink.load_tracks(guild_id, &identifier).await {
            Ok(loaded) => loaded,
            Err(error) => {
                tracing::warn!(?error, "Lavalink failed to resolve a play request");
                ctx.say("Could not resolve that song. Try a more specific title or a direct link.")
                    .await?;
                return Ok(());
            }
        };
        match loaded.data {
            Some(TrackLoadData::Track(track)) => (vec![track], None, 0),
            Some(TrackLoadData::Playlist(playlist)) => {
                (playlist.tracks, Some(playlist.info.name), 0)
            }
            Some(TrackLoadData::Search(tracks)) => (tracks.into_iter().take(1).collect(), None, 0),
            Some(TrackLoadData::Error(error)) => {
                tracing::warn!(?error, "Lavalink returned a track load error");
                (Vec::new(), None, 0)
            }
            None => (Vec::new(), None, 0),
        }
    };

    if tracks.is_empty() {
        ctx.say("No playable result was found. Try another title or link.")
            .await?;
        return Ok(());
    }

    let _playback_guard = guild_play_lock(ctx.data(), guild_id).await;
    let existing_player = ctx.data().lavalink.get_player_context(guild_id);

    if let Some(player) = existing_player {
        let state = match player.get_player().await {
            Ok(state) => state,
            Err(error) => {
                tracing::warn!(?error, "could not inspect the Lavalink player");
                ctx.say("I could not check the current player. Try `/play` again.")
                    .await?;
                return Ok(());
            }
        };
        let waiting = match player.get_queue().get_count().await {
            Ok(waiting) => waiting,
            Err(error) => {
                tracing::warn!(?error, "could not inspect the Lavalink queue");
                ctx.say("I could not check the queue. Try `/play` again.")
                    .await?;
                return Ok(());
            }
        };

        let has_current_track = state.track.is_some();
        let current_count = if has_current_track { 1 } else { 0 };
        let already_in_player = waiting + current_count;
        let room = MAX_TRACKS_PER_PLAYER.saturating_sub(already_in_player);
        tracks.truncate(room);
        if tracks.is_empty() {
            ctx.say(format!(
                "The queue is full ({MAX_TRACKS_PER_PLAYER} tracks). Wait for a track to finish before adding more."
            ))
            .await?;
            return Ok(());
        }

        if has_current_track || waiting > 0 {
            let first_position = waiting + 1;
            let added = tracks.len();
            let summary = format_track(&tracks[0]);
            for track in tracks {
                if let Err(error) = player.queue(track) {
                    tracing::error!(?error, "failed to add a track to the Lavalink queue");
                    ctx.say("I could not add every track to the queue. Check the bot console.")
                        .await?;
                    return Ok(());
                }
            }
            ctx.data()
                .shared
                .bump_idle_generation(guild_id.into())
                .await;
            let mut embed = CreateEmbed::new()
                .title(format!("Added to Queue #{first_position}"))
                .description(summary);
            if added > 1 {
                embed = embed.field(
                    "Playlist",
                    format!("Also added {} more track(s).", added - 1),
                    false,
                );
            }
            if skipped > 0 {
                embed = embed.field(
                    "Skipped",
                    format!("Skipped {skipped} unmatched track(s)."),
                    false,
                );
            }
            ctx.send(poise::CreateReply::default().embed(embed)).await?;
            return Ok(());
        }

        start_tracks(
            &ctx,
            guild_id,
            &player,
            tracks,
            playlist_title.as_deref(),
            skipped,
        )
        .await?;
        return Ok(());
    }

    let voice_update = serde_json::json!({
        "op": 4,
        "d": {
            "guild_id": guild_id.to_string(),
            "channel_id": channel_id.to_string(),
            "self_mute": false,
            "self_deaf": true,
        }
    });
    ctx.serenity_context()
        .shard
        .websocket_message(tungstenite::Message::Text(voice_update.to_string()));

    let connection_info = match ctx
        .data()
        .lavalink
        .get_connection_info(guild_id, Duration::from_secs(20))
        .await
    {
        Ok(connection_info) => connection_info,
        Err(error) => {
            tracing::warn!(
                ?error,
                "timed out waiting for Discord voice connection data"
            );
            ctx.say("I could not finish joining voice. Check the bot's voice permissions and try again.")
                .await?;
            return Ok(());
        }
    };

    let player = match ctx
        .data()
        .lavalink
        .create_player_context(guild_id, connection_info)
        .await
    {
        Ok(player) => player,
        Err(error) => {
            tracing::error!(?error, "failed to create Lavalink player");
            ctx.say("Lavalink could not create a player. Check the bot console and try again.")
                .await?;
            return Ok(());
        }
    };

    start_tracks(
        &ctx,
        guild_id,
        &player,
        tracks,
        playlist_title.as_deref(),
        skipped,
    )
    .await?;
    Ok(())
}

async fn start_tracks(
    ctx: &CommandContext<'_>,
    guild_id: poise::serenity_prelude::GuildId,
    player: &lavalink_rs::player_context::PlayerContext,
    mut tracks: Vec<lavalink_rs::model::track::TrackData>,
    playlist_title: Option<&str>,
    skipped: usize,
) -> Result<(), Error> {
    tracks.truncate(MAX_TRACKS_PER_PLAYER);
    let queued_count = tracks.len().saturating_sub(1);
    let first_track = tracks.remove(0);

    for track in tracks {
        if let Err(error) = player.queue(track) {
            tracing::error!(
                ?error,
                "failed to add a playlist track to the Lavalink queue"
            );
            let _ = player.get_queue().clear();
            let _ = ctx.data().lavalink.delete_player(guild_id).await;
            ctx.say("Lavalink could not queue this playlist. The partial queue was cleared.")
                .await?;
            return Ok(());
        }
    }

    ctx.data().shared.cancel_live_reload(guild_id.into()).await;
    if let Err(error) = player.play(&first_track).await {
        tracing::error!(?error, "Lavalink failed to start the resolved track");
        let _ = player.get_queue().clear();
        let _ = ctx.data().lavalink.delete_player(guild_id).await;
        ctx.say("Lavalink could not start this track. Try another title or link.")
            .await?;
        return Ok(());
    }
    ctx.data()
        .shared
        .bump_idle_generation(guild_id.into())
        .await;

    if let Err(error) = player.set_volume(10).await {
        tracing::warn!(?error, "could not apply the initial 10% volume");
    }

    let mut description = format_track(&first_track);
    if let Some(name) = playlist_title {
        description.push_str(&format!("\nPlaylist: {name}"));
    }
    if queued_count > 0 {
        description.push_str(&format!(
            "\nAdded {queued_count} more track(s) to the queue."
        ));
    }
    if skipped > 0 {
        description.push_str(&format!("\nSkipped {skipped} unmatched track(s)."));
    }

    let mut embed = CreateEmbed::new()
        .title("Now playing")
        .description(description);
    if let Some(artwork_url) = first_track.info.artwork_url {
        embed = embed.thumbnail(artwork_url);
    }
    ctx.send(poise::CreateReply::default().embed(embed)).await?;
    Ok(())
}

pub(crate) fn format_track(track: &lavalink_rs::model::track::TrackData) -> String {
    let title = &track.info.title;
    let linked_title = match track.info.uri.as_deref() {
        Some(uri) if uri.starts_with("https://") || uri.starts_with("http://") => {
            format!("[{title}]({uri})")
        }
        _ => title.clone(),
    };
    format!(
        "{linked_title}\n- {}",
        format_duration(track.info.length, track.info.is_stream)
    )
}

fn format_duration(length_ms: u64, is_stream: bool) -> String {
    if is_stream {
        return "Live".to_owned();
    }
    if length_ms == 0 {
        return "Unknown length".to_owned();
    }
    let total_seconds = length_ms / 1_000;
    format!("{}m : {:02}s", total_seconds / 60, total_seconds % 60)
}
