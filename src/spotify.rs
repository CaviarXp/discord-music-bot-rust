use std::{
    collections::{HashMap, HashSet},
    path::{Component, Path},
    time::Duration,
};

use lavalink_rs::{
    client::LavalinkClient,
    model::track::{TrackData, TrackLoadData},
};
use poise::serenity_prelude::GuildId;
use reqwest::Client;
use serde::Deserialize;
use tokio::task::JoinSet;
use url::Url;

use crate::{
    matching,
    spotify_catalog::{self, CatalogTrack, SpotifyCatalog},
};

const LIBRARY_ROOT: &str = "/music";
const LIBRARY_MAP: &str = "/music/spotify-links.json";
const LOAD_CONCURRENCY: usize = 4;

pub(crate) struct ResolvedSpotify {
    pub tracks: Vec<TrackData>,
    pub playlist_title: Option<String>,
    pub skipped: usize,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum SpotifyLink {
    Track(String),
    Playlist(String),
}

#[derive(Deserialize, Default)]
struct Library {
    #[serde(default)]
    tracks: HashMap<String, String>,
    #[serde(default)]
    playlists: HashMap<String, Playlist>,
}

#[derive(Deserialize)]
struct Playlist {
    name: Option<String>,
    tracks: Vec<String>,
}

struct TrackRequest {
    id: Option<String>,
    local_identifier: Option<String>,
    metadata: Option<CatalogTrack>,
}

fn valid_id(id: &str) -> bool {
    id.len() == 22 && id.bytes().all(|byte| byte.is_ascii_alphanumeric())
}

fn link_from_parts(kind: &str, id: &str) -> Result<SpotifyLink, &'static str> {
    if !valid_id(id) {
        return Err("That Spotify link has an invalid track or playlist ID.");
    }
    match kind {
        "track" => Ok(SpotifyLink::Track(id.to_owned())),
        "playlist" => Ok(SpotifyLink::Playlist(id.to_owned())),
        _ => Err("Use a Spotify track or playlist link."),
    }
}

pub(crate) fn parse_link(input: &str) -> Result<Option<SpotifyLink>, &'static str> {
    let input = input.trim();
    let input = input
        .strip_prefix('<')
        .and_then(|s| s.strip_suffix('>'))
        .unwrap_or(input);
    if let Some(uri) = input.strip_prefix("spotify:") {
        let mut parts = uri.split(':');
        return match (parts.next(), parts.next(), parts.next()) {
            (Some(kind), Some(id), None) => link_from_parts(kind, id).map(Some),
            _ => Err("Use a Spotify track or playlist link."),
        };
    }
    let Ok(url) = Url::parse(input) else {
        return Ok(None);
    };
    match url.host_str() {
        Some("spotify.link" | "spoti.fi") => {
            return Err("Open the Spotify link and copy its full open.spotify.com URL.");
        }
        Some("open.spotify.com" | "play.spotify.com") => {}
        _ => return Ok(None),
    }
    let parts: Vec<_> = url
        .path_segments()
        .into_iter()
        .flatten()
        .filter(|part| !part.is_empty())
        .skip_while(|part| *part == "embed" || part.starts_with("intl-"))
        .collect();
    match parts.as_slice() {
        [kind, id] => link_from_parts(kind, id).map(Some),
        _ => Err("Use a Spotify track or playlist link."),
    }
}

fn local_identifier(relative: &str) -> Option<String> {
    let path = Path::new(relative);
    if relative.is_empty()
        || relative.contains('\\')
        || relative.contains(':')
        || !path
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
    {
        return None;
    }
    Some(format!("{LIBRARY_ROOT}/{relative}"))
}

fn youtube_search_url(track: &CatalogTrack) -> String {
    let mut url =
        Url::parse("https://www.youtube.com/results").expect("the YouTube search URL is valid");
    url.query_pairs_mut()
        .append_pair("search_query", &track.display_name());
    url.into()
}

