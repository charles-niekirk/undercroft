//! HM Land Registry Price Paid Data (England and Wales): the sales recorded
//! in the property's postcode, and the property's own where its address can
//! be matched.
//!
//! # How it reads
//!
//! One SPARQL query per postcode (`GET /landregistry/query?query=`), cached
//! for [`TTL`] (7 days) under `postcode/v1/<postcode>`. It asks for every sale
//! in the postcode, newest first, and for one more than
//! [`MAX_SALES`]: a postcode with more is read as its newest
//! [`MAX_SALES`] and every card says the older ones are missing, so a cut-off
//! result never reads as the whole history.
//!
//! # Matching the property
//!
//! Price Paid Data has no UPRN (checked against the endpoint in December
//! 2026; HM Land Registry's UPRN look-up tables are a separate download, see
//! `docs/SOURCES.md`). So at building precision the source reads the address
//! on the Energy Performance Certificate registered for the UPRN, through the
//! deployment's one [`Epc`] client and EPC's own cache entry, and matches it
//! on SAON and PAON (see [`matching`]). The match is strict: when it fails or
//! is ambiguous, or the address is not known, the cards show the postcode's
//! sales and say why ([`classify`]).
//!
//! The EPC address is licensed for energy-efficiency purposes only and is
//! personal data: it is used here only to match, held in memory for the one
//! report, and never shown, logged or cached under this source.
//!
//! # Licence
//!
//! OGL, with the attribution HM Land Registry asks for. The address fields
//! are Royal Mail PAF data via OS `AddressBase`, which Royal Mail and OS permit
//! for personal and non-commercial use and for displaying residential
//! property price information; any other use needs Royal Mail's permission.
//! Every card that shows addresses says so ([`ADDRESS_CAVEAT`]), and so do the
//! [`attributions`].

mod classify;
mod client;
mod matching;
mod model;

use std::time::Duration;

use undercroft_cache::Fetched;
use undercroft_core::{
    Attribution, CatchCard, Category, Country, OGL_V3, SourceId, SourceRef, UnavailableReason,
};
use undercroft_engine::{
    Fetcher, ReportContext, Retrieval, Source, SourceError, StandIn, coverage,
};
use undercroft_upstream::{BreakerState, RateLimit, Url};

pub use classify::{
    ADDRESS_CAVEAT, CATEGORY_B_CAVEAT, COVERAGE_CAVEAT, LEASE_CAVEAT, LEASEHOLD_CARD, MATCH_CAVEAT,
    MAX_LISTED, NEW_BUILD_CARD, NON_STANDARD_CARD, QUICK_RESALE_CARD, SALES_CARD, SALES_TITLE,
};
pub use client::{DEFAULT_ENDPOINT, DEFAULT_RATE_LIMIT, MAX_SALES};
pub use matching::{PropertyAddress, PropertyMatch, match_property};
pub use model::{PropertyType, Sale, SaleAddress, SaleCategory, Sales, Tenure};

use crate::epc::Epc;
use crate::{SourcesConfig, SourcesError};

/// How long a postcode's sales are kept. Price Paid Data is published
/// monthly, so a week is fresh enough (SOURCES.md).
pub const TTL: Duration = Duration::from_hours(7 * 24);

/// Where a sale can be checked: HM Land Registry's own Price Paid search.
pub const SEARCH_URL: &str = "https://landregistry.data.gov.uk/app/ppd";

/// Where the data and its terms are published.
pub const DATA_URL: &str =
    "https://www.gov.uk/government/statistical-data-sets/price-paid-data-downloads";

pub(crate) fn source_ref() -> SourceRef {
    SourceRef::new(
        SourceId::HmlrPricePaid,
        "Price Paid Data",
        SEARCH_URL,
        OGL_V3,
    )
}

