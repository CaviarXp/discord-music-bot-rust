mod commands;
mod events;
mod lavalink_events;
mod matching;
mod spotify;
mod spotify_catalog;

use std::{
    collections::HashMap,
    env,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Context as _, Result};
use lavalink_rs::{
    client::LavalinkClient,
    model::{client::NodeDistributionStrategy, events::Events},
    node::NodeBuilder,
};
use poise::serenity_prelude as serenity;
use tracing_subscriber::EnvFilter;

pub type Error = anyhow::Error;
pub type CommandContext<'a> = poise::Context<'a, Data, Error>;

pub struct Data {
    pub lavalink: LavalinkClient,
    pub http_client: reqwest::Client,
    pub shared: Arc<SharedState>,
    pub spotify_catalog: Option<spotify_catalog::SpotifyCatalog>,
}

pub struct SharedState {
    pub serenity_context: serenity::Context,
    playback_locks: tokio::sync::Mutex<HashMap<u64, Arc<tokio::sync::Mutex<()>>>>,
    idle_generations: tokio::sync::Mutex<HashMap<u64, u64>>,
    live_states: tokio::sync::Mutex<HashMap<u64, LiveGuildState>>,
    loop_modes: tokio::sync::Mutex<HashMap<u64, PlaybackLoopMode>>,
    afk_channels: tokio::sync::Mutex<HashMap<u64, u64>>,
    afk_save_lock: tokio::sync::Mutex<()>,
    afk_state_path: PathBuf,
}

const MIN_STABLE_LIVE_DURATION: Duration = Duration::from_secs(10);
const MAX_RAPID_LIVE_RETRIES: u32 = 3;

#[derive(Default)]
struct LiveGuildState {
    generation: u64,
    uri: Option<String>,
    started_at: Option<Instant>,
    rapid_retries: u32,
}

impl LiveGuildState {
    fn mark_started(&mut self, uri: &str, now: Instant) {
        if self.uri.as_deref() == Some(uri) {
            self.started_at = Some(now);
        } else {
            self.generation = self.generation.wrapping_add(1);
            self.uri = Some(uri.to_owned());
            self.started_at = Some(now);
            self.rapid_retries = 0;
        }
    }

    fn cancel(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.uri = None;
        self.started_at = None;
        self.rapid_retries = 0;
    }

