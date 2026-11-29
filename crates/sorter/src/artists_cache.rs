//! Künstlerliste des Sorters: beim Start über `vp.catalog.artists.list` geladen, danach über
//! `vp.artist.added`/`renamed`/`merged` aktuell gehalten (Design-Doc 7.3).

use std::sync::{Arc, Mutex, RwLock};

use vp_common::generated::{
    ArtistAddedV1, ArtistMergedV1, ArtistRenamedV1, CatalogArtistsListRequestV1,
};
use vp_common::nats::{QueryClient, QueryError};

use crate::naming::{Artist, ArtistIndex, MatchConfig};

/// Änderung an der Künstlerliste.
#[derive(Debug, Clone, PartialEq)]
pub enum ArtistEvent {
    Added(ArtistAddedV1),
    Renamed(ArtistRenamedV1),
    Merged(ArtistMergedV1),
}

/// Künstlerliste mit gebautem Suchindex. Lesen liefert einen unveränderlichen Snapshot.
#[derive(Debug)]
pub struct ArtistCache {
    index: RwLock<Arc<ArtistIndex>>,
    list: Mutex<Vec<Artist>>,
    cfg: Mutex<MatchConfig>,
    loaded: Mutex<bool>,
}

impl Default for ArtistCache {
    fn default() -> Self {
        Self::new(MatchConfig::default())
    }
}

impl ArtistCache {
    pub fn new(cfg: MatchConfig) -> Self {
        Self {
            index: RwLock::new(Arc::new(ArtistIndex::new(&[], cfg))),
            list: Mutex::new(Vec::new()),
            cfg: Mutex::new(cfg),
            loaded: Mutex::new(false),
        }
    }

    /// Lädt die Liste vom Catalog und ersetzt den Inhalt. Bei Fehler bleibt der Cache unverändert.
    pub async fn load<Q: QueryClient>(&self, q: &Q, cfg: MatchConfig) -> Result<(), QueryError> {
        let resp = q.request(&CatalogArtistsListRequestV1::default()).await?;
        let artists = resp
            .artists
            .into_iter()
            .map(|a| {
                Artist::new(a.name.to_string())
                    .with_aliases(a.aliases.iter().map(|x| x.to_string()))
            })
            .collect();
        *lock(&self.cfg) = cfg;
        *lock(&self.list) = artists;
        self.rebuild();
        *lock(&self.loaded) = true;
        Ok(())
    }

    /// Wurde die Liste mindestens einmal geladen?
    pub fn is_loaded(&self) -> bool {
        *lock(&self.loaded)
    }

    /// Baut den Index mit neuer Vergleichskonfiguration neu.
    pub fn set_match_config(&self, cfg: MatchConfig) {
        *lock(&self.cfg) = cfg;
        self.rebuild();
    }

    /// Wendet ein Künstler-Event an und baut den Index neu.
    pub fn apply(&self, ev: &ArtistEvent) {
        {
            let mut list = lock(&self.list);
            match ev {
                ArtistEvent::Added(a) => {
                    let name = a.name.to_string();
                    if find(&list, &name).is_none() {
                        list.push(
                            Artist::new(name)
                                .with_aliases(a.aliases.iter().flatten().map(|x| x.to_string())),
                        );
                    }
                }
                ArtistEvent::Renamed(r) => {
                    let (old, new) = (r.old_name.to_string(), r.new_name.to_string());
                    if let Some(i) = find(&list, &old) {
                        let artist = &mut list[i];
                        artist.name = new;
                        if r.keep_old_name_as_alias && !artist.aliases.contains(&old) {
                            artist.aliases.push(old);
                        }
                    }
                }
                ArtistEvent::Merged(m) => {
                    let target = m.target_name.to_string();
                    let mut absorbed: Vec<String> = Vec::new();
                    for src in &m.source_names {
                        let src = src.to_string();
                        if src == target {
                            continue;
                        }
                        if let Some(i) = find(&list, &src) {
                            let gone = list.remove(i);
                            absorbed.extend(gone.aliases);
                        }
                        absorbed.push(src);
                    }
                    let i = match find(&list, &target) {
                        Some(i) => i,
                        None => {
                            list.push(Artist::new(target.clone()));
                            list.len() - 1
                        }
                    };
                    for name in absorbed {
                        if name != target && !list[i].aliases.contains(&name) {
                            list[i].aliases.push(name);
                        }
                    }
                }
            }
        }
        self.rebuild();
    }

