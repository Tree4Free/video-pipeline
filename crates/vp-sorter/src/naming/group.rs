//! Letter group of an artist (logic in `vp_core::naming`).

use vp_core::naming::GroupConfig;

use super::config::SorterConfig;

/// The letter group of an artist (see [`vp_core::naming::letter_group`]).
pub fn letter_group(artist: &str, cfg: &SorterConfig) -> String {
    let group_cfg = GroupConfig {
        letter_groups: cfg.letter_groups.clone(),
        other_group: cfg.other_group.clone(),
        articles: cfg.ignore_leading_articles.articles(),
    };
    vp_core::naming::letter_group(artist, &group_cfg)
}
