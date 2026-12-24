use anyhow::Result;
use poise::serenity_prelude as serenity;

use crate::{Data, Error};

pub async fn handle(
    framework: poise::FrameworkContext<'_, Data, Error>,
    event: &serenity::FullEvent,
) -> Result<()> {
    let lavalink = &framework.user_data.lavalink;

    match event {
        serenity::FullEvent::VoiceServerUpdate { event } => {
            if let Some(guild_id) = event.guild_id {
                lavalink.handle_voice_server_update(
                    guild_id,
                    event.token.clone(),
                    event.endpoint.clone(),
                );
            }
        }
        serenity::FullEvent::VoiceStateUpdate { new, .. } => {
            if let Some(guild_id) = new.guild_id {
                lavalink.handle_voice_state_update(
                    guild_id,
                    new.channel_id,
                    new.user_id,
                    new.session_id.clone(),
                );
            }
        }
        _ => {}
    }

    Ok(())
}
