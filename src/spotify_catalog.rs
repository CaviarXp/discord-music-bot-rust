use std::time::{Duration, Instant};

use reqwest::{Client, StatusCode};
use serde::Deserialize;
use tokio::sync::Mutex;

struct CachedToken {
    value: String,
    expires: Instant,
}

pub struct SpotifyCatalog {
    client: Client,
    client_id: String,
    client_secret: String,
    market: Option<String>,
    token: Mutex<Option<CachedToken>>,
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    expires_in: u64,
}

#[derive(Clone, Deserialize)]
pub(crate) struct CatalogTrack {
    pub id: Option<String>,
    pub name: String,
    pub duration_ms: Option<u64>,
    #[serde(default)]
    artists: Vec<Artist>,
    #[serde(rename = "type")]
    pub kind: Option<String>,
    linked_from: Option<LinkedTrack>,
}

#[derive(Clone, Deserialize)]
struct Artist {
    name: String,
}

#[derive(Clone, Deserialize)]
struct LinkedTrack {
    id: Option<String>,
}

impl CatalogTrack {
    pub(crate) fn artists(&self) -> impl Iterator<Item = &str> {
        self.artists.iter().map(|artist| artist.name.as_str())
    }

    pub(crate) fn original_id(&self) -> Option<&str> {
        self.linked_from
            .as_ref()
            .and_then(|track| track.id.as_deref())
            .or(self.id.as_deref())
    }

    pub(crate) fn display_name(&self) -> String {
        let artists = self
            .artists
            .iter()
            .map(|artist| artist.name.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        if artists.is_empty() {
            self.name.clone()
        } else {
            format!("{artists} - {}", self.name)
        }
    }
}

#[derive(Deserialize)]
struct PlaylistInfo {
    name: String,
}

#[derive(Deserialize)]
struct PlaylistPage {
    items: Vec<PlaylistItem>,
    next: Option<String>,
}

#[derive(Deserialize)]
struct PlaylistItem {
    #[serde(default)]
    is_local: bool,
    #[serde(alias = "track")]
    item: Option<CatalogTrack>,
}

#[derive(Deserialize)]
struct EmbedNextData {
    props: Option<EmbedProps>,
}

#[derive(Deserialize)]
struct EmbedProps {
    #[serde(rename = "pageProps")]
    page_props: Option<EmbedPageProps>,
}

#[derive(Deserialize)]
struct EmbedPageProps {
    state: Option<EmbedState>,
}

#[derive(Deserialize)]
struct EmbedState {
    data: Option<EmbedData>,
}

#[derive(Deserialize)]
struct EmbedData {
    entity: Option<EmbedEntity>,
}

#[derive(Deserialize)]
struct EmbedEntity {
    #[serde(rename = "type")]
    kind: Option<String>,
    uri: Option<String>,
    title: Option<String>,
    name: Option<String>,
    #[serde(default)]
    artists: Vec<Artist>,
    #[serde(alias = "durationMs", alias = "duration_ms")]
    duration: Option<u64>,
}

fn extract_next_data_json(html: &str) -> Option<&str> {
    let marker = "<script id=\"__NEXT_DATA__\"";
    let start = html.find(marker)?;
    let after_marker = &html[start + marker.len()..];
    let open_end = after_marker.find('>')?;
    let content = &after_marker[open_end + 1..];
    let close_start = content.find("</script>")?;
    Some(&content[..close_start])
}

pub(crate) fn from_embed_html(html: &str, id: &str) -> Option<CatalogTrack> {
    let json = extract_next_data_json(html)?;
    let parsed: EmbedNextData = serde_json::from_str(json).ok()?;
    let entity = parsed.props?.page_props?.state?.data?.entity?;
    if entity.kind.as_deref() != Some("track") {
        return None;
    }
    if entity.uri.as_deref() != Some(&format!("spotify:track:{id}")) {
        return None;
    }
    let name = entity
        .title
        .or(entity.name)
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())?;
    let artists: Vec<Artist> = entity
        .artists
        .into_iter()
        .filter(|artist| !artist.name.trim().is_empty())
        .collect();
    if artists.is_empty() {
        return None;
    }
    Some(CatalogTrack {
        id: Some(id.to_owned()),
        name,
        duration_ms: entity.duration.filter(|duration| *duration > 0),
        artists,
        kind: Some("track".to_owned()),
        linked_from: None,
    })
}