    fn plan_reload(&mut self, uri: &str, now: Instant) -> Option<(u64, u32)> {
        let same_uri = self.uri.as_deref() == Some(uri);
        if same_uri {
            if let Some(started_at) = self.started_at {
                if now.saturating_duration_since(started_at) >= MIN_STABLE_LIVE_DURATION {
                    self.rapid_retries = 0;
                } else {
                    self.rapid_retries = self.rapid_retries.saturating_add(1);
                }
            } else {
                self.rapid_retries = self.rapid_retries.saturating_add(1);
            }
        } else {
            self.uri = Some(uri.to_owned());
            self.rapid_retries = 0;
        }

        if self.rapid_retries > MAX_RAPID_LIVE_RETRIES {
            self.cancel();
            return None;
        }

        self.started_at = None;
        self.generation = self.generation.wrapping_add(1);
        Some((self.generation, self.rapid_retries))
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum PlaybackLoopMode {
    #[default]
    Off,
    CurrentTrack,
    Queue,
}

impl SharedState {
    fn new(
        serenity_context: serenity::Context,
        afk_channels: HashMap<u64, u64>,
        afk_state_path: PathBuf,
    ) -> Self {
        Self {
            serenity_context,
            playback_locks: tokio::sync::Mutex::new(HashMap::new()),
            idle_generations: tokio::sync::Mutex::new(HashMap::new()),
            live_states: tokio::sync::Mutex::new(HashMap::new()),
            loop_modes: tokio::sync::Mutex::new(HashMap::new()),
            afk_channels: tokio::sync::Mutex::new(afk_channels),
            afk_save_lock: tokio::sync::Mutex::new(()),
            afk_state_path,
        }
    }

    pub(crate) async fn lock_guild(&self, guild_id: u64) -> tokio::sync::OwnedMutexGuard<()> {
        let lock = {
            let mut locks = self.playback_locks.lock().await;
            Arc::clone(
                locks
                    .entry(guild_id)
                    .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))),
            )
        };
        lock.lock_owned().await
    }

    pub(crate) async fn bump_idle_generation(&self, guild_id: u64) -> u64 {
        let mut generations = self.idle_generations.lock().await;
        let generation = generations.entry(guild_id).or_default();
        *generation = generation.wrapping_add(1);
        *generation
    }

    pub(crate) async fn idle_generation(&self, guild_id: u64) -> u64 {
        self.idle_generations
            .lock()
            .await
            .get(&guild_id)
            .copied()
            .unwrap_or_default()
    }

    pub(crate) async fn mark_live_track_started(&self, guild_id: u64, uri: &str) {
        self.live_states
            .lock()
            .await
            .entry(guild_id)
            .or_default()
            .mark_started(uri, Instant::now());
    }

    pub(crate) async fn cancel_live_reload(&self, guild_id: u64) {
        self.live_states
            .lock()
            .await
            .entry(guild_id)
            .or_default()
            .cancel();
    }

    pub(crate) async fn plan_live_reload(&self, guild_id: u64, uri: &str) -> Option<(u64, u32)> {
        self.live_states
            .lock()
            .await
            .entry(guild_id)
            .or_default()
            .plan_reload(uri, Instant::now())
    }

    pub(crate) async fn live_generation(&self, guild_id: u64) -> u64 {
        self.live_states
            .lock()
            .await
            .get(&guild_id)
            .map(|state| state.generation)
            .unwrap_or_default()
    }

    pub(crate) async fn playback_loop_mode(&self, guild_id: u64) -> PlaybackLoopMode {
        self.loop_modes
            .lock()
            .await
            .get(&guild_id)
            .copied()
            .unwrap_or_default()
    }

    pub(crate) async fn set_playback_loop_mode(&self, guild_id: u64, mode: PlaybackLoopMode) {
        let mut modes = self.loop_modes.lock().await;
        if mode == PlaybackLoopMode::Off {
            modes.remove(&guild_id);
        } else {
            modes.insert(guild_id, mode);
        }
    }

    pub(crate) async fn afk_channel(&self, guild_id: u64) -> Option<u64> {
        self.afk_channels.lock().await.get(&guild_id).copied()
    }

    pub(crate) async fn saved_afk_channels(&self) -> Vec<(u64, u64)> {
        self.afk_channels
            .lock()
            .await
            .iter()
            .map(|(&guild_id, &channel_id)| (guild_id, channel_id))
            .collect()
    }

    pub(crate) async fn set_afk_channel(
        &self,
        guild_id: u64,
        channel_id: Option<u64>,
    ) -> Result<()> {
        let _save_guard = self.afk_save_lock.lock().await;
        let mut updated = self.afk_channels.lock().await.clone();
        match channel_id {
            Some(channel_id) => {
                updated.insert(guild_id, channel_id);
            }
            None => {
                updated.remove(&guild_id);
            }
        }

        let contents = serde_json::to_vec(&updated)?;
        if let Some(parent) = self.afk_state_path.parent() {
            if !parent.as_os_str().is_empty() {
                tokio::fs::create_dir_all(parent).await?;
            }
        }
        let temporary_path = self.afk_state_path.with_extension("json.tmp");
        tokio::fs::write(&temporary_path, contents).await?;
        tokio::fs::rename(&temporary_path, &self.afk_state_path).await?;
        *self.afk_channels.lock().await = updated;
        Ok(())
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    dotenvy::dotenv().ok();
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let token = env::var("DISCORD_TOKEN").context("DISCORD_TOKEN is missing")?;
    let framework = poise::Framework::builder()
        .options(poise::FrameworkOptions {
            commands: vec![
                commands::afk(),
                commands::music_loop(),
                commands::ping(),
                commands::play(),
                commands::pause(),
                commands::resume(),
                commands::skip(),
                commands::queue(),
                commands::stop(),
                commands::volume(),
            ],
            event_handler: |framework, event| Box::pin(events::handle(framework, event)),
            ..Default::default()
        })
        .setup(move |ctx, ready, framework| {
            Box::pin(async move {
                let host = env::var("LAVALINK_HOST").unwrap_or_else(|_| "lavalink".to_owned());
                let port = env::var("LAVALINK_PORT").unwrap_or_else(|_| "2333".to_owned());
                let password =
                    env::var("LAVALINK_PASSWORD").context("LAVALINK_PASSWORD is missing")?;

                let node = NodeBuilder {
                    hostname: format!("{host}:{port}"),
                    password,
                    user_id: ready.user.id.into(),
                    ..Default::default()
                };
                let afk_state_path = PathBuf::from(
                    env::var("AFK_STATE_PATH").unwrap_or_else(|_| "/data/afk.json".to_owned()),
                );
                let saved_afk_channels = load_afk_channels(&afk_state_path).await?;
                let shared = Arc::new(SharedState::new(
                    ctx.clone(),
                    saved_afk_channels,
                    afk_state_path,
                ));
                let mut node_events = Events::default();
                node_events.track_start = Some(lavalink_events::track_start);
                node_events.track_end = Some(lavalink_events::track_end);
                node_events.track_exception = Some(lavalink_events::track_exception);
                node_events.track_stuck = Some(lavalink_events::track_stuck);
                let lavalink = LavalinkClient::new_with_data(
                    node_events,
                    vec![node],
                    NodeDistributionStrategy::MainFallback,
                    Arc::clone(&shared),
                )
                .await;

                match env::var("DISCORD_GUILD_ID") {
                    Ok(raw_id) if !raw_id.trim().is_empty() => {
                        let raw_id = raw_id
                            .parse::<u64>()
                            .context("DISCORD_GUILD_ID must be a numeric server ID")?;
                        anyhow::ensure!(raw_id != 0, "DISCORD_GUILD_ID cannot be zero");
                        poise::builtins::register_in_guild(
                            ctx,
                            &framework.options().commands,
                            serenity::GuildId::new(raw_id),
                        )
                        .await?;
                        tracing::info!(guild_id = raw_id, "registered slash commands in guild");
                    }
                    _ => {
                        poise::builtins::register_globally(ctx, &framework.options().commands)
                            .await?;
                        tracing::info!("registered slash commands globally");
                    }
                }

                let restore_channels = shared.saved_afk_channels().await;
                let restore_ctx = ctx.clone();
                let restore_client = lavalink.clone();
                tokio::spawn(async move {
                    for (guild_id, channel_id) in restore_channels {
                        send_voice_state_update(&restore_ctx, guild_id, Some(channel_id));
                        let guild = serenity::GuildId::new(guild_id);
                        match restore_client
                            .get_connection_info(guild, tokio::time::Duration::from_secs(20))
                            .await
                        {
                            Ok(connection_info) => {
                                match restore_client
                                    .create_player_context(guild, connection_info)
                                    .await
                                {
                                    Ok(player) => {
                                        if let Err(error) = player.set_volume(10).await {
                                            tracing::warn!(
                                                guild_id,
                                                ?error,
                                                "could not set restored AFK player volume"
                                            );
                                        }
                                        tracing::info!(
                                            guild_id,
                                            channel_id,
                                            "restored saved AFK voice channel"
                                        );
                                    }
                                    Err(error) => {
                                        tracing::warn!(
                                            guild_id,
                                            channel_id,
                                            ?error,
                                            "could not create Lavalink player for saved AFK channel"
                                        );
                                    }
                                }
                            }
                            Err(error) => {
                                tracing::warn!(
                                    guild_id,
                                    channel_id,
                                    ?error,
                                    "could not restore saved AFK voice connection"
                                );
                            }
                        }
                    }
                });

                tracing::info!(username = %ready.user.name, "Discord bot connected");
                let http_client = reqwest::Client::builder()
                    .timeout(Duration::from_secs(12))
                    .build()
                    .context("could not build HTTP client")?;
                Ok(Data {
                    lavalink,
                    http_client,
                    shared,
                    spotify_catalog: spotify_catalog::SpotifyCatalog::from_env(),
                })
            })
        })
        .build();

    let intents = serenity::GatewayIntents::GUILDS | serenity::GatewayIntents::GUILD_VOICE_STATES;
    let mut client = serenity::ClientBuilder::new(token, intents)
        .framework(framework)
        .await?;

    client.start().await?;
    Ok(())
}

