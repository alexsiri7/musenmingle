//! Event sources.
//!
//! A [`Source`] fetches [`RawEvent`]s through a [`FetchContext`] (which
//! enforces User-Agent, robots.txt and rate limits) and normalises each one
//! into a [`NewEvent`]. Adding a source: see `docs/adding-a-scraper.md`.

use async_trait::async_trait;

use crate::config::{Config, TICKETMASTER_API_KEY_ENV};
use crate::fetch::{FetchContext, FetchError};
use crate::model::{NewEvent, RawEvent};
use crate::repo::SourceRow;

pub mod artlogic;
pub mod barbican;
pub mod blackheath_halls;
pub mod cafe_oto;
pub mod camden_art_centre;
pub mod chisenhale_gallery;
pub mod clerkenwell_design_week;
pub mod club_606;
pub mod conway_hall;
pub mod courtauld;
pub mod design_museum;
pub mod english_national_opera;
pub mod estorick_collection;
pub mod foundling_museum;
pub mod four_corners;
pub mod garden_museum;
pub mod gasworks;
pub mod goldsmiths_cca;
pub mod handel_hendrix;
pub mod headstone_manor;
pub mod horse_hospital;
pub mod hunterian_museum;
pub mod ibraaz;
pub mod ica;
mod ical;
pub mod jsonld;
pub mod lisson_gallery;
pub mod london_review_bookshop;
pub mod luma;
pub mod lux;
pub mod mall_galleries;
pub mod nonclassical;
pub mod october_gallery;
pub mod old_royal_naval_college;
pub mod photographers_gallery;
pub mod royal_museums_greenwich;
pub mod serpentine;
pub mod sinfonia_smith_square;
pub mod soane_museum;
pub mod somerset_house;
pub mod south_london_gallery;
pub mod stone_nest;
pub mod tec;
pub mod the_old_church;
pub mod the_showroom;
pub mod ticketmaster;
pub mod two_temple_place;
pub mod union_chapel;
pub mod vam;
pub mod vortex_jazz_club;
pub mod wellcome_collection;
pub mod whitechapel_gallery;
pub mod william_morris_gallery;
pub mod william_morris_society;
pub mod wiltons_music_hall;

#[derive(Debug, thiserror::Error)]
pub enum SourceError {
    #[error(transparent)]
    Fetch(#[from] FetchError),
    #[error("parse error: {0}")]
    Parse(String),
    #[error("configuration error: {0}")]
    Config(String),
}

/// One source of events (an API or a scraper).
#[async_trait]
pub trait Source: Send + Sync {
    /// Stable key, matching `events.sources.key`.
    fn key(&self) -> &str;

    /// Fetch raw items. All network access MUST go through `ctx`.
    /// Non-fatal per-item problems should be reported with
    /// [`FetchContext::report_error`] rather than failing the whole fetch.
    async fn fetch(&self, ctx: &FetchContext) -> Result<Vec<RawEvent>, SourceError>;

    /// Normalise one raw item. `Ok(None)` means "not relevant, skip"
    /// (e.g. a concert from a general-purpose API); that is not an error.
    fn normalise(&self, raw: &RawEvent) -> Result<Option<NewEvent>, SourceError>;

    /// A longer fetch timeout than the run's `SOURCE_TIMEOUT_SECS`, for a
    /// source whose site asks for a slow rate. Only ever lengthens it.
    fn fetch_timeout(&self) -> Option<std::time::Duration> {
        None
    }

    /// What this source leaves out on purpose, in a sentence for the scraper
    /// QA judge (`crate::qa`), so it doesn't report deliberate skips as
    /// missed events. `None`: no scope note.
    fn qa_scope(&self) -> Option<&'static str> {
        None
    }

    /// The implementing type's path (`musenmingle::sources::<module>::<Type>`),
    /// used by the scraper QA check to notice code changes
    /// (`crate::qa::code`). Do not override.
    fn type_path(&self) -> &'static str {
        std::any::type_name::<Self>()
    }
}

/// Why a `events.sources` row could not be turned into a [`Source`].
/// Never contains secret values.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SkipReason {
    #[error("{0} not set")]
    MissingConfig(&'static str),
    #[error("invalid base_url: {0}")]
    InvalidBaseUrl(String),
    #[error("no implementation for this source key")]
    UnknownKey,
    #[error("invalid config: {0}")]
    InvalidConfig(String),
}

