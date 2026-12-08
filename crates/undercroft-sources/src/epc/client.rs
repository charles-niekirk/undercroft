//! The EPC API on one [`UpstreamClient`]: one rate limit, one circuit breaker
//! and one in-flight bound, shared by every report.

use std::time::Duration;

use undercroft_core::SourceId;
use undercroft_upstream::{
    BuildError, Instant, RateLimit, SourcePolicy, UpstreamClient, UpstreamConfig, UpstreamError,
    UpstreamResponse, Url,
};

use super::model::{
    CertificateNumber, CertificatePage, ErrorPage, RawCertificate, RawSummary, SearchPage,
};
use super::token::EpcToken;

/// The new service. The old `epc.opendatacommunities.org` 301-redirects here.
pub const DEFAULT_BASE_URL: &str = "https://api.get-energy-performance-data.communities.gov.uk";

/// The API's limit is 6,000 requests per 5 minutes per IP and token. Ours is
/// 5,000 per 5 minutes with a burst of 50, so that in any 5 minutes we send at
/// most 5,050: below the limit even when a window starts with a full burst.
/// (A deployment with several instances behind one address shares that limit,
/// and must divide this between them.)
pub const DEFAULT_RATE_LIMIT: RateLimit =
    RateLimit::new(5_000, Duration::from_secs(300)).with_burst(50);

/// The most results the API returns in a page (and the default).
pub(super) const PAGE_SIZE: u32 = 5_000;

/// Pages followed for one search. A postcode or a UPRN has a few dozen
/// certificates, so this is never reached; if it is, the search fails rather
/// than return some of the certificates as if they were all.
const MAX_PAGES: u32 = 10;

/// What a search is for.
#[derive(Debug, Clone, Copy)]
pub(super) enum Query<'a> {
    Postcode(&'a str),
    /// A UPRN, zero-padded to 12 digits.
    Uprn(&'a str),
}

impl Query<'_> {
    fn parameter(self) -> (&'static str, String) {
        match self {
            Self::Postcode(postcode) => ("postcode", postcode.to_owned()),
            Self::Uprn(uprn) => ("uprn", uprn.to_owned()),
        }
    }
}

/// An [`UpstreamClient`] for the EPC API, with the token to call it with.
#[derive(Debug, Clone)]
pub(super) struct EpcClient {
    http: UpstreamClient,
    base: String,
    token: EpcToken,
}

impl EpcClient {
    pub fn new(
        config: &UpstreamConfig,
        base_url: Option<&Url>,
        token: EpcToken,
        rate_limit: RateLimit,
    ) -> Result<Self, BuildError> {
        let policy = SourcePolicy {
            // A postcode with hundreds of certificates is a page of a few
            // hundred kilobytes.
            timeout: Duration::from_secs(8),
            rate_limit: Some(rate_limit),
            ..SourcePolicy::default()
        };
        let base = base_url
            .map_or(DEFAULT_BASE_URL, Url::as_str)
            .trim_end_matches('/')
            .to_owned();
        Ok(Self {
            http: UpstreamClient::new(SourceId::Epc, policy, config)?,
            base,
            token,
        })
    }

    pub fn breaker_state(&self) -> undercroft_upstream::BreakerState {
        self.http.breaker_state()
    }

    fn get(&self, path: &str) -> undercroft_upstream::UpstreamRequest {
        self.http
            .get(format!("{}{path}", self.base))
            .bearer_auth(self.token.expose())
    }

    /// Every certificate for `query`, across pages, each exactly as the API
    /// listed it.
    ///
    /// No certificates is `Ok(vec![])`: the API answers 404 with its own error
    /// body for that. A 404 with any other body (a gateway's) is an error, and
    /// so is every other non-200 status, so that a failure is never read as
    /// "no certificates".
    pub async fn search(
        &self,
        query: Query<'_>,
        deadline: Instant,
    ) -> Result<Vec<RawSummary>, UpstreamError> {
        let (name, value) = query.parameter();
        let mut found = Vec::new();
        let mut page = 1;
        loop {
            let response = self
                .get("/api/domestic/search")
                .query(&[
                    (name, value.clone()),
                    ("page_size", PAGE_SIZE.to_string()),
                    ("current_page", page.to_string()),
                ])
                .send(deadline)
                .await?;
            if is_none_found(&response) {
                // On page 1 this is "no certificates"; on a later page it
                // means the listing changed under us.
                return if page == 1 {
                    Ok(found)
                } else {
                    Err(UpstreamError::decode(
                        "a search page vanished while paging through it",
                    ))
                };
            }
            let body: SearchPage = ok(response)?.json()?;
            found.extend(body.data);
            match body.pagination.next_page {
                None => return Ok(found),
                Some(next) if next > page && next <= MAX_PAGES => page = next,
                Some(next) => {
                    return Err(UpstreamError::decode(format!(
                        "search paging went from page {page} to {next}, past the {MAX_PAGES} \
                         pages this client follows"
                    )));
                }
            }
        }
    }

    /// The certificate, or `None` if the register has no such number.
    pub async fn certificate(
        &self,
        number: &CertificateNumber,
        deadline: Instant,
    ) -> Result<Option<RawCertificate>, UpstreamError> {
        let response = self
            .get("/api/certificate")
            .query(&[("certificate_number", number.as_str())])
            .send(deadline)
            .await?;
        if is_none_found(&response) {
            return Ok(None);
        }
        let page: CertificatePage = ok(response)?.json()?;
        Ok(Some(page.data))
    }
}

/// Whether this is the API's own "nothing matched" answer: a 404 whose body is
/// the API's error JSON. (A search with no results, an unknown certificate
/// number.) A 404 from anything else in the way is not one.
fn is_none_found(response: &UpstreamResponse) -> bool {
    response.status().as_u16() == 404
        && response
            .json::<ErrorPage>()
            .is_ok_and(|page| !page.data.error.is_empty())
}

/// A 200, and nothing else: the 4xx the API sends for a bad request or a bad
/// token (a 403 with a plain-text body) are errors, never "no data".
fn ok(response: UpstreamResponse) -> Result<UpstreamResponse, UpstreamError> {
    let response = response.error_for_status()?;
    if response.status().as_u16() == 200 {
        Ok(response)
    } else {
        Err(UpstreamError::Status {
            status: response.status(),
        })
    }
}
