use std::time::Duration;

use anyhow::Result;
use poise::serenity_prelude::CreateEmbed;

use crate::{
    commands::guild_play_lock, send_voice_state_update, CommandContext, Error, PlaybackLoopMode,
};

#[poise::command(slash_command)]
pub async fn afk(ctx: CommandContext<'_>) -> Result<(), Error> {
    ctx.defer().await?;
    let Some(guild_id) = ctx.guild_id() else {
        ctx.say("This command only works in a server.").await?;
        return Ok(());
    };
    let guild_key: u64 = guild_id.into();
    let _guard = guild_play_lock(ctx.data(), guild_id).await;

    if ctx.data().shared.afk_channel(guild_key).await.is_some() {
        ctx.data().shared.set_afk_channel(guild_key, None).await?;
        ctx.data()
            .shared
            .set_playback_loop_mode(guild_key, PlaybackLoopMode::Off)
            .await;
        ctx.data().shared.cancel_live_reload(guild_key).await;
        send_voice_state_update(ctx.serenity_context(), guild_key, None);
        if let Some(player) = ctx.data().lavalink.get_player_context(guild_id) {
            let _ = player.get_queue().clear();
            if let Err(error) = ctx.data().lavalink.delete_player(guild_id).await {
                tracing::warn!(guild_id = %guild_id, ?error, "could not delete the AFK player");
            }
        }
        ctx.data().shared.bump_idle_generation(guild_key).await;
        ctx.send(status_embed(
            "AFK disabled",
            "I left the voice channel and cleared the saved AFK channel.",
        ))
        .await?;
        return Ok(());
    }

    let channel_id = {
        let guild = ctx.serenity_context().cache.guild(guild_id);
        guild
            .as_ref()
            .and_then(|guild| guild.voice_states.get(&ctx.author().id))
            .and_then(|voice_state| voice_state.channel_id)
    };
    let Some(channel_id) = channel_id else {
        ctx.say("Join a voice channel first, then run `/afk` again.")
            .await?;
        return Ok(());
    };
    let channel_key: u64 = channel_id.into();

    ctx.data()
        .shared
        .set_afk_channel(guild_key, Some(channel_key))
        .await?;
    send_voice_state_update(ctx.serenity_context(), guild_key, Some(channel_key));

    if ctx.data().lavalink.get_player_context(guild_id).is_none() {
        let connection_info = ctx
            .data()
            .lavalink
            .get_connection_info(guild_id, Duration::from_secs(20))
            .await;
        let connection_info = match connection_info {
            Ok(connection_info) => connection_info,
            Err(error) => {
                tracing::warn!(guild_id = %guild_id, ?error, "AFK voice connection did not complete");
                let _ = ctx.data().shared.set_afk_channel(guild_key, None).await;
                send_voice_state_update(ctx.serenity_context(), guild_key, None);
                ctx.say("I could not join voice. Check my voice permissions and try `/afk` again.")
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
                tracing::warn!(guild_id = %guild_id, ?error, "could not create the AFK Lavalink player");
                let _ = ctx.data().shared.set_afk_channel(guild_key, None).await;
                send_voice_state_update(ctx.serenity_context(), guild_key, None);
                ctx.say("I could not stay connected to voice. Check the bot console and try `/afk` again.")
                    .await?;
                return Ok(());
            }
        };
        if let Err(error) = player.set_volume(10).await {
            tracing::warn!(guild_id = %guild_id, ?error, "could not set AFK player volume to the 10% default");
        }
    }

    ctx.data().shared.bump_idle_generation(guild_key).await;
    ctx.send(status_embed(
        "AFK enabled",
        &format!(
        "I’ll stay in <#{channel_key}> while idle and rejoin it after a bot restart. Run `/afk` again to leave."
        ),
    ))
    .await?;
    Ok(())
}

fn status_embed(title: &str, description: &str) -> poise::CreateReply {
    poise::CreateReply::default().embed(CreateEmbed::new().title(title).description(description))
}
