use anyhow::Result;
use poise::serenity_prelude::{CreateEmbed, CreateEmbedFooter};

use crate::{
    commands::{format_track, guild_play_lock},
    CommandContext, Error, PlaybackLoopMode,
};

#[derive(Debug, poise::ChoiceParameter)]
pub(crate) enum LoopModeChoice {
    #[name = "current track"]
    CurrentTrack,
    #[name = "queue"]
    Queue,
    #[name = "off"]
    Off,
}

/// Set playback to loop the current track, the queue, or nothing.
#[poise::command(slash_command, rename = "loop")]
pub async fn music_loop(ctx: CommandContext<'_>, mode: LoopModeChoice) -> Result<(), Error> {
    ctx.defer().await?;
    let Some(guild_id) = ctx.guild_id() else {
        ctx.say("This command only works in a server.").await?;
        return Ok(());
    };
    let _guard = guild_play_lock(ctx.data(), guild_id).await;

    let mode = match mode {
        LoopModeChoice::CurrentTrack => PlaybackLoopMode::CurrentTrack,
        LoopModeChoice::Queue => PlaybackLoopMode::Queue,
        LoopModeChoice::Off => PlaybackLoopMode::Off,
    };

    if mode != PlaybackLoopMode::Off {
        let Some(player) = ctx.data().lavalink.get_player_context(guild_id) else {
            ctx.say("Start a track before enabling loop.").await?;
            return Ok(());
        };
        if player.get_player().await?.track.is_none() {
            ctx.say("Start a track before enabling loop.").await?;
            return Ok(());
        }
    }

    ctx.data()
        .shared
        .set_playback_loop_mode(guild_id.into(), mode)
        .await;
    let description = match mode {
        PlaybackLoopMode::CurrentTrack => "Current track",
        PlaybackLoopMode::Queue => "Queue",
        PlaybackLoopMode::Off => "Off",
    };
    ctx.send(status_embed("Loop", description, false)).await?;
    Ok(())
}

#[poise::command(slash_command)]
pub async fn pause(ctx: CommandContext<'_>) -> Result<(), Error> {
    ctx.defer().await?;
    let Some(guild_id) = ctx.guild_id() else {
        ctx.say("This command only works in a server.").await?;
        return Ok(());
    };
    let _guard = guild_play_lock(ctx.data(), guild_id).await;
    let Some(player) = ctx.data().lavalink.get_player_context(guild_id) else {
        ctx.say("Nothing is playing.").await?;
        return Ok(());
    };
    player.set_pause(true).await?;
    ctx.send(status_embed("Paused", "Playback is paused.", false))
        .await?;
    Ok(())
}

#[poise::command(slash_command)]
pub async fn resume(ctx: CommandContext<'_>) -> Result<(), Error> {
    ctx.defer().await?;
    let Some(guild_id) = ctx.guild_id() else {
        ctx.say("This command only works in a server.").await?;
        return Ok(());
    };
    let _guard = guild_play_lock(ctx.data(), guild_id).await;
    let Some(player) = ctx.data().lavalink.get_player_context(guild_id) else {
        ctx.say("Nothing is playing.").await?;
        return Ok(());
    };
    player.set_pause(false).await?;
    ctx.send(status_embed("Resumed", "Playback resumed.", false))
        .await?;
    Ok(())
}

#[poise::command(slash_command)]
pub async fn skip(ctx: CommandContext<'_>) -> Result<(), Error> {
    ctx.defer().await?;
    let Some(guild_id) = ctx.guild_id() else {
        ctx.say("This command only works in a server.").await?;
        return Ok(());
    };
    let _guard = guild_play_lock(ctx.data(), guild_id).await;
    let Some(player) = ctx.data().lavalink.get_player_context(guild_id) else {
        ctx.say("Nothing is playing.").await?;
        return Ok(());
    };
    let state = player.get_player().await?;
    if state.track.is_none() {
        ctx.say("Nothing is playing.").await?;
        return Ok(());
    }
    ctx.data().shared.cancel_live_reload(guild_id.into()).await;
    player.skip()?;
    ctx.send(status_embed("Skipped", "Skipped to the next track.", false))
        .await?;
    Ok(())
}