/// The attribution HM Land Registry asks for ("If you use or publish our
/// Price Paid Data, you must add the following attribution statement", word
/// for word, year included), and the terms of its address data.
pub fn attributions() -> Vec<Attribution> {
    vec![
        Attribution {
            text: "Contains HM Land Registry data © Crown copyright and database right 2021. \
                   This data is licensed under the Open Government Licence v3.0."
                .into(),
            url: Some(DATA_URL.into()),
        },
        Attribution {
            text: ADDRESS_NOTICE.into(),
            url: Some(DATA_URL.into()),
        },
    ]
}

/// The terms of Price Paid Data's address fields, as HM Land Registry
/// states them (December 2026).
pub const ADDRESS_NOTICE: &str = "Price Paid Data contains address data processed against \
    Ordnance Survey's AddressBase Premium product, which incorporates Royal Mail's PAF® \
    database (Address Data). Royal Mail and Ordnance Survey permit the use of the Address Data \
    for personal and/or non-commercial use, and to display it for the purpose of providing \
    residential property price information services. Any other use of the Address Data needs \
    Royal Mail's permission (address.management@royalmail.com).";

/// What is known of the chosen property's address, to match sales against.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Property {
    /// No property was chosen: the report is at postcode precision.
    NotChosen,
    /// A property was chosen (by UPRN), but its address is not known.
    Unknown(Unknown),
    /// The address on the EPC registered for the property's UPRN.
    Address(PropertyAddress),
}

/// Why the chosen property's address is not known.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unknown {
    /// No EPC token.
    EpcNotConfigured,
    /// The EPC register did not answer.
    EpcUnavailable(UnavailableReason),
    /// The register has no certificate for the UPRN.
    NoCertificate,
    /// The register has certificates for this many different addresses
    /// under the UPRN (an address-matching collision).
    SeveralAddresses(usize),
    /// The certificate's postcode is not the report's.
    OtherPostcode,
}

/// What [`PricePaid::fetch`](Source::fetch) hands to classify.
#[derive(Debug, Clone)]
pub struct Found {
    pub sales: Sales,
    pub property: Property,
}

/// The Price Paid source.
#[derive(Debug, Clone)]
pub struct PricePaid {
    client: client::PricePaidClient,
    epc: Epc,
    ttl: Duration,
}

impl PricePaid {
    /// The source for the real endpoint, or for
    /// [`Overrides::price_paid_url`](crate::Overrides::price_paid_url) in a
    /// test. `epc` should be the deployment's one [`Epc::new`], whose rate
    /// limit it shares.
    pub fn new(config: &SourcesConfig, epc: Epc) -> Result<Self, SourcesError> {
        match &config.overrides.price_paid_url {
            // A mock server, called directly whatever the fixture mode, as
            // every override is.
            Some(url) => {
                let upstream = undercroft_upstream::UpstreamConfig {
                    fixtures: undercroft_upstream::FixtureMode::Off,
                    ..config.upstream.clone()
                };
                Self::build(&upstream, Some(url), epc, DEFAULT_RATE_LIMIT)
            }
            None => Self::build(&config.upstream, None, epc, DEFAULT_RATE_LIMIT),
        }
    }

    /// Calls `endpoint` instead (e.g. a mock server), with its own rate limit.
    pub fn with_endpoint(
        config: &undercroft_upstream::UpstreamConfig,
        endpoint: &Url,
        epc: Epc,
        rate_limit: RateLimit,
    ) -> Result<Self, SourcesError> {
        Self::build(config, Some(endpoint), epc, rate_limit)
    }

    fn build(
        config: &undercroft_upstream::UpstreamConfig,
        endpoint: Option<&Url>,
        epc: Epc,
        rate_limit: RateLimit,
    ) -> Result<Self, SourcesError> {
        Ok(Self {
            client: client::PricePaidClient::new(config, endpoint, rate_limit)?,
            epc,
            ttl: TTL,
        })
    }

    /// Keeps a postcode's sales for `ttl` instead of [`TTL`]. For tests.
    #[must_use]
    pub fn with_ttl(mut self, ttl: Duration) -> Self {
        self.ttl = ttl;
        self
    }

