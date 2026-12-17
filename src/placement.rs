//! Where an incoming listing goes: refresh its own event, merge into
//! another, or insert a new one; and which side of a merge leads.
//!
//! Everything here is pure (no I/O) so each case is unit-testable;
//! `repo::upsert_event` loads the [`Facts`] (and, only when [`decide`]
//! finds no direct target, the fuzzy [`Candidate`]s), then applies the
//! [`Placement`].

use chrono::{DateTime, Utc};
use std::collections::HashSet;
use uuid::Uuid;

use crate::matching::TitleScore;
use crate::model::{OverrideAction, SourceKind};

/// What `events.merge_overrides` says about this listing.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Overrides {
    never: HashSet<Uuid>,
    force: Option<Uuid>,
}

impl Overrides {
    /// From `(action, partner's event id)` pairs, oldest first: the
    /// never-merge partners, and the first force-merge partner that is not
    /// also a never-merge one.
    pub fn new(pairs: &[(OverrideAction, Uuid)]) -> Self {
        let never: HashSet<Uuid> = pairs
            .iter()
            .filter(|(action, _)| *action == OverrideAction::NeverMerge)
            .map(|(_, id)| *id)
            .collect();
        let force = pairs
            .iter()
            .find(|(action, id)| *action == OverrideAction::ForceMerge && !never.contains(id))
            .map(|(_, id)| *id);
        Overrides { never, force }
    }

    pub fn forbids(&self, id: Uuid) -> bool {
        self.never.contains(&id)
    }

    /// `id`, unless a never-merge override excludes it.
    pub fn allowed(&self, id: Option<Uuid>) -> Option<Uuid> {
        id.filter(|id| !self.forbids(*id))
    }
}

/// The facts the upsert transaction loads before placing a listing.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Facts {
    pub overrides: Overrides,
    /// The event this `(source, source_event_id)` is linked to, if any
    /// (before overrides).
    pub linked: Option<Uuid>,
    /// The event holding the listing's dedupe key (after
    /// [`never_merge_key`]).
    pub holder: Option<Uuid>,
    /// Other sources link to the linked event (false when there is none or
    /// a never-merge override excludes it).
    pub shared: bool,
}

/// An existing event the listing fuzzily matches (`matching::match_score`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Candidate {
    pub id: Uuid,
    pub created_at: DateTime<Utc>,
    pub score: TitleScore,
}

/// Where the listing goes. Never-merge partners' events are never a
/// target other than through [`Placement::ForceMerge`] (which skips them too).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Placement {
    /// 1. A force-merge override partner's event: merged.
    ForceMerge(Uuid),
    /// 2. The linked event, when this source is its sole owner and the key
    ///    is free or still its own: refreshed with the new values (the
    ///    source owns its copy, so title/date corrections apply).
    Refresh(Uuid),
    /// 3./4. The event holding the key: the linked one when shared and
    ///    still holding it (no flip-flopping between sources' spellings),
    ///    else e.g. another source's. Merged.
    Merge(Uuid),
    /// 5. No key match, but the linked event still fuzzily matches: merged.
    KeepInPlace(Uuid),
    /// 5. No key match: the best fuzzy match (highest title dice, then
    ///    oldest, then lowest id), merged.
    FuzzyMerge { id: Uuid, score: TitleScore },
    /// 6. Nothing matches: a new event (a listing that no longer matches
    ///    its shared event is split off).
    Insert,
}

/// Cases 1–4 ([`Placement::ForceMerge`], [`Placement::Refresh`],
/// [`Placement::Merge`]); `None` when only a fuzzy match can place the
/// listing, so the caller loads candidates for [`decide_fuzzy`].
pub fn decide(facts: &Facts) -> Option<Placement> {
    if let Some(id) = facts.overrides.force {
        return Some(Placement::ForceMerge(id));
    }
    let linked = facts.overrides.allowed(facts.linked);
    if let Some(l) = linked.filter(|l| !facts.shared && facts.holder.is_none_or(|h| h == *l)) {
        return Some(Placement::Refresh(l));
    }
    facts.holder.map(Placement::Merge)
}

/// Cases 5–6 ([`Placement::KeepInPlace`], [`Placement::FuzzyMerge`],
/// [`Placement::Insert`]) over the matching candidates, in any order.
pub fn decide_fuzzy(facts: &Facts, candidates: &[Candidate]) -> Placement {
    let mut matches: Vec<&Candidate> = candidates
        .iter()
        .filter(|c| !facts.overrides.forbids(c.id))
        .collect();
    if let Some(l) = facts
        .overrides
        .allowed(facts.linked)
        .filter(|l| matches.iter().any(|c| c.id == *l))
    {
        return Placement::KeepInPlace(l);
    }
    matches.sort_by(|a, b| {
        b.score
            .dice
            .total_cmp(&a.score.dice)
            .then(a.created_at.cmp(&b.created_at))
            .then(a.id.cmp(&b.id))
    });
    match matches.first() {
        Some(c) => Placement::FuzzyMerge {
            id: c.id,
            score: c.score,
        },
        None => Placement::Insert,
    }
}

