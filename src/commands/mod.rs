mod afk;
mod controls;
mod ping;
mod play;

use poise::serenity_prelude::GuildId;

use crate::Data;

pub use afk::afk;
pub use controls::{music_loop, pause, queue, resume, skip, stop, volume};
pub use ping::ping;
pub(crate) use play::format_track;
pub use play::play;

pub(crate) async fn guild_play_lock(
    data: &Data,
    guild_id: GuildId,
) -> tokio::sync::OwnedMutexGuard<()> {
    data.shared.lock_guild(guild_id.into()).await
}