pub(crate) async fn fetch_embed_track(
    client: &Client,
    id: &str,
) -> Result<CatalogTrack, &'static str> {
    let response = client
        .get(format!("https://open.spotify.com/embed/track/{id}"))
        .send()
        .await
        .map_err(|_| "Could not read that Spotify track. Try its YouTube link or search by song and artist.")?;
    if !response.status().is_success() {
        return Err(
            "Could not read that Spotify track. Try its YouTube link or search by song and artist.",
        );
    }
    let body = response
        .text()
        .await
        .map_err(|_| "Could not read that Spotify track. Try its YouTube link or search by song and artist.")?;
    from_embed_html(&body, id).ok_or(
        "Could not read that Spotify track. Try its YouTube link or search by song and artist.",
    )
}

fn parse_playlist_items(items: Vec<PlaylistItem>) -> Vec<CatalogTrack> {
    let mut tracks = Vec::new();
    for entry in items {
        if entry.is_local {
            continue;
        }
        let Some(track) = entry.item else {
            continue;
        };
        if track.kind.as_deref().is_some_and(|kind| kind != "track")
            || track.name.trim().is_empty()
            || !track.artists().any(|artist| !artist.trim().is_empty())
        {
            continue;
        }
        tracks.push(track);
    }
    tracks
}

impl SpotifyCatalog {
    pub(crate) fn from_env() -> Option<Self> {
        let enabled = std::env::var("ENABLE_SPOTIFY")
            .map(|value| value.eq_ignore_ascii_case("true"))
            .unwrap_or(false);
        if !enabled {
            return None;
        }
        let client_id = std::env::var("SPOTIFY_CLIENT_ID").ok()?;
        let client_secret = std::env::var("SPOTIFY_CLIENT_SECRET").ok()?;
        if client_id.trim().is_empty() || client_secret.trim().is_empty() {
            tracing::warn!("Spotify catalog is enabled but credentials are missing");
            return None;
        }
        let market = std::env::var("SPOTIFY_MARKET").ok().filter(|value| {
            value.len() == 2 && value.bytes().all(|byte| byte.is_ascii_alphabetic())
        });
        let client = Client::builder()
            .timeout(Duration::from_secs(12))
            .build()
            .ok()?;
        Some(Self {
            client,
            client_id,
            client_secret,
            market,
            token: Mutex::new(None),
        })
    }

