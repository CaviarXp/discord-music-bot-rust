use std::time::Instant;

use poise::serenity_prelude::CreateEmbed;

use crate::{CommandContext, Error};

/// Show the bot response time and Discord gateway latency.
#[poise::command(slash_command)]
pub async fn ping(ctx: CommandContext<'_>) -> Result<(), Error> {
    let started = Instant::now();
    ctx.defer_ephemeral().await?;
    let response_ms = started.elapsed().as_millis();
    let gateway = ctx.ping().await;
    let gateway_text = if gateway.is_zero() {
        "Waiting for a heartbeat".to_owned()
    } else {
        format!("{} ms", gateway.as_millis())
    };

    let embed = CreateEmbed::new()
        .title("Ping")
        .field("Bot response", format!("{response_ms} ms"), true)
        .field("Discord gateway", gateway_text, true);
    ctx.send(poise::CreateReply::default().embed(embed).ephemeral(true))
        .await?;
    Ok(())
}
