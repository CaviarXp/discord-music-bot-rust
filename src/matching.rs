use lavalink_rs::model::track::TrackData;

use crate::spotify_catalog::CatalogTrack;

const MAX_TRACK_LENGTH_MS: u64 = 10_800_000;

const ALTERNATE_VERSIONS: &[&str] = &[
    "piano",
    "tutorial",
    "synthesia",
    "sheet music",
    "cover",
    "instrumental",
    "karaoke",
    "no vocals",
    "acapella",
    "a cappella",
    "remix",
    "slowed",
    "sped up",
    "nightcore",
    "reaction",
    "mashup",
    "live",
    "shorts",
    "bass boosted",
    "reverb",
    "translation",
    "parody",
    "8d",
];

fn is_thai_combining_mark(ch: char) -> bool {
    matches!(ch, '\u{0E31}' | '\u{0E34}'..='\u{0E3A}' | '\u{0E47}'..='\u{0E4E}')
}

fn is_non_spaced_script(ch: char) -> bool {
    matches!(
        ch,
        '\u{0E00}'..='\u{0E7F}' // Thai
            | '\u{3040}'..='\u{309F}' // Hiragana
            | '\u{30A0}'..='\u{30FF}' // Katakana
            | '\u{3400}'..='\u{4DBF}' // CJK Extension A
            | '\u{4E00}'..='\u{9FFF}' // CJK Unified Ideographs
            | '\u{AC00}'..='\u{D7AF}' // Hangul Syllables
            | '\u{F900}'..='\u{FAFF}' // CJK Compatibility Ideographs
    )
}

pub(crate) fn normalize_name(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut pending_space = false;

    for raw in value.chars() {
        for ch in raw.to_lowercase() {
            if ch.is_alphanumeric() || is_thai_combining_mark(ch) {
                if pending_space && !out.is_empty() {
                    out.push(' ');
                }
                pending_space = false;
                out.push(ch);
            } else {
                pending_space = true;
            }
        }
    }

    out
}

fn contains_phrase(text: &str, phrase: &str) -> bool {
    if phrase.is_empty() {
        return false;
    }
    let padded_text = format!(" {text} ");
    let padded_phrase = format!(" {phrase} ");
    if padded_text.contains(&padded_phrase) {
        return true;
    }
    phrase.chars().any(is_non_spaced_script) && text.contains(phrase)
}

fn alternate_version(candidate: &str, requested: &str) -> bool {
    ALTERNATE_VERSIONS
        .iter()
        .any(|version| contains_phrase(candidate, version) && !contains_phrase(requested, version))
}

fn channel_matches(channel: &str, artist: &str) -> bool {
    channel == artist
        || channel == format!("{artist} topic")
        || channel == format!("{artist} official")
        || channel == format!("{artist} vevo")
        || channel == format!("{artist}vevo")
        || channel.starts_with(&format!("{artist} and "))
}

fn base_title(title: &str) -> String {
    let normalized = normalize_name(title);
    for marker in [" feat ", " ft ", " featuring "] {
        if let Some(index) = normalized.find(marker) {
            if index > 0 {
                return normalized[..index].to_owned();
            }
        }
    }
    normalized
}

pub(crate) fn best_match(entries: &[TrackData], track: &CatalogTrack) -> Option<TrackData> {
    let title = base_title(&track.name);
    let requested = normalize_name(&track.name);
    let artists: Vec<String> = track
        .artists()
        .map(normalize_name)
        .filter(|artist| !artist.is_empty())
        .collect();
    if title.is_empty() || artists.is_empty() {
        return None;
    }

    let joined_artists = if artists.len() > 1 {
        Some(artists.join(" "))
    } else {
        None
    };
    let expected_duration = track.duration_ms.filter(|duration| *duration > 0);

    let mut best: Option<&TrackData> = None;
    let mut best_score = f64::NEG_INFINITY;

    for entry in entries {
        if entry.info.is_stream || entry.info.length == 0 || entry.info.length > MAX_TRACK_LENGTH_MS
        {
            continue;
        }
        let candidate = normalize_name(&entry.info.title);
        let channel = normalize_name(&entry.info.author);
        if !contains_phrase(&candidate, &title) || alternate_version(&candidate, &requested) {
            continue;
        }

        let artist_channel = artists
            .iter()
            .any(|artist| channel_matches(&channel, artist))
            || joined_artists
                .as_deref()
                .is_some_and(|joined| channel == joined);
        let named_artist = artists
            .iter()
            .any(|artist| contains_phrase(&candidate, artist));
        if !artist_channel && !named_artist {
            continue;
        }

        let difference = match expected_duration {
            Some(duration) => {
                let diff = entry.info.length.abs_diff(duration);
                let tolerance = if artist_channel {
                    ((duration as f64) * 0.10).clamp(12_000.0, 30_000.0) as u64
                } else {
                    ((duration as f64) * 0.05).clamp(6_000.0, 15_000.0) as u64
                };
                if diff > tolerance {
                    continue;
                }
                diff
            }
            None => {
                if !artist_channel {
                    continue;
                }
                0
            }
        };

        let official = contains_phrase(&candidate, "official audio")
            || contains_phrase(&candidate, "official video")
            || contains_phrase(&candidate, "official mv")
            || contains_phrase(&candidate, "mv");
        let score = (if artist_channel { 100.0 } else { 0.0 })
            + (if candidate == title { 25.0 } else { 0.0 })
            + (if official { 8.0 } else { 0.0 })
            - (difference as f64 / 1_000.0);

        if score > best_score {
            best = Some(entry);
            best_score = score;
        }
    }

    best.cloned()
}