fn search_queries(track: &CatalogTrack) -> Vec<String> {
    let artists: Vec<&str> = track
        .artists()
        .map(str::trim)
        .filter(|artist| !artist.is_empty())
        .collect();
    let Some(&first_artist) = artists.first() else {
        return Vec::new();
    };
    let mut queries = vec![
        format!("{} {first_artist}", track.name),
        format!("{first_artist} {} official audio", track.name),
    ];
    if artists.len() > 1 {
        queries.push(format!("{} {}", track.name, artists[1..].join(" ")));
    }
    queries
}

async fn search_candidates(
    client: &LavalinkClient,
    guild_id: GuildId,
    query: &str,
) -> Result<Vec<TrackData>, ()> {
    let ytm_identifier = format!("ytmsearch:{query}");
    let yt_identifier = format!("ytsearch:{query}");
    let (ytm_result, yt_result) = tokio::join!(
        client.load_tracks(guild_id, &ytm_identifier),
        client.load_tracks(guild_id, &yt_identifier),
    );
    if ytm_result.is_err() && yt_result.is_err() {
        return Err(());
    }

    let mut tracks = Vec::new();
    let mut seen = HashSet::new();
    for result in [ytm_result, yt_result] {
        let Ok(loaded) = result else {
            continue;
        };
        let found = match loaded.data {
            Some(TrackLoadData::Search(items)) => items,
            Some(TrackLoadData::Track(item)) => vec![item],
            _ => Vec::new(),
        };
        for track in found {
            let key = if !track.encoded.is_empty() {
                track.encoded.clone()
            } else {
                format!(
                    "{}|{}|{}|{}",
                    track.info.title,
                    track.info.author,
                    track.info.length,
                    track.info.uri.as_deref().unwrap_or("")
                )
            };
            if seen.insert(key) {
                tracks.push(track);
            }
        }
    }
    Ok(tracks)
}

async fn match_youtube_track(
    client: &LavalinkClient,
    guild_id: GuildId,
    track: &CatalogTrack,
) -> Result<Option<TrackData>, &'static str> {
    let queries = search_queries(track);
    if queries.is_empty() {
        return Ok(None);
    }

    let mut searched = false;
    for query in queries {
        let Ok(candidates) = search_candidates(client, guild_id, &query).await else {
            continue;
        };
        searched = true;
        if let Some(mut matched) = matching::best_match(&candidates, track) {
            matched.info.title = track.display_name();
            return Ok(Some(matched));
        }
    }

    if !searched {
        return Err("YouTube search is temporarily unavailable. Try again.");
    }
    Ok(None)
}

async fn load_library_map() -> Result<Library, String> {
    match tokio::fs::read(LIBRARY_MAP).await {
        Ok(contents) => serde_json::from_slice(&contents).map_err(|_| {
            "The Spotify library map is invalid. Check music-library/spotify-links.json.".to_owned()
        }),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Library::default()),
        Err(_) => Err("Could not read music-library/spotify-links.json.".to_owned()),
    }
}

async fn fetch_single_track_metadata(
    http_client: &Client,
    catalog: Option<&SpotifyCatalog>,
    id: &str,
) -> Result<CatalogTrack, String> {
    if let Some(catalog) = catalog {
        match catalog.track(id).await {
            Ok(track) => return Ok(track),
            Err(reason) => {
                tracing::debug!(reason, "Spotify API lookup failed; trying public embed page");
            }
        }
    }
    spotify_catalog::fetch_embed_track(http_client, id)
        .await
        .map_err(str::to_owned)
}

async fn load_local_track(
    client: &LavalinkClient,
    guild_id: GuildId,
    id: &str,
    identifier: &str,
    metadata: Option<&CatalogTrack>,
) -> Result<TrackData, String> {
    let loaded = client
        .load_tracks(guild_id, identifier)
        .await
        .map_err(|_| "A mapped local file could not be loaded. Check its path.".to_owned())?;
    let Some(TrackLoadData::Track(mut track)) = loaded.data else {
        return Err("A mapped local file could not be loaded. Check its path.".to_owned());
    };
    track.info.uri = Some(format!("https://open.spotify.com/track/{id}"));
    if let Some(metadata) = metadata {
        track.info.title = metadata.display_name();
    }
    Ok(track)
}

