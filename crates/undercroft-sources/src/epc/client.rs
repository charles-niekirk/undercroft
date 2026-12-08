//! The EPC API on one [`UpstreamClient`]: one rate limit, one circuit breaker
//! and one in-flight bound, shared by every report.

use std::time::Duration;

use serde::Deserialize;
use undercroft_core::SourceId;
use undercroft_upstream::{
    BuildError, Instant, RateLimit, SourcePolicy, UpstreamClient, UpstreamConfig, UpstreamError,
    UpstreamResponse, Url,
};

use super::model::{
    CertificateNumber, CertificatePage, ErrorPage, RawCertificate, RawSearch, RawSummary,
    SearchPage,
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

    /// Sends a request, saying so when the API rejects the token.
    async fn send(
        &self,
        request: undercroft_upstream::UpstreamRequest,
        deadline: Instant,
    ) -> Result<UpstreamResponse, UpstreamError> {
        let response = request.send(deadline).await?;
        let status = response.status().as_u16();
        if matches!(status, 401 | 403) {
            tracing::warn!(
                status,
                "EPC token rejected: check UNDERCROFT_EPC_TOKEN (it may have expired)"
            );
        }
        Ok(response)
    }

    /// Every certificate for `query`, across pages, each exactly as the API
    /// listed it.
    ///
    /// No certificates is an empty result: the API answers 404 with
    /// [`NONE_FOUND`] for that. A 404 with any other body (a moved route, a
    /// gateway's page) is an error, and so is every other non-200 status, so
    /// that a failure is never read as "no certificates" and cached.
    ///
    /// A listing that ends before the API's own `totalRecords` is an error too:
    /// the pages must run on one after another and add up. A single record that
    /// cannot be decoded is skipped (logged, and counted in the result), so one
    /// odd certificate does not hide the others.
    pub async fn search(
        &self,
        query: Query<'_>,
        deadline: Instant,
    ) -> Result<RawSearch, UpstreamError> {
        let (name, value) = query.parameter();
        let mut found = Vec::new();
        let mut skipped = 0_u32;
        let mut listed = 0_u64;
        let mut total: Option<u64> = None;
        let mut page = 1;
        loop {
            let response = self
                .send(
                    self.get("/api/domestic/search").query(&[
                        (name, value.clone()),
                        ("page_size", PAGE_SIZE.to_string()),
                        ("current_page", page.to_string()),
                    ]),
                    deadline,
                )
                .await?;
            if is_none_found(&response, NONE_FOUND) {
                // On page 1 this is "no certificates"; on a later page it
                // means the listing changed under us.
                return if page == 1 {
                    Ok(RawSearch { found, skipped })
                } else {
                    Err(UpstreamError::decode(
                        "a search page vanished while paging through it",
                    ))
                };
            }
            let body: SearchPage = ok(response)?.json()?;
            match total {
                Some(total) if total != body.pagination.total_records => {
                    return Err(UpstreamError::decode(
                        "the number of records changed while paging through a search",
                    ));
                }
                _ => total = Some(body.pagination.total_records),
            }
            for (index, record) in body.data.iter().enumerate() {
                listed += 1;
                match RawSummary::deserialize(record) {
                    Ok(summary) => found.push(summary),
                    Err(error) => {
                        skipped += 1;
                        // Not the error's text: it can quote the address.
                        tracing::warn!(
                            page,
                            index,
                            kind = ?error.classify(),
                            certificate_number = record
                                .get("certificateNumber")
                                .and_then(serde_json::Value::as_str)
                                .filter(|n| n.parse::<CertificateNumber>().is_ok()),
                            "skipped an EPC search record that could not be read",
                        );
                    }
                }
            }
            match body.pagination.next_page {
                None => break,
                Some(next) if next == page + 1 && next <= MAX_PAGES => page = next,
                Some(next) => {
                    return Err(UpstreamError::decode(format!(
                        "search paging went from page {page} to {next}; expected page {} \
                         (and no more than {MAX_PAGES} pages)",
                        page + 1
                    )));
                }
            }
        }
        let total = total.unwrap_or_default();
        if listed != total {
            return Err(UpstreamError::decode(format!(
                "a search listed {listed} of the {total} records the API counted"
            )));
        }
        Ok(RawSearch { found, skipped })
    }

    /// The certificate, or `None` if the register has no such number.
    pub async fn certificate(
        &self,
        number: &CertificateNumber,
        deadline: Instant,
    ) -> Result<Option<RawCertificate>, UpstreamError> {
        let response = self
            .send(
                self.get("/api/certificate")
                    .query(&[("certificate_number", number.as_str())]),
                deadline,
            )
            .await?;
        if is_none_found(&response, CERTIFICATE_NOT_FOUND) {
            return Ok(None);
        }
        let page: CertificatePage = ok(response)?.json()?;
        Ok(Some(page.data))
    }
}

/// What the API says, in a 404, when a search matched nothing.
pub(super) const NONE_FOUND: &str = "No certificates could be found for that query";

/// What the API says, in a 404, of a certificate number it does not have.
pub(super) const CERTIFICATE_NOT_FOUND: &str = "Certificate not found";

/// Whether this is the API's own "nothing matched" answer: a 404 whose body is
/// its error JSON with exactly `message`.
///
/// Only the two known messages count, because "none found" is cached for 30
/// days: a 404 for any other reason (a moved route that still answers in the
/// API's error format, say) must be an error, not an empty postcode for a month.
fn is_none_found(response: &UpstreamResponse, message: &str) -> bool {
    response.status().as_u16() == 404
        && response
            .json::<ErrorPage>()
            .is_ok_and(|page| page.data.error.trim() == message)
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