#[cfg(test)]
mod tests {
    use lavalink_rs::model::track::TrackInfo;

    use super::*;

    fn catalog_track(json: &str) -> CatalogTrack {
        serde_json::from_str(json).unwrap()
    }

    fn candidate(title: &str, author: &str, length: u64, uri: &str) -> TrackData {
        TrackData {
            encoded: format!("enc:{uri}"),
            info: TrackInfo {
                title: title.to_owned(),
                author: author.to_owned(),
                length,
                is_stream: false,
                uri: Some(uri.to_owned()),
                source_name: "youtube".to_owned(),
                ..Default::default()
            },
            ..Default::default()
        }
    }

    #[test]
    fn prefers_artist_topic_over_label_upload() {
        let track = catalog_track(
            r#"{"name":"Example Song","duration_ms":200000,"artists":[{"name":"Example Artist"}]}"#,
        );
        let label_mv = candidate(
            "Example Artist - Example Song (Official MV)",
            "Some Record Label",
            205_000,
            "https://www.youtube.com/watch?v=labelmv",
        );
        let topic = candidate(
            "Example Song",
            "Example Artist - Topic",
            200_500,
            "https://www.youtube.com/watch?v=topic",
        );
        let cover = candidate(
            "Example Artist - Example Song (Piano Cover)",
            "Random Channel",
            200_000,
            "https://www.youtube.com/watch?v=cover",
        );

        let matched = best_match(&[cover, label_mv, topic], &track).unwrap();
        assert_eq!(
            matched.info.uri.as_deref(),
            Some("https://www.youtube.com/watch?v=topic")
        );
    }

    #[test]
    fn matches_label_channel_when_artist_is_in_title() {
        let track = catalog_track(
            r#"{"name":"ถ้าเธอรักฉันจริง","duration_ms":245000,"artists":[{"name":"Three Man Down"}]}"#,
        );
        let mv = candidate(
            "ถ้าเธอรักฉันจริง - Three Man Down | Official MV",
            "Gene Lab",
            252_000,
            "https://www.youtube.com/watch?v=thaimv",
        );
        let karaoke = candidate(
            "ถ้าเธอรักฉันจริง - Three Man Down (Karaoke)",
            "Karaoke Channel",
            245_000,
            "https://www.youtube.com/watch?v=karaoke",
        );

        let matched = best_match(&[karaoke, mv], &track).unwrap();
        assert_eq!(
            matched.info.uri.as_deref(),
            Some("https://www.youtube.com/watch?v=thaimv")
        );
    }

    #[test]
    fn keeps_thai_combining_marks_intact() {
        assert_eq!(normalize_name("ถ้าเธอรักฉันจริง"), "ถ้าเธอรักฉันจริง");
        assert!(contains_phrase(
            &normalize_name("ถ้าเธอรักฉันจริง (Official MV)"),
            &normalize_name("ถ้าเธอรักฉันจริง")
        ));
    }

    #[test]
    fn matches_cjk_titles_without_spaces() {
        let track =
            catalog_track(r#"{"name":"夜に駆ける","duration_ms":261000,"artists":[{"name":"YOASOBI"}]}"#);
        let video = candidate(
            "YOASOBI「夜に駆ける」Official Music Video",
            "Ayase / YOASOBI",
            262_000,
            "https://www.youtube.com/watch?v=yoasobi",
        );
        let matched = best_match(&[video], &track).unwrap();
        assert_eq!(
            matched.info.uri.as_deref(),
            Some("https://www.youtube.com/watch?v=yoasobi")
        );
    }

    #[test]
    fn strips_featuring_and_allows_explicit_alternate_versions() {
        let track = catalog_track(
            r#"{"name":"My Song (feat. Guest)","duration_ms":180000,"artists":[{"name":"Main Artist"}]}"#,
        );
        let exact = candidate(
            "Main Artist - My Song",
            "Main Artist",
            181_000,
            "https://www.youtube.com/watch?v=main",
        );
        assert!(best_match(&[exact], &track).is_some());

        let remix_track = catalog_track(
            r#"{"name":"My Song (Remix)","duration_ms":180000,"artists":[{"name":"Main Artist"}]}"#,
        );
        let remix = candidate(
            "Main Artist - My Song (Remix)",
            "Main Artist",
            180_000,
            "https://www.youtube.com/watch?v=remix",
        );
        assert!(best_match(&[remix], &remix_track).is_some());
    }

    #[test]
    fn rejects_streams_duration_mismatch_and_missing_duration_without_artist_channel() {
        let track = catalog_track(
            r#"{"name":"Exact Title","duration_ms":180000,"artists":[{"name":"Artist"}]}"#,
        );
        let mut live_stream = candidate(
            "Artist - Exact Title",
            "Artist",
            180_000,
            "https://www.youtube.com/watch?v=stream",
        );
        live_stream.info.is_stream = true;
        let too_long = candidate(
            "Artist - Exact Title",
            "Some Label",
            240_000,
            "https://www.youtube.com/watch?v=long",
        );
        assert!(best_match(&[live_stream, too_long], &track).is_none());

        let no_duration =
            catalog_track(r#"{"name":"Exact Title","artists":[{"name":"Artist"}]}"#);
        let label_upload = candidate(
            "Artist - Exact Title",
            "Random Channel",
            180_000,
            "https://www.youtube.com/watch?v=label",
        );
        assert!(best_match(&[label_upload], &no_duration).is_none());
    }
}