#[poise::command(slash_command)]
pub async fn queue(ctx: CommandContext<'_>) -> Result<(), Error> {
    ctx.defer_ephemeral().await?;
    let Some(guild_id) = ctx.guild_id() else {
        ctx.say("This command only works in a server.").await?;
        return Ok(());
    };
    let _guard = guild_play_lock(ctx.data(), guild_id).await;
    let Some(player) = ctx.data().lavalink.get_player_context(guild_id) else {
        ctx.say("Nothing is playing or queued.").await?;
        return Ok(());
    };

    let state = player.get_player().await?;
    let waiting = player.get_queue().get_queue().await?;
    if state.track.is_none() && waiting.is_empty() {
        ctx.say("Nothing is playing or queued.").await?;
        return Ok(());
    }

    let mut embed = CreateEmbed::new().title("Music queue");
    if let Some(track) = state.track.as_ref() {
        embed = embed.field("Now playing", format_track(track), false);
    }
    if waiting.is_empty() {
        embed = embed.field("Up next", "The queue is empty.", false);
    } else {
        let lines = waiting
            .iter()
            .take(10)
            .enumerate()
            .map(|(index, queued)| {
                format!(
                    "{}. {}",
                    index + 1,
                    format_track(&queued.track).replace('\n', " · ")
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        embed = embed.field("Up next", lines, false);
        if waiting.len() > 10 {
            embed = embed.footer(CreateEmbedFooter::new(format!(
                "Showing 10 of {} queued tracks",
                waiting.len()
            )));
        }
    }

    ctx.send(poise::CreateReply::default().embed(embed).ephemeral(true))
        .await?;
    Ok(())
}

#[poise::command(slash_command)]
pub async fn stop(ctx: CommandContext<'_>) -> Result<(), Error> {
    ctx.defer().await?;
    let Some(guild_id) = ctx.guild_id() else {
        ctx.say("This command only works in a server.").await?;
        return Ok(());
    };
    let _guard = guild_play_lock(ctx.data(), guild_id).await;
    ctx.data()
        .shared
        .set_playback_loop_mode(guild_id.into(), PlaybackLoopMode::Off)
        .await;
    ctx.data().shared.cancel_live_reload(guild_id.into()).await;
    let Some(player) = ctx.data().lavalink.get_player_context(guild_id) else {
        ctx.say("Nothing is playing.").await?;
        return Ok(());
    };
    player.get_queue().clear()?;
    player.stop_now().await?;
    ctx.send(status_embed("Stopped", "Playback stopped.", false))
        .await?;
    Ok(())
}

#[poise::command(slash_command)]
pub async fn volume(
    ctx: CommandContext<'_>,
    #[description = "Volume percentage from 0 to 100; omit to show the current volume"]
    percent: Option<u16>,
) -> Result<(), Error> {
    ctx.defer().await?;
    let Some(guild_id) = ctx.guild_id() else {
        ctx.say("This command only works in a server.").await?;
        return Ok(());
    };
    let _guard = guild_play_lock(ctx.data(), guild_id).await;
    let Some(player) = ctx.data().lavalink.get_player_context(guild_id) else {
        ctx.say("Nothing is playing.").await?;
        return Ok(());
    };

    let value = match percent {
        Some(percent) if percent <= 100 => {
            player.set_volume(percent).await?;
            percent
        }
        Some(_) => {
            ctx.say("Choose a volume from 0 to 100%.").await?;
            return Ok(());
        }
        None => player.get_player().await?.volume,
    };

    ctx.send(status_embed(
        "Volume",
        &format!("Volume is {value}% (10% when a new player starts)."),
        false,
    ))
    .await?;
    Ok(())
}

fn status_embed(title: &str, description: &str, ephemeral: bool) -> poise::CreateReply {
    poise::CreateReply::default()
        .embed(CreateEmbed::new().title(title).description(description))
        .ephemeral(ephemeral)
}
