//! The HM Land Registry SPARQL endpoint on one [`UpstreamClient`].

use std::time::Duration;

use undercroft_core::{Postcode, SourceId};
use undercroft_upstream::{
    BuildError, Instant, RateLimit, SourcePolicy, StatusCode, UpstreamClient, UpstreamConfig,
    UpstreamError, Url, header,
};

use super::model::{Sales, SparqlResults};

/// The public endpoint.
pub const DEFAULT_ENDPOINT: &str = "https://landregistry.data.gov.uk/landregistry/query";

/// The most sales read for one postcode, newest first. A postcode has a few
/// dozen at most, a large block of flats some hundreds. The query asks for
/// one more than this, so that a postcode with more is known to have been
/// cut short (and says so) rather than read as if every sale were there.
pub const MAX_SALES: usize = 1_000;

/// No published limit; the service asks for polite use. One request per
/// report, and the cache answers repeats for 7 days.
pub const DEFAULT_RATE_LIMIT: RateLimit = RateLimit::per_second(5).with_burst(10);

#[derive(Debug, Clone)]
pub(super) struct PricePaidClient {
    http: UpstreamClient,
    endpoint: String,
}

/// The query for every sale in `postcode`, newest first, on one line (it
/// goes in the URL, and in the fixture key).
///
/// `postcode` is a validated [`Postcode`]: letters, digits and one space, so
/// it cannot break out of the string literal.
pub(super) fn query(postcode: &Postcode) -> String {
    format!(
        "PREFIX lrppi: <http://landregistry.data.gov.uk/def/ppi/> \
         PREFIX lrcommon: <http://landregistry.data.gov.uk/def/common/> \
         SELECT ?id ?price ?date ?type ?estate ?new ?category \
         ?paon ?saon ?street ?locality ?town ?district ?county WHERE {{ \
         ?address lrcommon:postcode \"{postcode}\" . \
         ?sale lrppi:propertyAddress ?address ; lrppi:transactionId ?id ; \
         lrppi:pricePaid ?price ; lrppi:transactionDate ?date . \
         OPTIONAL {{ ?sale lrppi:propertyType ?type }} \
         OPTIONAL {{ ?sale lrppi:estateType ?estate }} \
         OPTIONAL {{ ?sale lrppi:newBuild ?new }} \
         OPTIONAL {{ ?sale lrppi:transactionCategory ?category }} \
         OPTIONAL {{ ?address lrcommon:paon ?paon }} \
         OPTIONAL {{ ?address lrcommon:saon ?saon }} \
         OPTIONAL {{ ?address lrcommon:street ?street }} \
         OPTIONAL {{ ?address lrcommon:locality ?locality }} \
         OPTIONAL {{ ?address lrcommon:town ?town }} \
         OPTIONAL {{ ?address lrcommon:district ?district }} \
         OPTIONAL {{ ?address lrcommon:county ?county }} \
         }} ORDER BY DESC(?date) ?id LIMIT {}",
        MAX_SALES + 1
    )
}

impl PricePaidClient {
    pub fn new(
        config: &UpstreamConfig,
        endpoint: Option<&Url>,
        rate_limit: RateLimit,
    ) -> Result<Self, BuildError> {
        let policy = SourcePolicy {
            // A postcode answers in under a second; the report's deadline is 6 s.
            timeout: Duration::from_secs(4),
            rate_limit: Some(rate_limit),
            ..SourcePolicy::default()
        };
        Ok(Self {
            http: UpstreamClient::new(SourceId::HmlrPricePaid, policy, config)?,
            endpoint: endpoint.map_or(DEFAULT_ENDPOINT, Url::as_str).to_owned(),
        })
    }

    pub fn breaker_state(&self) -> undercroft_upstream::BreakerState {
        self.http.breaker_state()
    }

    /// Every sale recorded in `postcode`, newest first, at most
    /// [`MAX_SALES`].
    ///
    /// A `GET` (so the client's retries apply) with the query in `query`.
    /// Anything but a 200 is an error, and so is a body that is not SPARQL
    /// JSON or whose rows all fail to read: a failure must never read as "no
    /// sales" and be cached for a week.
    pub async fn sales(
        &self,
        postcode: &Postcode,
        deadline: Instant,
    ) -> Result<Sales, UpstreamError> {
        let response = self
            .http
            .get(&self.endpoint)
            .query(&[("query", query(postcode))])
            .header(
                header::ACCEPT,
                header::HeaderValue::from_static("application/sparql-results+json"),
            )
            .send(deadline)
            .await?;
        if response.status() != StatusCode::OK {
            return Err(UpstreamError::Status {
                status: response.status(),
            });
        }
        let results: SparqlResults = response.json()?;
        let (mut sales, skipped, rows) = results.into_sales();
        if rows > 0 && sales.is_empty() {
            return Err(UpstreamError::decode(format!(
                "none of the {rows} Price Paid rows could be read"
            )));
        }
        let truncated = rows > MAX_SALES;
        sales.truncate(MAX_SALES);
        Ok(Sales {
            sales,
            truncated,
            skipped,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_query_names_the_postcode_and_asks_for_one_more_than_it_reads() {
        let query = query(&"BA1 1LN".parse().unwrap());
        assert!(query.contains("lrcommon:postcode \"BA1 1LN\""));
        assert!(query.ends_with("LIMIT 1001"));
        assert!(!query.contains('\n'));
        assert!(!query.contains("  "));
    }
}