    /// The chosen property's address, from the EPC registered for its UPRN.
    async fn property(&self, ctx: &ReportContext, fx: &Fetcher) -> Property {
        let Some(uprn) = ctx.uprn else {
            return Property::NotChosen;
        };
        // Read as EPC's own entry: EPC's cache key and retention ceiling, and
        // the EPC client's own TTL (`search_uprn` passes it to `cached_for`).
        let epc_fx = fx.for_source(SourceId::Epc, crate::epc::TTL);
        let results = match self.epc.search_uprn(&epc_fx, uprn).await {
            Ok(results) => results,
            Err(SourceError::NotConfigured) => return Property::Unknown(Unknown::EpcNotConfigured),
            Err(err) => {
                // The next report may read it: do not cache this one.
                fx.mark_incomplete();
                return Property::Unknown(Unknown::EpcUnavailable(err.unavailable_reason()));
            }
        };
        if results.certificates.is_empty() {
            if results.skipped > 0 {
                fx.mark_incomplete();
                return Property::Unknown(Unknown::EpcUnavailable(
                    UnavailableReason::UpstreamError,
                ));
            }
            return Property::Unknown(Unknown::NoCertificate);
        }
        let mut addresses: Vec<(Vec<String>, String)> = results
            .certificates
            .iter()
            .map(|c| {
                let lines = matching::words(&c.address.lines().join(" "));
                let postcode = c.address.postcode().unwrap_or_default().replace(' ', "");
                (lines, postcode.to_uppercase())
            })
            .collect();
        addresses.sort();
        addresses.dedup();
        if addresses.len() > 1 {
            return Property::Unknown(Unknown::SeveralAddresses(addresses.len()));
        }
        let report_postcode = ctx.query.postcode.as_str().replace(' ', "");
        let latest = &results.certificates[0].address;
        // A certificate without a postcode is still under this UPRN, which
        // ONSUD places in this postcode.
        if !addresses[0].1.is_empty() && addresses[0].1 != report_postcode {
            return Property::Unknown(Unknown::OtherPostcode);
        }
        Property::Address(PropertyAddress::from_lines(latest.lines()))
    }
}

impl Source for PricePaid {
    type Payload = Found;

    fn id(&self) -> SourceId {
        SourceId::HmlrPricePaid
    }

    fn jurisdictions(&self) -> &'static [Country] {
        coverage::ENGLAND_AND_WALES
    }

    fn ttl(&self) -> Duration {
        self.ttl
    }

    fn timeout(&self) -> Duration {
        Duration::from_secs(5)
    }

    fn breakers(&self) -> Vec<BreakerState> {
        vec![self.client.breaker_state()]
    }

    fn stand_in(&self) -> StandIn {
        StandIn::new(
            SALES_CARD,
            Category::PriceHistory,
            SALES_TITLE,
            source_ref(),
        )
    }

    fn attributions(&self) -> Vec<Attribution> {
        attributions()
    }

    async fn fetch(&self, ctx: &ReportContext, fx: &Fetcher) -> Result<Found, SourceError> {
        let postcode = ctx.query.postcode.clone();
        let key = format!("postcode/v1/{postcode}");
        let client = self.client.clone();
        let sales = fx.cached_for(&key, self.ttl, move |deadline| async move {
            Ok(Fetched::new(client.sales(&postcode, deadline).await?))
        });
        let (sales, property) = tokio::join!(sales, self.property(ctx, fx));
        Ok(Found {
            sales: sales?,
            property,
        })
    }

    fn classify(
        &self,
        _ctx: &ReportContext,
        found: Found,
        retrieval: &Retrieval,
    ) -> Vec<CatchCard> {
        classify::cards(&found.sales, &found.property, retrieval)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_attribution_is_hm_land_registrys_and_names_the_address_terms() {
        let attributions = attributions();
        assert!(
            attributions[0]
                .text
                .starts_with("Contains HM Land Registry data")
        );
        assert!(
            attributions[0]
                .text
                .contains("Open Government Licence v3.0")
        );
        assert!(attributions[1].text.contains("Royal Mail"));
        assert!(attributions[1].text.contains("non-commercial"));
    }
}