/// Build the implementation for a `events.sources` row: by its `platform`
/// when it has one (one implementation shared by many venue rows), else by
/// its `key`. Unknown keys or platforms, bad `base_url`s or `config`s and
/// missing credentials return a [`SkipReason`], which the runner records on
/// the source; a misconfigured source never blocks the others.
pub fn build(row: &SourceRow, config: &Config) -> Result<Box<dyn Source>, SkipReason> {
    let base =
        url::Url::parse(&row.base_url).map_err(|e| SkipReason::InvalidBaseUrl(e.to_string()))?;
    if let Some(platform) = row.platform.as_deref() {
        return match platform {
            artlogic::PLATFORM => Ok(Box::new(artlogic::Artlogic::from_row(
                &row.key,
                base,
                row.config.as_ref(),
            )?)),
            tec::PLATFORM => Ok(Box::new(tec::Tec::from_row(
                &row.key,
                base,
                row.config.as_ref(),
            )?)),
            luma::PLATFORM => Ok(Box::new(luma::Luma::from_row(
                &row.key,
                base,
                row.config.as_ref(),
            )?)),
            other => Err(SkipReason::InvalidConfig(format!(
                "unknown platform {other:?}"
            ))),
        };
    }
    match row.key.as_str() {
        ticketmaster::KEY => match &config.ticketmaster_api_key {
            Some(k) => Ok(Box::new(ticketmaster::Ticketmaster::new(base, k.clone()))),
            None => Err(SkipReason::MissingConfig(TICKETMASTER_API_KEY_ENV)),
        },
        barbican::KEY => Ok(Box::new(barbican::Barbican::new(base))),
        blackheath_halls::KEY => Ok(Box::new(blackheath_halls::BlackheathHalls::new(base))),
        cafe_oto::KEY => Ok(Box::new(cafe_oto::CafeOto::new(base))),
        camden_art_centre::KEY => Ok(Box::new(camden_art_centre::CamdenArtCentre::new(base))),
        clerkenwell_design_week::KEY => Ok(Box::new(
            clerkenwell_design_week::ClerkenwellDesignWeek::new(base),
        )),
        conway_hall::KEY => Ok(Box::new(conway_hall::ConwayHall::new(base))),
        courtauld::KEY => Ok(Box::new(courtauld::Courtauld::new(base))),
        serpentine::KEY => Ok(Box::new(serpentine::Serpentine::new(base))),
        sinfonia_smith_square::KEY => Ok(Box::new(
            sinfonia_smith_square::SinfoniaSmithSquare::new(base),
        )),
        design_museum::KEY => Ok(Box::new(design_museum::DesignMuseum::new(base))),
        estorick_collection::KEY => {
            Ok(Box::new(estorick_collection::EstorickCollection::new(base)))
        }
        foundling_museum::KEY => Ok(Box::new(foundling_museum::FoundlingMuseum::new(base))),
        four_corners::KEY => Ok(Box::new(four_corners::FourCorners::new(base))),
        garden_museum::KEY => Ok(Box::new(garden_museum::GardenMuseum::new(base))),
        goldsmiths_cca::KEY => Ok(Box::new(goldsmiths_cca::GoldsmithsCca::new(base))),
        handel_hendrix::KEY => Ok(Box::new(handel_hendrix::HandelHendrix::new(base))),
        headstone_manor::KEY => Ok(Box::new(headstone_manor::HeadstoneManor::new(base))),
        horse_hospital::KEY => Ok(Box::new(horse_hospital::HorseHospital::new(base))),
        hunterian_museum::KEY => Ok(Box::new(hunterian_museum::HunterianMuseum::new(base))),
        ibraaz::KEY => Ok(Box::new(ibraaz::Ibraaz::new(base))),
        lisson_gallery::KEY => Ok(Box::new(lisson_gallery::LissonGallery::new(base))),
        london_review_bookshop::KEY => Ok(Box::new(
            london_review_bookshop::LondonReviewBookshop::new(base),
        )),
        lux::KEY => Ok(Box::new(lux::Lux::new(base))),
        mall_galleries::KEY => Ok(Box::new(mall_galleries::MallGalleries::new(base))),
        nonclassical::KEY => Ok(Box::new(nonclassical::Nonclassical::new(base))),
        october_gallery::KEY => Ok(Box::new(october_gallery::OctoberGallery::new(base))),
        old_royal_naval_college::KEY => Ok(Box::new(
            old_royal_naval_college::OldRoyalNavalCollege::new(base),
        )),
        royal_museums_greenwich::KEY => Ok(Box::new(
            royal_museums_greenwich::RoyalMuseumsGreenwich::new(base),
        )),
        photographers_gallery::KEY => Ok(Box::new(
            photographers_gallery::PhotographersGallery::new(base),
        )),
        ica::KEY => Ok(Box::new(ica::Ica::new(base))),
        soane_museum::KEY => Ok(Box::new(soane_museum::SoaneMuseum::new(base))),
        somerset_house::KEY => Ok(Box::new(somerset_house::SomersetHouse::new(base))),
        south_london_gallery::KEY => Ok(Box::new(south_london_gallery::SouthLondonGallery::new(
            base,
        ))),
        stone_nest::KEY => Ok(Box::new(stone_nest::StoneNest::new(base))),
        union_chapel::KEY => Ok(Box::new(union_chapel::UnionChapel::new(base))),
        wiltons_music_hall::KEY => Ok(Box::new(wiltons_music_hall::WiltonsMusicHall::new(base))),
        english_national_opera::KEY => Ok(Box::new(
            english_national_opera::EnglishNationalOpera::new(base),
        )),
        the_old_church::KEY => Ok(Box::new(the_old_church::TheOldChurch::new(base))),
        the_showroom::KEY => Ok(Box::new(the_showroom::TheShowroom::new(base))),
        gasworks::KEY => Ok(Box::new(gasworks::Gasworks::new(base))),
        two_temple_place::KEY => Ok(Box::new(two_temple_place::TwoTemplePlace::new(base))),
        wellcome_collection::KEY => {
            Ok(Box::new(wellcome_collection::WellcomeCollection::new(base)))
        }
        whitechapel_gallery::KEY => {
            Ok(Box::new(whitechapel_gallery::WhitechapelGallery::new(base)))
        }
        william_morris_gallery::KEY => Ok(Box::new(
            william_morris_gallery::WilliamMorrisGallery::new(base),
        )),
        william_morris_society::KEY => Ok(Box::new(
            william_morris_society::WilliamMorrisSociety::new(base),
        )),
        chisenhale_gallery::KEY => Ok(Box::new(chisenhale_gallery::ChisenhaleGallery::new(base))),
        vam::KEY => Ok(Box::new(vam::Vam::new(base))),
        club_606::KEY => Ok(Box::new(club_606::Club606::new(base))),
        vortex_jazz_club::KEY => Ok(Box::new(vortex_jazz_club::VortexJazzClub::new(base))),
        _ => Err(SkipReason::UnknownKey),
    }
}