async fn load_afk_channels(path: &PathBuf) -> Result<HashMap<u64, u64>> {
    match tokio::fs::read(path).await {
        Ok(contents) => match serde_json::from_slice(&contents) {
            Ok(channels) => Ok(channels),
            Err(error) => {
                tracing::error!(
                    ?error,
                    "saved AFK state is invalid; starting without saved channels"
                );
                Ok(HashMap::new())
            }
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(HashMap::new()),
        Err(error) => Err(error).context("could not read saved AFK state"),
    }
}

pub(crate) fn send_voice_state_update(
    ctx: &serenity::Context,
    guild_id: u64,
    channel_id: Option<u64>,
) {
    let voice_update = serde_json::json!({
        "op": 4,
        "d": {
            "guild_id": guild_id.to_string(),
            "channel_id": channel_id.map(|id| id.to_string()),
            "self_mute": false,
            "self_deaf": channel_id.is_some(),
        }
    });
    ctx.shard
        .websocket_message(tungstenite::Message::Text(voice_update.to_string()));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_state_resets_retries_after_stable_playback_and_caps_rapid_failures() {
        let mut state = LiveGuildState::default();
        let uri = "https://www.youtube.com/watch?v=live1";
        let t0 = Instant::now();

        state.mark_started(uri, t0);
        let gen1 = state.generation;
        let (gen2, attempt) = state.plan_reload(uri, t0 + Duration::from_secs(34)).unwrap();
        assert!(gen2 != gen1);
        assert_eq!(attempt, 0);

        state.mark_started(uri, t0 + Duration::from_secs(35));
        assert_eq!(state.generation, gen2);
        let (gen3, attempt) = state.plan_reload(uri, t0 + Duration::from_secs(66)).unwrap();
        assert!(gen3 != gen2);
        assert_eq!(attempt, 0);

        for expected in 1..=MAX_RAPID_LIVE_RETRIES {
            let now = t0 + Duration::from_secs(70 + u64::from(expected) * 2);
            state.mark_started(uri, now);
            let (_, attempt) = state.plan_reload(uri, now + Duration::from_secs(1)).unwrap();
            assert_eq!(attempt, expected);
        }

        let now = t0 + Duration::from_secs(80);
        state.mark_started(uri, now);
        assert!(state.plan_reload(uri, now + Duration::from_secs(1)).is_none());
    }

    #[test]
    fn live_state_cancels_and_resets_on_new_uri() {
        let mut state = LiveGuildState::default();
        let t0 = Instant::now();
        state.mark_started("https://www.youtube.com/watch?v=a", t0);
        let g1 = state.generation;
        state.mark_started("https://www.youtube.com/watch?v=b", t0 + Duration::from_secs(1));
        assert!(state.generation != g1);
        let g2 = state.generation;
        state.cancel();
        assert!(state.generation != g2);
        assert!(state.uri.is_none());
        assert_eq!(state.rapid_retries, 0);
    }
}