    pub fn snapshot(&self) -> Arc<ArtistIndex> {
        self.index.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn rebuild(&self) {
        let cfg = *lock(&self.cfg);
        let index = Arc::new(ArtistIndex::new(&lock(&self.list), cfg));
        *self.index.write().unwrap_or_else(|e| e.into_inner()) = index;
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn find(list: &[Artist], name: &str) -> Option<usize> {
    list.iter().position(|a| a.name == name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use vp_common::generated::CatalogArtistsListResponseV1;
    use vp_common::nats::MockQueryClient;

    fn list(artists: serde_json::Value) -> MockQueryClient {
        let resp: CatalogArtistsListResponseV1 = serde_json::from_value(json!({
            "artists": artists, "generated_at": "2026-11-29T10:00:00Z"
        }))
        .unwrap();
        MockQueryClient::new().with_response::<CatalogArtistsListRequestV1>(resp)
    }

    fn item(id: u64, name: &str, aliases: &[&str]) -> serde_json::Value {
        json!({ "id": id, "name": name, "aliases": aliases,
                "match_key": name.to_lowercase(), "source": "import" })
    }

    fn added(name: &str, aliases: &[&str]) -> ArtistEvent {
        ArtistEvent::Added(
            serde_json::from_value(json!({
                "name": name, "match_key": name.to_lowercase(), "source": "separator",
                "aliases": aliases
            }))
            .unwrap(),
        )
    }

    #[tokio::test]
    async fn loads_names_and_aliases() {
        let q = list(json!([item(1, "Lena Muster", &["L. Muster"])]));
        let cache = ArtistCache::default();
        assert!(!cache.is_loaded());
        cache.load(&q, MatchConfig::default()).await.unwrap();
        assert!(cache.is_loaded());
        let idx = cache.snapshot();
        assert_eq!(idx.resolve("lena muster"), Some("Lena Muster"));
        assert_eq!(idx.resolve("L. Muster"), Some("Lena Muster"));
    }

    #[tokio::test]
    async fn unreachable_catalog_leaves_cache_empty() {
        let cache = ArtistCache::default();
        let err = cache
            .load(&MockQueryClient::new(), MatchConfig::default())
            .await
            .unwrap_err();
        assert!(err.is_retryable());
        assert!(!cache.is_loaded());
        assert_eq!(cache.snapshot().resolve("Lena Muster"), None);
    }

    #[test]
    fn added_is_idempotent_by_name() {
        let cache = ArtistCache::default();
        cache.apply(&added("Lena Muster", &["LM"]));
        cache.apply(&added("Lena Muster", &["Other"]));
        let idx = cache.snapshot();
        assert_eq!(idx.resolve("LM"), Some("Lena Muster"));
        assert_eq!(idx.resolve("Other"), None);
    }

    #[test]
    fn renamed_keeps_old_name_as_alias() {
        let cache = ArtistCache::default();
        cache.apply(&added("Lena Muster", &[]));
        cache.apply(&ArtistEvent::Renamed(
            serde_json::from_value(json!({
                "old_name": "Lena Muster", "new_name": "Lena Beispiel", "match_key": "lena beispiel"
            }))
            .unwrap(),
        ));
        let idx = cache.snapshot();
        assert_eq!(idx.resolve("Lena Beispiel"), Some("Lena Beispiel"));
        assert_eq!(idx.resolve("Lena Muster"), Some("Lena Beispiel"));
    }

    #[test]
    fn renamed_without_alias_forgets_old_name() {
        let cache = ArtistCache::default();
        cache.apply(&added("Lena Muster", &[]));
        cache.apply(&ArtistEvent::Renamed(
            serde_json::from_value(json!({
                "old_name": "Lena Muster", "new_name": "Lena Beispiel",
                "match_key": "lena beispiel", "keep_old_name_as_alias": false
            }))
            .unwrap(),
        ));
        let idx = cache.snapshot();
        assert_eq!(idx.resolve("Lena Beispiel"), Some("Lena Beispiel"));
        assert_eq!(idx.resolve("Lena Muster"), None);
    }

    #[test]
    fn merged_moves_sources_and_their_aliases_to_target() {
        let cache = ArtistCache::default();
        cache.apply(&added("Lena Muster", &[]));
        cache.apply(&added("L. Muster", &["Lena M"]));
        cache.apply(&ArtistEvent::Merged(
            serde_json::from_value(json!({
                "source_names": ["L. Muster"], "target_name": "Lena Muster"
            }))
            .unwrap(),
        ));
        let idx = cache.snapshot();
        assert_eq!(idx.resolve("L. Muster"), Some("Lena Muster"));
        assert_eq!(idx.resolve("Lena M"), Some("Lena Muster"));
    }

    #[test]
    fn match_config_change_rebuilds_index() {
        let cache = ArtistCache::default();
        cache.apply(&added("Lena Muster", &[]));
        assert_eq!(cache.snapshot().resolve("LENA MUSTER"), Some("Lena Muster"));
        cache.set_match_config(MatchConfig {
            case_insensitive: false,
            ..MatchConfig::default()
        });
        assert_eq!(cache.snapshot().resolve("LENA MUSTER"), None);
    }
}