    async fn access_token(&self) -> Result<String, &'static str> {
        let mut cached = self.token.lock().await;
        if let Some(token) = cached
            .as_ref()
            .filter(|token| token.expires > Instant::now())
        {
            return Ok(token.value.clone());
        }
        let response = self
            .client
            .post("https://accounts.spotify.com/api/token")
            .basic_auth(&self.client_id, Some(&self.client_secret))
            .form(&[("grant_type", "client_credentials")])
            .send()
            .await
            .map_err(|_| "Could not reach the Spotify catalog.")?;
        if !response.status().is_success() {
            return Err("Spotify rejected the app credentials.");
        }
        let token: TokenResponse = response
            .json()
            .await
            .map_err(|_| "Spotify returned an invalid access token response.")?;
        let expires =
            Instant::now() + Duration::from_secs(token.expires_in.saturating_sub(30).min(86_400));
        let value = token.access_token;
        *cached = Some(CachedToken {
            value: value.clone(),
            expires,
        });
        Ok(value)
    }

    async fn get<T: serde::de::DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, String)],
    ) -> Result<T, &'static str> {
        for attempt in 0..2 {
            let token = self.access_token().await?;
            let response = self
                .client
                .get(format!("https://api.spotify.com/v1/{path}"))
                .bearer_auth(&token)
                .query(query)
                .send()
                .await
                .map_err(|_| "Could not reach the Spotify catalog.")?;
            let status = response.status();
            if status == StatusCode::UNAUTHORIZED && attempt == 0 {
                let mut cached = self.token.lock().await;
                if cached.as_ref().is_some_and(|value| value.value == token) {
                    *cached = None;
                }
                continue;
            }
            match status {
                StatusCode::BAD_REQUEST => return Err("Spotify rejected this link or market."),
                StatusCode::UNAUTHORIZED => {
                    return Err("Spotify could not authorize the catalog request.")
                }
                StatusCode::TOO_MANY_REQUESTS => {
                    return Err("Spotify rate-limited the catalog request. Try again later.")
                }
                StatusCode::FORBIDDEN => return Err("Spotify denied access to this catalog item."),
                StatusCode::NOT_FOUND => return Err("Spotify could not find this catalog item."),
                status if status.is_server_error() => {
                    return Err("Spotify's catalog is temporarily unavailable. Try again later.")
                }
                status if !status.is_success() => {
                    return Err("Spotify returned an unexpected catalog response.")
                }
                _ => {}
            }
            return response
                .json()
                .await
                .map_err(|_| "Spotify returned invalid catalog data.");
        }
        Err("Spotify could not authorize the catalog request.")
    }

    pub(crate) async fn track(&self, id: &str) -> Result<CatalogTrack, &'static str> {
        let query = self
            .market
            .iter()
            .map(|market| ("market", market.clone()))
            .collect::<Vec<_>>();
        self.get(&format!("tracks/{id}"), &query).await
    }

    pub(crate) async fn playlist(
        &self,
        id: &str,
        limit: usize,
    ) -> Result<(String, Vec<CatalogTrack>), &'static str> {
        let info: PlaylistInfo = self.get(&format!("playlists/{id}"), &[]).await?;
        let mut tracks = Vec::new();
        let mut offset = 0;
        while tracks.len() < limit {
            let mut query = vec![
                ("limit", (limit - tracks.len()).min(100).to_string()),
                ("offset", offset.to_string()),
            ];
            if let Some(market) = &self.market {
                query.push(("market", market.clone()));
            }
            let page: PlaylistPage = self.get(&format!("playlists/{id}/items"), &query).await?;
            let count = page.items.len();
            tracks.extend(parse_playlist_items(page.items));
            offset += count;
            if count == 0 || page.next.is_none() {
                break;
            }
        }
        Ok((info.name, tracks))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_playlist_items_and_original_ids() {
        let page: PlaylistPage = serde_json::from_str(
            r#"{"items":[{"item":{"id":"new","name":"Track","type":"track","artists":[{"name":"Artist"}],"linked_from":{"id":"old"}}}],"next":null}"#,
        )
        .unwrap();
        let track = parse_playlist_items(page.items).into_iter().next().unwrap();
        assert_eq!(track.original_id(), Some("old"));
        assert_eq!(track.display_name(), "Artist - Track");
    }

    #[test]
    fn skips_unavailable_local_and_non_track_playlist_items() {
        let page: PlaylistPage = serde_json::from_str(
            r#"{"items":[{"item":null},{"is_local":true,"item":{"name":"Local","type":"track","artists":[{"name":"A"}]}},{"item":{"name":"Ep","type":"episode","artists":[{"name":"Pod"}]}},{"item":{"id":"ok1","name":"Song","type":"track","artists":[{"name":"Artist"}]}}],"next":null}"#,
        )
        .unwrap();
        let tracks = parse_playlist_items(page.items);
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0].display_name(), "Artist - Song");
    }

    #[test]
    fn parses_spotify_embed_track_html() {
        let id = "0123456789ABCDEFGHIJKL";
        let html = format!(
            r#"<html><head></head><body><script id="__NEXT_DATA__" type="application/json">{{"props":{{"pageProps":{{"state":{{"data":{{"entity":{{"type":"track","uri":"spotify:track:{id}","title":"Night Drive","artists":[{{"name":"Synth Artist"}}],"duration":215000}}}}}}}}}}}}</script></body></html>"#
        );
        let track = from_embed_html(&html, id).unwrap();
        assert_eq!(track.display_name(), "Synth Artist - Night Drive");
        assert_eq!(track.duration_ms, Some(215_000));
        assert!(from_embed_html(&html, "WRONG00000000000000000").is_none());

        let episode_html = html.replace(r#""type":"track""#, r#""type":"episode""#);
        assert!(from_embed_html(&episode_html, id).is_none());

        let duration_ms_html = html.replace(r#""duration":215000"#, r#""durationMs":199000"#);
        assert_eq!(
            from_embed_html(&duration_ms_html, id).unwrap().duration_ms,
            Some(199_000)
        );
    }
}
