//! Nachsortieren (Design-Doc 7.3): bei einem neuen Künstler prüfen, welche Videos in
//! `_Unsortiert` jetzt passen. Es wird nichts verschoben, nur `vp.sort.suggested` gemeldet;
//! bestätigt wird über `vp.sort.assign`.

use vp_common::generated::{ArtistName, LogicalPath, SortSuggestedV1, VideoId};

use crate::library::UnorganizedEntry;
use crate::naming::{self, ArtistIndex, NameInput, Outcome, SorterConfig};

/// Vorschläge für `new_artist`: alle Videos, die mit der aktuellen Künstlerliste (`artists`
/// muss den neuen Künstler schon enthalten) diesem Künstler zugeordnet würden.
/// `suggest_on_new_artist = false` → keine Vorschläge. Einträge, deren Werte nicht in die
/// generierten Typen passen, werden übersprungen.
pub fn suggestions(
    entries: &[UnorganizedEntry],
    cfg: &SorterConfig,
    artists: &ArtistIndex,
    new_artist: &str,
) -> Vec<SortSuggestedV1> {
    if !cfg.suggest_on_new_artist {
        return Vec::new();
    }
    let Some(wanted) = artists.resolve(new_artist) else {
        return Vec::new();
    };
    entries
        .iter()
        .filter_map(|e| suggestion(e, cfg, artists, wanted))
        .collect()
}

fn suggestion(
    entry: &UnorganizedEntry,
    cfg: &SorterConfig,
    artists: &ArtistIndex,
    wanted: &str,
) -> Option<SortSuggestedV1> {
    let mut input = NameInput::new(&entry.original_name);
    if let Some(p) = entry.parent_folder.as_deref() {
        input = input.with_parent(p);
    }
    let outcome = naming::analyze(input, cfg, artists);
    let Outcome::Sorted { artist, title, .. } = &outcome else {
        return None;
    };
    if artist != wanted {
        return None;
    }
    let ext = entry
        .path
        .rsplit('/')
        .next()
        .and_then(|f| f.rsplit_once('.'))
        .map_or(naming::LIBRARY_EXTENSION, |(_, e)| e);
    let converted = (|| -> Result<SortSuggestedV1, String> {
        Ok(SortSuggestedV1 {
            video_id: VideoId(
                entry
                    .video_id
                    .as_str()
                    .try_into()
                    .map_err(|e: vp_common::generated::error::ConversionError| e.to_string())?,
            ),
            artist: ArtistName::try_from(artist.as_str()).map_err(|e| e.to_string())?,
            title: title.as_str().try_into().map_err(|e| format!("{e}"))?,
            current_path: LogicalPath::try_from(entry.path.as_str()).map_err(|e| e.to_string())?,
            proposed_path: Some(
                LogicalPath::try_from(outcome.target_path_with_ext(cfg, ext).as_str())
                    .map_err(|e| e.to_string())?,
            ),
        })
    })();
    match converted {
        Ok(s) => Some(s),
        Err(detail) => {
            tracing::warn!(video_id = %entry.video_id, %detail, "suggestion skipped");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::naming::{Artist, MatchConfig};

    fn entry(id: &str, name: &str, parent: Option<&str>) -> UnorganizedEntry {
        UnorganizedEntry {
            video_id: id.into(),
            path: format!("library/_Unsortiert/{name}"),
            original_name: name.into(),
            parent_folder: parent.map(Into::into),
        }
    }

    const A: &str = "01JD7W3K5Q8Z9X2M4N6P8R0T1A";
    const B: &str = "01JD7W3K5Q8Z9X2M4N6P8R0T1B";
    const C: &str = "01JD7W3K5Q8Z9X2M4N6P8R0T1C";
    const D: &str = "01JD7W3K5Q8Z9X2M4N6P8R0T1D";

    fn index(artists: &[Artist]) -> ArtistIndex {
        ArtistIndex::new(artists, MatchConfig::default())
    }

    #[test]
    fn suggests_exactly_the_matching_videos() {
        let cfg = SorterConfig::default();
        let artists = index(&[Artist::new("Lena Muster").with_aliases(["LM"])]);
        let entries = [
            entry(A, "Lena Muster - Sommerlied.mp4", None), // separator
            entry(B, "lena muster Winterlied.mp4", None),   // artist list
            entry(C, "LM - Herbst.mp4", None),              // alias
            entry(D, "Anderer Titel.mp4", None),            // no match
            entry("01JD7W3K5Q8Z9X2M4N6P8R0T1E", "Bob - Lied.mp4", None), // other artist
        ];
        let s = suggestions(&entries, &cfg, &artists, "Lena Muster");
        let ids: Vec<_> = s.iter().map(|x| x.video_id.0.to_string()).collect();
        assert_eq!(ids, [A, B, C]);
        assert_eq!(&**s[0].artist, "Lena Muster");
        assert_eq!(&**s[0].title, "Sommerlied");
        assert_eq!(
            s[0].proposed_path.as_ref().map(|p| p.to_string()),
            Some("library/jkl/Lena Muster/Sommerlied.mp4".into())
        );
        assert_eq!(
            s[0].current_path.to_string(),
            "library/_Unsortiert/Lena Muster - Sommerlied.mp4"
        );
    }

    #[test]
    fn parent_folder_hint_is_used_when_enabled() {
        let cfg = SorterConfig {
            inbox_parent_folder_as_artist_hint: true,
            ..SorterConfig::default()
        };
        let artists = index(&[Artist::new("Lena Muster")]);
        let entries = [entry(A, "Unbekannt.mp4", Some("Lena Muster"))];
        assert_eq!(
            suggestions(&entries, &cfg, &artists, "Lena Muster").len(),
            1
        );
    }

    #[test]
    fn disabled_or_unknown_artist_gives_nothing() {
        let artists = index(&[Artist::new("Lena Muster")]);
        let entries = [entry(A, "Lena Muster - Lied.mp4", None)];
        let off = SorterConfig {
            suggest_on_new_artist: false,
            ..SorterConfig::default()
        };
        assert!(suggestions(&entries, &off, &artists, "Lena Muster").is_empty());
        assert!(suggestions(&entries, &SorterConfig::default(), &artists, "Nobody").is_empty());
    }
}