/// The listing-specific dedupe key to use when a never-merge partner holds
/// `dedupe_key`: the key index is UNIQUE, so the two listings can only
/// coexist under different keys.
pub fn never_merge_key(
    dedupe_key: &str,
    holder: Option<Uuid>,
    overrides: &Overrides,
    source_id: i64,
    source_event_id: &str,
) -> Option<String> {
    holder
        .filter(|h| overrides.forbids(*h))
        .map(|_| format!("{dedupe_key}|{source_id}:{source_event_id}"))
}

/// `(site_wins, api_wins)` for merging a listing of a `kind` source: a
/// venue site wins dates, description and image when it leads the event
/// (`site_leads`: its own venue, no other owning site linked), an API wins
/// price and URL while no other API is linked (`other_same_kind`).
pub fn merge_precedence(kind: SourceKind, site_leads: bool, other_same_kind: bool) -> (bool, bool) {
    match kind {
        SourceKind::Scraper => (site_leads, false),
        SourceKind::Api => (false, !other_same_kind),
        SourceKind::Aggregator => (false, false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use OverrideAction::{ForceMerge, NeverMerge};

    const LINKED: Uuid = Uuid::from_u128(1);
    const HOLDER: Uuid = Uuid::from_u128(2);
    const OTHER: Uuid = Uuid::from_u128(3);

    fn t(s: &str) -> DateTime<Utc> {
        s.parse().unwrap()
    }

    fn facts(
        overrides: &[(OverrideAction, Uuid)],
        linked: Option<Uuid>,
        holder: Option<Uuid>,
        shared: bool,
    ) -> Facts {
        Facts {
            overrides: Overrides::new(overrides),
            linked,
            holder,
            shared,
        }
    }

    fn cand(id: u128, created_at: &str, dice: f64) -> Candidate {
        Candidate {
            id: Uuid::from_u128(id),
            created_at: t(created_at),
            score: TitleScore {
                jaccard: 0.5,
                dice,
                is_match: true,
            },
        }
    }

    fn fuzzy(id: u128, dice: f64) -> Placement {
        Placement::FuzzyMerge {
            id: Uuid::from_u128(id),
            score: TitleScore {
                jaccard: 0.5,
                dice,
                is_match: true,
            },
        }
    }

    #[test]
    fn force_merge_wins_over_everything() {
        let f = facts(&[(ForceMerge, OTHER)], Some(LINKED), Some(HOLDER), false);
        assert_eq!(decide(&f), Some(Placement::ForceMerge(OTHER)));
    }

    #[test]
    fn force_merge_takes_the_first_partner_not_never_merged() {
        let both = [(ForceMerge, OTHER), (NeverMerge, OTHER)];
        let mut reversed = both;
        reversed.reverse();
        for pairs in [both, reversed] {
            assert_eq!(decide(&facts(&pairs, None, None, false)), None);
        }
        let two = [(ForceMerge, HOLDER), (ForceMerge, OTHER)];
        assert_eq!(
            decide(&facts(&two, None, None, false)),
            Some(Placement::ForceMerge(HOLDER))
        );
    }

    #[test]
    fn sole_owner_refreshes_its_event_while_the_key_is_free_or_its_own() {
        for holder in [None, Some(LINKED)] {
            let f = facts(&[], Some(LINKED), holder, false);
            assert_eq!(decide(&f), Some(Placement::Refresh(LINKED)));
        }
    }

    #[test]
    fn shared_event_still_holding_the_key_is_merged() {
        let f = facts(&[], Some(LINKED), Some(LINKED), true);
        assert_eq!(decide(&f), Some(Placement::Merge(LINKED)));
    }

    #[test]
    fn another_key_holder_is_merged() {
        for (linked, shared) in [(Some(LINKED), false), (Some(LINKED), true), (None, false)] {
            let f = facts(&[], linked, Some(HOLDER), shared);
            assert_eq!(decide(&f), Some(Placement::Merge(HOLDER)));
        }
    }

    #[test]
    fn never_merged_linked_event_is_not_refreshed() {
        let never = [(NeverMerge, LINKED)];
        assert_eq!(decide(&facts(&never, Some(LINKED), None, false)), None);
        assert_eq!(
            decide(&facts(&never, Some(LINKED), Some(HOLDER), false)),
            Some(Placement::Merge(HOLDER))
        );
    }

    #[test]
    fn without_a_direct_target_placement_needs_candidates() {
        assert_eq!(decide(&facts(&[], Some(LINKED), None, true)), None);
        assert_eq!(decide(&facts(&[], None, None, false)), None);
    }

    #[test]
    fn linked_event_that_still_matches_stays_even_if_not_best() {
        let f = facts(&[], Some(LINKED), None, true);
        let cands = [
            cand(3, "2026-01-01T00:00:00Z", 0.95),
            cand(1, "2026-06-01T00:00:00Z", 0.7),
        ];
        assert_eq!(decide_fuzzy(&f, &cands), Placement::KeepInPlace(LINKED));
    }

    #[test]
    fn best_match_is_highest_dice_then_oldest_then_lowest_id() {
        let f = facts(&[], None, None, false);
        let cases = [
            (
                vec![
                    cand(10, "2026-01-01T00:00:00Z", 0.8),
                    cand(11, "2026-06-01T00:00:00Z", 0.9),
                ],
                fuzzy(11, 0.9),
            ),
            (
                vec![
                    cand(10, "2026-06-01T00:00:00Z", 0.9),
                    cand(11, "2026-01-01T00:00:00Z", 0.9),
                ],
                fuzzy(11, 0.9),
            ),
            (
                vec![
                    cand(11, "2026-01-01T00:00:00Z", 0.9),
                    cand(10, "2026-01-01T00:00:00Z", 0.9),
                ],
                fuzzy(10, 0.9),
            ),
        ];
        for (mut cands, want) in cases {
            assert_eq!(decide_fuzzy(&f, &cands), want);
            cands.reverse();
            assert_eq!(decide_fuzzy(&f, &cands), want);
        }
    }

    #[test]
    fn never_merge_partners_are_not_fuzzy_targets() {
        let never = [(NeverMerge, Uuid::from_u128(11))];
        let cands = [
            cand(11, "2026-01-01T00:00:00Z", 0.95),
            cand(12, "2026-01-01T00:00:00Z", 0.7),
        ];
        assert_eq!(
            decide_fuzzy(&facts(&never, None, None, false), &cands),
            fuzzy(12, 0.7)
        );
        let never_linked = [(NeverMerge, LINKED)];
        let cands = [
            cand(1, "2026-01-01T00:00:00Z", 0.95),
            cand(12, "2026-01-01T00:00:00Z", 0.7),
        ];
        assert_eq!(
            decide_fuzzy(&facts(&never_linked, Some(LINKED), None, false), &cands),
            fuzzy(12, 0.7)
        );
    }

    #[test]
    fn nothing_left_to_match_inserts() {
        let never = [(NeverMerge, OTHER)];
        let f = facts(&never, None, None, false);
        assert_eq!(decide_fuzzy(&f, &[]), Placement::Insert);
        assert_eq!(
            decide_fuzzy(&f, &[cand(3, "2026-01-01T00:00:00Z", 0.9)]),
            Placement::Insert
        );
    }

    #[test]
    fn never_merge_partner_holding_the_key_gets_a_listing_key() {
        let never = Overrides::new(&[(NeverMerge, HOLDER)]);
        assert_eq!(
            never_merge_key("k", Some(HOLDER), &never, 7, "abc").as_deref(),
            Some("k|7:abc")
        );
        assert_eq!(never_merge_key("k", Some(OTHER), &never, 7, "abc"), None);
        assert_eq!(never_merge_key("k", None, &never, 7, "abc"), None);
    }

    #[test]
    fn merge_precedence_by_source_kind() {
        use SourceKind::{Aggregator, Api, Scraper};
        let table = [
            (Scraper, true, false, (true, false)),
            (Scraper, true, true, (true, false)),
            (Scraper, false, false, (false, false)),
            (Scraper, false, true, (false, false)),
            (Api, false, false, (false, true)),
            (Api, true, false, (false, true)),
            (Api, false, true, (false, false)),
            (Api, true, true, (false, false)),
            (Aggregator, false, false, (false, false)),
            (Aggregator, true, false, (false, false)),
            (Aggregator, false, true, (false, false)),
            (Aggregator, true, true, (false, false)),
        ];
        for (kind, site_leads, other_same_kind, want) in table {
            assert_eq!(
                merge_precedence(kind, site_leads, other_same_kind),
                want,
                "{kind:?} site_leads={site_leads} other_same_kind={other_same_kind}"
            );
        }
    }
}