pub(crate) async fn resolve(
    client: &LavalinkClient,
    http_client: &Client,
    catalog: Option<&SpotifyCatalog>,
    guild_id: GuildId,
    link: SpotifyLink,
    limit: usize,
) -> Result<ResolvedSpotify, String> {
    let library = load_library_map().await?;
    let is_playlist = matches!(link, SpotifyLink::Playlist(_));

    let (requests, playlist_title) = match link {
        SpotifyLink::Track(id) => {
            let local_id = match library.tracks.get(&id) {
                Some(relative) => Some(local_identifier(relative).ok_or(
                    "A Spotify library entry needs a relative file path inside music-library.",
                )?),
                None => None,
            };
            let metadata = if local_id.is_some() {
                match catalog {
                    Some(catalog) => tokio::time::timeout(Duration::from_secs(5), catalog.track(&id))
                        .await
                        .ok()
                        .and_then(Result::ok),
                    None => None,
                }
            } else {
                Some(fetch_single_track_metadata(http_client, catalog, &id).await?)
            };
            (
                vec![TrackRequest {
                    id: Some(id),
                    local_identifier: local_id,
                    metadata,
                }],
                None,
            )
        }
        SpotifyLink::Playlist(id) => {
            if let Some(playlist) = library.playlists.get(&id) {
                let mut requests = Vec::new();
                for track_id in playlist.tracks.iter().take(limit) {
                    if !valid_id(track_id) {
                        return Err(
                            "The Spotify library map contains an invalid track ID.".to_owned(),
                        );
                    }
                    let local_id = match library.tracks.get(track_id) {
                        Some(relative) => Some(local_identifier(relative).ok_or(
                            "A Spotify library entry needs a relative file path inside music-library.",
                        )?),
                        None => None,
                    };
                    if local_id.is_none() {
                        return Err(
                            "A manually listed playlist track needs a local mapping.".to_owned(),
                        );
                    }
                    requests.push(TrackRequest {
                        id: Some(track_id.clone()),
                        local_identifier: local_id,
                        metadata: None,
                    });
                }
                if requests.is_empty() {
                    return Err("This Spotify playlist has no playable tracks.".to_owned());
                }
                (
                    requests,
                    Some(
                        playlist
                            .name
                            .clone()
                            .unwrap_or_else(|| "Spotify playlist".to_owned()),
                    ),
                )
            } else {
                let catalog = catalog.ok_or(
                    "Spotify playlists require ENABLE_SPOTIFY=true with SPOTIFY_CLIENT_ID and SPOTIFY_CLIENT_SECRET in .env.",
                )?;
                let (name, tracks) = catalog.playlist(&id, limit).await?;
                if tracks.is_empty() {
                    return Err("This Spotify playlist has no playable tracks.".to_owned());
                }
                let mut requests = Vec::with_capacity(tracks.len());
                for track in tracks {
                    let track_id = track.original_id().map(str::to_owned);
                    let local_id = match track_id.as_deref().and_then(|id| library.tracks.get(id)) {
                        Some(relative) => Some(local_identifier(relative).ok_or(
                            "A Spotify library entry needs a relative file path inside music-library.",
                        )?),
                        None => None,
                    };
                    requests.push(TrackRequest {
                        id: track_id,
                        local_identifier: local_id,
                        metadata: Some(track),
                    });
                }
                (requests, Some(name))
            }
        }
    };

    let mut tracks = Vec::with_capacity(requests.len());
    let mut skipped = 0usize;
    for chunk in requests.chunks(LOAD_CONCURRENCY) {
        let mut tasks = JoinSet::new();
        for (index, request) in chunk.iter().enumerate() {
            let client = client.clone();
            let id = request.id.clone();
            let local_id = request.local_identifier.clone();
            let metadata = request.metadata.clone();
            tasks.spawn(async move {
                let outcome = if let Some(identifier) = local_id {
                    let track_id = id.as_deref().unwrap_or_default();
                    load_local_track(&client, guild_id, track_id, &identifier, metadata.as_ref())
                        .await
                        .map(Some)
                } else if let Some(metadata) = metadata.as_ref() {
                    match match_youtube_track(&client, guild_id, metadata).await {
                        Ok(Some(track)) => Ok(Some(track)),
                        Ok(None) if !is_playlist => Err(format!(
                            "No confident YouTube match found for **{}**.\n[Search YouTube for this track]({})",
                            metadata.display_name(),
                            youtube_search_url(metadata)
                        )),
                        Ok(None) => Ok(None),
                        Err(reason) => Err(reason.to_owned()),
                    }
                } else {
                    Err("Could not read metadata for this Spotify track.".to_owned())
                };
                (index, outcome)
            });
        }

        let mut ordered = vec![None; chunk.len()];
        while let Some(result) = tasks.join_next().await {
            let (index, outcome) = result.map_err(|_| "Could not resolve the Spotify track.")?;
            ordered[index] = Some(outcome);
        }

        for outcome in ordered {
            match outcome.ok_or("Could not resolve the Spotify track.")? {
                Ok(Some(track)) => tracks.push(track),
                Ok(None) => skipped += 1,
                Err(_) if is_playlist => skipped += 1,
                Err(message) => return Err(message),
            }
        }
    }

    if tracks.is_empty() {
        return Err("No confident YouTube match was found for this Spotify playlist.".to_owned());
    }

    Ok(ResolvedSpotify {
        tracks,
        playlist_title,
        skipped,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_encoded_youtube_search_link() {
        let track: CatalogTrack = serde_json::from_str(
            r#"{"name":"Test & Title","artists":[{"name":"Example Artist"}]}"#,
        )
        .unwrap();
        let url = Url::parse(&youtube_search_url(&track)).unwrap();
        assert_eq!(url.host_str(), Some("www.youtube.com"));
        assert_eq!(
            url.query_pairs()
                .find(|(key, _)| key == "search_query")
                .unwrap()
                .1,
            "Example Artist - Test & Title"
        );
    }

    #[test]
    fn builds_search_queries_with_artist_and_title() {
        let single: CatalogTrack = serde_json::from_str(
            r#"{"name":"Test Song","artists":[{"name":"Main Artist"}]}"#,
        )
        .unwrap();
        assert_eq!(
            search_queries(&single),
            vec!["Test Song Main Artist", "Main Artist Test Song official audio"]
        );

        let multi: CatalogTrack = serde_json::from_str(
            r#"{"name":"Collab","artists":[{"name":"First"},{"name":"Second"},{"name":"Third"}]}"#,
        )
        .unwrap();
        assert_eq!(
            search_queries(&multi),
            vec![
                "Collab First",
                "First Collab official audio",
                "Collab Second Third",
            ]
        );
    }

    #[test]
    fn parses_spotify_links_without_tracking_parameters() {
        let id = "0123456789ABCDEFGHIJKL";
        assert_eq!(
            parse_link(&format!(
                "https://open.spotify.com/intl-en/track/{id}?si=abc"
            )),
            Ok(Some(SpotifyLink::Track(id.to_owned())))
        );
        assert_eq!(
            parse_link(&format!("https://open.spotify.com/embed/track/{id}")),
            Ok(Some(SpotifyLink::Track(id.to_owned())))
        );
        assert_eq!(
            parse_link(&format!("spotify:playlist:{id}")),
            Ok(Some(SpotifyLink::Playlist(id.to_owned())))
        );
        assert_eq!(parse_link("a song title"), Ok(None));
        assert!(parse_link("https://open.spotify.com/track/short").is_err());
    }

    #[test]
    fn accepts_only_relative_library_paths() {
        assert_eq!(
            local_identifier("Artist/Track.flac"),
            Some("/music/Artist/Track.flac".to_owned())
        );
        assert!(local_identifier("../other.flac").is_none());
        assert!(local_identifier("/other.flac").is_none());
    }
}