/// The venues a source speaks for, as declared by our code and its row's
/// `config` (never by what it scrapes): a venue site's dates, description,
/// image and hours win only for events at these venues (plus its
/// `display_name`; `repo::upsert_event`). Promoters, areas, APIs and
/// aggregators have none.
pub fn own_venues(row: &SourceRow) -> Vec<String> {
    if let Some(platform) = row.platform.as_deref() {
        return match platform {
            artlogic::PLATFORM => artlogic::ArtlogicConfig::from_json(row.config.as_ref())
                .map(|c| {
                    std::iter::once(c.venue.name)
                        .chain(c.locations.into_iter().filter_map(|l| l.name))
                        .collect()
                })
                .unwrap_or_default(),
            tec::PLATFORM => tec::TecConfig::from_json(row.config.as_ref())
                .map(|c| {
                    c.venue
                        .map(|v| v.name)
                        .into_iter()
                        .chain(c.own_venues)
                        .collect()
                })
                .unwrap_or_default(),
            _ => Vec::new(),
        };
    }
    let names: &[&str] = match row.key.as_str() {
        barbican::KEY => barbican::OWN_VENUES,
        blackheath_halls::KEY => blackheath_halls::OWN_VENUES,
        cafe_oto::KEY => cafe_oto::OWN_VENUES,
        camden_art_centre::KEY => camden_art_centre::OWN_VENUES,
        conway_hall::KEY => conway_hall::OWN_VENUES,
        courtauld::KEY => courtauld::OWN_VENUES,
        serpentine::KEY => serpentine::OWN_VENUES,
        sinfonia_smith_square::KEY => sinfonia_smith_square::OWN_VENUES,
        design_museum::KEY => design_museum::OWN_VENUES,
        estorick_collection::KEY => estorick_collection::OWN_VENUES,
        foundling_museum::KEY => foundling_museum::OWN_VENUES,
        four_corners::KEY => four_corners::OWN_VENUES,
        garden_museum::KEY => garden_museum::OWN_VENUES,
        goldsmiths_cca::KEY => goldsmiths_cca::OWN_VENUES,
        handel_hendrix::KEY => handel_hendrix::OWN_VENUES,
        headstone_manor::KEY => headstone_manor::OWN_VENUES,
        horse_hospital::KEY => horse_hospital::OWN_VENUES,
        hunterian_museum::KEY => hunterian_museum::OWN_VENUES,
        ibraaz::KEY => ibraaz::OWN_VENUES,
        lisson_gallery::KEY => lisson_gallery::OWN_VENUES,
        london_review_bookshop::KEY => london_review_bookshop::OWN_VENUES,
        lux::KEY => lux::OWN_VENUES,
        mall_galleries::KEY => mall_galleries::OWN_VENUES,
        october_gallery::KEY => october_gallery::OWN_VENUES,
        old_royal_naval_college::KEY => old_royal_naval_college::OWN_VENUES,
        royal_museums_greenwich::KEY => royal_museums_greenwich::OWN_VENUES,
        photographers_gallery::KEY => photographers_gallery::OWN_VENUES,
        ica::KEY => ica::OWN_VENUES,
        soane_museum::KEY => soane_museum::OWN_VENUES,
        somerset_house::KEY => somerset_house::OWN_VENUES,
        south_london_gallery::KEY => south_london_gallery::OWN_VENUES,
        stone_nest::KEY => stone_nest::OWN_VENUES,
        union_chapel::KEY => union_chapel::OWN_VENUES,
        wiltons_music_hall::KEY => wiltons_music_hall::OWN_VENUES,
        english_national_opera::KEY => english_national_opera::OWN_VENUES,
        the_old_church::KEY => the_old_church::OWN_VENUES,
        the_showroom::KEY => the_showroom::OWN_VENUES,
        gasworks::KEY => gasworks::OWN_VENUES,
        two_temple_place::KEY => two_temple_place::OWN_VENUES,
        wellcome_collection::KEY => wellcome_collection::OWN_VENUES,
        whitechapel_gallery::KEY => whitechapel_gallery::OWN_VENUES,
        william_morris_gallery::KEY => william_morris_gallery::OWN_VENUES,
        william_morris_society::KEY => william_morris_society::OWN_VENUES,
        chisenhale_gallery::KEY => chisenhale_gallery::OWN_VENUES,
        vam::KEY => vam::OWN_VENUES,
        club_606::KEY => club_606::OWN_VENUES,
        vortex_jazz_club::KEY => vortex_jazz_club::OWN_VENUES,
        _ => &[],
    };
    names.iter().map(|n| n.to_string()).collect()
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::config::RateLimitConfig;
    use crate::model::SourceKind;

    fn row(key: &str, base_url: &str) -> SourceRow {
        SourceRow {
            id: 1,
            key: key.into(),
            kind: SourceKind::Api,
            base_url: base_url.into(),
            domain: "example.com".into(),
            interval_minutes: 60,
            enabled: true,
            last_run_at: None,
            platform: None,
            config: None,
            may_be_empty: false,
            display_name: None,
        }
    }

    fn tec_row(key: &str, config: serde_json::Value) -> SourceRow {
        SourceRow {
            platform: Some(tec::PLATFORM.into()),
            config: Some(config),
            ..row(key, "https://venue.example/")
        }
    }

    fn test_config() -> Config {
        Config {
            database_url: String::new(),
            ticketmaster_api_key: None,
            github_token: None,
            github_repo: "owner/repo".into(),
            port: 0,
            rate_limit: RateLimitConfig::disabled(),
            source_timeout: Duration::from_secs(1),
            suggestions: Default::default(),
            cors_origins: Vec::new(),
            requesty_api_key: None,
            requesty_base_url: String::new(),
            enrich: Default::default(),
            qa: Default::default(),
            ntfy_topic: None,
            ntfy_base_url: String::new(),
            postcodes_io_base_url: String::new(),
            tiles_path: Default::default(),
            transit: crate::transit::TransitConfig::parse(Some("off"), None, None).unwrap(),
        }
    }

    fn skip_reason(row: &SourceRow) -> SkipReason {
        match build(row, &test_config()) {
            Ok(_) => panic!("{:?} unexpectedly built", row.key),
            Err(reason) => reason,
        }
    }

    #[test]
    fn unbuildable_rows_say_why() {
        let missing_key = skip_reason(&row(ticketmaster::KEY, "https://app.ticketmaster.com/"));
        assert_eq!(
            missing_key,
            SkipReason::MissingConfig(TICKETMASTER_API_KEY_ENV)
        );
        assert_eq!(missing_key.to_string(), "TICKETMASTER_API_KEY not set");

        assert_eq!(
            skip_reason(&row("nope", "https://example.com/")),
            SkipReason::UnknownKey
        );
        assert!(matches!(
            skip_reason(&row(barbican::KEY, "not a url")),
            SkipReason::InvalidBaseUrl(_)
        ));

        let invalid_config = |row: &SourceRow| match skip_reason(row) {
            SkipReason::InvalidConfig(why) => why,
            other => panic!("{:?}: {other:?}", row.key),
        };
        let unknown_platform = SourceRow {
            platform: Some("nope".into()),
            ..row("some-venue", "https://example.com/")
        };
        assert_eq!(
            invalid_config(&unknown_platform),
            r#"unknown platform "nope""#
        );
        assert!(
            invalid_config(&tec_row("tec-x", serde_json::json!({"api_pth": null})))
                .contains("unknown field `api_pth`")
        );
        assert!(
            invalid_config(&tec_row(
                "tec-x",
                serde_json::json!({"default_category": "film"})
            ))
            .contains("unknown variant `film`")
        );
        assert!(
            invalid_config(&tec_row("tec-x", serde_json::json!({"api_path": null})))
                .contains("neither api_path nor list_path")
        );
        let artlogic_without_config = SourceRow {
            platform: Some(artlogic::PLATFORM.into()),
            ..row("artlogic-x", "https://gallery.example/")
        };
        assert_eq!(
            invalid_config(&artlogic_without_config),
            "config is not set"
        );
    }

    #[test]
    fn platform_rows_own_the_venues_their_config_declares() {
        let artlogic = SourceRow {
            platform: Some(artlogic::PLATFORM.into()),
            config: Some(serde_json::json!({
                "venue": {"name": "Flowers Gallery"},
                "locations": [
                    {"match": "Cork Street"},
                    {"match": "Kingsland", "name": "Flowers Kingsland Road"}
                ],
                "elsewhere": [
                    {"match": "Somerset", "name": "Somerset House", "address": "Strand"}
                ]
            })),
            ..row("artlogic-x", "https://gallery.example/")
        };
        assert_eq!(
            own_venues(&artlogic),
            ["Flowers Gallery", "Flowers Kingsland Road"]
        );

        let tec = tec_row(
            "tec-x",
            serde_json::json!({
                "venue": {"name": "Housmans Bookshop"},
                "own_venues": ["Housmans Basement"]
            }),
        );
        assert_eq!(own_venues(&tec), ["Housmans Bookshop", "Housmans Basement"]);
        let several_sites = tec_row(
            "tec-x",
            serde_json::json!({"own_venues": ["Nunnery Gallery", "Lakeside Centre"]}),
        );
        assert_eq!(
            own_venues(&several_sites),
            ["Nunnery Gallery", "Lakeside Centre"]
        );
        assert!(own_venues(&tec_row("tec-x", serde_json::json!({}))).is_empty());

        let luma = SourceRow {
            platform: Some(luma::PLATFORM.into()),
            config: Some(serde_json::json!({"venue": {"name": "Somewhere"}})),
            ..row("luma-x", "https://lu.ma/")
        };
        assert!(own_venues(&luma).is_empty());
    }

    #[test]
    fn platform_rows_build_under_their_own_key() {
        let source = build(
            &tec_row("tec-some-venue", serde_json::json!({})),
            &test_config(),
        )
        .unwrap_or_else(|reason| panic!("{reason}"));
        assert_eq!(source.key(), "tec-some-venue");
    }

    #[test]
    fn built_sources_have_a_code_hash_of_their_own_file() {
        use crate::qa::code::{code_hash, module_of};
        let barbican = build(
            &row(barbican::KEY, "https://www.barbican.org.uk/"),
            &test_config(),
        )
        .unwrap_or_else(|reason| panic!("{reason}"));
        assert_eq!(module_of(barbican.type_path()), Some("barbican"));
        let hash = code_hash(barbican.as_ref());
        assert_eq!(hash.len(), 16);
        assert!(hash.chars().all(|c| c.is_ascii_hexdigit()));

        let tec = build(
            &tec_row("tec-some-venue", serde_json::json!({})),
            &test_config(),
        )
        .unwrap_or_else(|reason| panic!("{reason}"));
        assert_eq!(module_of(tec.type_path()), Some("tec"));
        assert_eq!(code_hash(tec.as_ref()).len(), 16);
        assert_ne!(code_hash(tec.as_ref()), hash);
    }
}
