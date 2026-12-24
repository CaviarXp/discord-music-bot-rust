use std::path::{Path, PathBuf};

use lavalink_rs::{
    client::LavalinkClient,
    model::track::{TrackData, TrackLoadData},
};
use poise::serenity_prelude::GuildId;

use crate::spotify_catalog::CatalogTrack;

const ROOT: &str = "/music";
const MAX_CANDIDATES: usize = 20;

#[derive(Clone)]
pub(crate) struct LocalFile {
    relative: String,
    stem: String,
}

fn normalized(value: &str) -> String {
    value
        .chars()
        .flat_map(char::to_lowercase)
        .filter(|character| character.is_alphanumeric())
        .collect()
}

fn audio_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            matches!(
                extension.to_ascii_lowercase().as_str(),
                "flac" | "mp3" | "m4a" | "aac" | "ogg" | "opus" | "wav" | "webm"
            )
        })
}

fn scan_directory(root: &Path) -> std::io::Result<Vec<LocalFile>> {
    let mut pending = vec![PathBuf::from(root)];
    let mut files = Vec::new();
    while let Some(directory) = pending.pop() {
        for entry in std::fs::read_dir(directory)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            if kind.is_dir() {
                pending.push(entry.path());
            } else if kind.is_file() && audio_extension(&entry.path()) {
                let path = entry.path();
                let Some(relative) = path.strip_prefix(root).ok() else {
                    continue;
                };
                let Some(relative) = relative.to_str() else {
                    continue;
                };
                let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else {
                    continue;
                };
                if relative.contains('\\') || relative.contains(':') {
                    continue;
                }
                files.push(LocalFile {
                    relative: relative.to_owned(),
                    stem: normalized(stem),
                });
            }
        }
    }
    files.sort_by(|left, right| left.relative.cmp(&right.relative));
    Ok(files)
}

pub(crate) async fn scan() -> Result<Vec<LocalFile>, &'static str> {
    tokio::task::spawn_blocking(|| scan_directory(Path::new(ROOT)))
        .await
        .map_err(|_| "Could not scan the local music library.")?
        .map_err(|_| "Could not read the music-library folder.")
}

fn filename_match(stem: &str, track: &CatalogTrack) -> Option<bool> {
    let title = normalized(&track.name);
    if title.is_empty() {
        return None;
    }
    for artist in track
        .artists()
        .map(normalized)
        .filter(|name| !name.is_empty())
    {
        if stem == format!("{artist}{title}") || stem == format!("{title}{artist}") {
            return Some(true);
        }
    }
    (stem == title).then_some(false)
}

fn author_matches(author: &str, track: &CatalogTrack) -> bool {
    let author = normalized(author);
    !author.is_empty()
        && (track.artists().any(|artist| normalized(artist) == author)
            || normalized(&track.artists().collect::<Vec<_>>().join(",")) == author)
}

pub(crate) async fn load_match(
    client: &LavalinkClient,
    guild_id: GuildId,
    files: &[LocalFile],
    track: &CatalogTrack,
) -> Result<TrackData, &'static str> {
    let candidates: Vec<_> = files
        .iter()
        .filter_map(|file| {
            filename_match(&file.stem, track).map(|artist_in_name| (file, artist_in_name))
        })
        .collect();
    if candidates.len() > MAX_CANDIDATES {
        return Err("Too many matching local files. Add an explicit Spotify mapping.");
    }
    let mut matches = Vec::new();
    for (file, artist_in_name) in candidates {
        let identifier = format!("{ROOT}/{}", file.relative);
        let Ok(loaded) = client.load_tracks(guild_id, &identifier).await else {
            continue;
        };
        let Some(TrackLoadData::Track(local)) = loaded.data else {
            continue;
        };
        let duration_matches = track
            .duration_ms
            .filter(|duration| *duration > 0)
            .is_none_or(|duration| {
                local.info.length > 0 && local.info.length.abs_diff(duration) <= 3_000
            });
        if duration_matches && (artist_in_name || author_matches(&local.info.author, track)) {
            matches.push(local);
        }
    }
    match matches.len() {
        0 => Err("No matching local audio file. Add a file named Artist - Title to music-library."),
        1 => Ok(matches.remove(0)),
        _ => Err("Multiple local files match. Choose one in music-library/spotify-links.json."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track() -> CatalogTrack {
        serde_json::from_str(
            r#"{"name":"Test Song","duration_ms":180000,"artists":[{"name":"Example Artist"}]}"#,
        )
        .unwrap()
    }

    #[test]
    fn matches_exact_titles_and_artists() {
        let track = track();
        assert_eq!(
            filename_match(&normalized("Example Artist - Test Song"), &track),
            Some(true)
        );
        assert_eq!(
            filename_match(&normalized("Test Song"), &track),
            Some(false)
        );
        assert_eq!(
            filename_match(&normalized("Test Song piano cover"), &track),
            None
        );
        assert!(author_matches("Example Artist", &track));
        assert!(!author_matches("Another Artist", &track));
    }
}
