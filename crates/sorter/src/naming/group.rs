//! Buchstabengruppe nach Design-Doc 7.1 (Logik in `vp_common::naming`).

use vp_common::naming::GroupConfig;

use super::config::SorterConfig;

/// Bestimmt die Buchstabengruppe eines Künstlers (siehe [`vp_common::naming::letter_group`]).
pub fn letter_group(artist: &str, cfg: &SorterConfig) -> String {
    let group_cfg = GroupConfig {
        letter_groups: cfg.letter_groups.clone(),
        other_group: cfg.other_group.clone(),
        articles: cfg.ignore_leading_articles.articles(),
    };
    vp_common::naming::letter_group(artist, &group_cfg)
}
