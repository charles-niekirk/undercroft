//! The OpenAPI document.

use utoipa::{
    OpenApi,
    openapi::{
        ContactBuilder, ContentBuilder, InfoBuilder, LicenseBuilder, ObjectBuilder, Ref, RefOr,
        Response, ResponseBuilder, Type,
        header::HeaderBuilder,
        security::{HttpAuthScheme, HttpBuilder, SecurityRequirement, SecurityScheme},
    },
};
use utoipa_axum::{router::OpenApiRouter, routes};

use crate::{AppState, addresses, health, problem::Problem, reports, saved, stream};

/// Static parts of the document: info, tags and schemas.
///
/// The core schemas are registered here, not only through paths, so the contract is
/// published whatever the routes reference. Paths come from the router.
#[derive(OpenApi)]
#[openapi(
    tags(
        (name = "ops", description = "Liveness and readiness probes"),
        (name = "reports", description = "Property reports and the sources behind them"),
    ),
    components(schemas(
        Problem,
        health::Health,
        undercroft_core::PropertyReport,
        undercroft_core::ReportQuery,
        stream::ReportSummary,
        saved::SavedReport,
    )),
)]
struct ApiDoc;

/// The routes and their OpenAPI paths, before state is attached.
///
/// `protect` wraps the `/v1` routes, e.g. in API key authentication; the
/// probes stay outside it.
pub(crate) fn api_router(
    protect: impl FnOnce(OpenApiRouter<AppState>) -> OpenApiRouter<AppState>,
) -> OpenApiRouter<AppState> {
    let info = InfoBuilder::new()
        .title("Undercroft API")
        .version(env!("CARGO_PKG_VERSION"))
        .description(Some(
            "UK property intelligence from open government data, as auditable Catch Cards.",
        ))
        .license(Some(
            LicenseBuilder::new()
                .name("MIT OR Apache-2.0")
                .identifier(Some("MIT OR Apache-2.0"))
                .build(),
        ))
        .contact(Some(
            ContactBuilder::new()
                .name(Some("Undercroft contributors"))
                .url(Some("https://github.com/charles-niekirk/undercroft"))
                .build(),
        ))
        .build();
    let mut doc = ApiDoc::openapi();
    doc.info = info;

    let mut router = OpenApiRouter::with_openapi(doc)
        .routes(routes!(health::healthz))
        .routes(routes!(health::readyz))
        .nest(
            "/v1",
            protect(
                OpenApiRouter::new()
                    .routes(routes!(reports::report))
                    .routes(routes!(stream::report_stream))
                    .routes(routes!(saved::save))
                    .routes(routes!(saved::fetch))
                    .routes(routes!(reports::sources))
                    .routes(routes!(addresses::addresses)),
            ),
        );
    document_api_keys(router.get_openapi_mut());
    router
}

/// How API keys add to a `/v1` operation's 503.
const UNAVAILABLE_KEYS: &str = "; or API keys cannot be checked (`not-ready`), or too \
    many key checks are running (`overloaded`, with `Retry-After`)";

/// The 429 every `/v1` operation can answer.
const RATE_LIMITED: &str = "This API key's rate limit is used up (`rate-limited`)";

/// `text` with its first letter in lower case, to follow a semicolon.
fn lowercase_first(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_lowercase().chain(chars).collect()
    })
}

/// The name of the bearer API key scheme in `components.securitySchemes`.
const API_KEY_SCHEME: &str = "api_key";

/// Declares the bearer API key that every `/v1` operation needs, and the 401
/// and 429 problems it can answer. The probes, `/openapi.json` and `/docs`
/// need no key.
fn document_api_keys(doc: &mut utoipa::openapi::OpenApi) {
    doc.components
        .get_or_insert_with(Default::default)
        .add_security_scheme(
            API_KEY_SCHEME,
            SecurityScheme::Http(
                HttpBuilder::new()
                    .scheme(HttpAuthScheme::Bearer)
                    .bearer_format("uc_live_<public id>_<secret>")
                    .description(Some(
                        "An Undercroft API key, sent as `Authorization: Bearer <key>` on every \
                         `/v1` request. Each key has its own rate limit. A server run with \
                         `UNDERCROFT_REQUIRE_API_KEY=false` (local development) ignores it.",
                    ))
                    .build(),
            ),
        );

    let problem = |description: &str| {
        ResponseBuilder::new().description(description).content(
            crate::PROBLEM_JSON,
            ContentBuilder::new()
                .schema(Some(Ref::from_schema_name("Problem")))
                .build(),
        )
    };
    let unauthorized = problem(
        "No live API key: missing, malformed, unknown and revoked keys alike (`unauthorized`)",
    )
    .build();
    let retry_after = |description: &str| {
        HeaderBuilder::new()
            .schema(Some(ObjectBuilder::new().schema_type(Type::Integer)))
            .description(Some(description))
            .build()
    };
    let rate_limited = problem(RATE_LIMITED)
        .header(
            "Retry-After",
            retry_after("Seconds to wait before retrying"),
        )
        .build();
    let unavailable_retry_after = RefOr::T(retry_after(
        "Seconds to wait before retrying. Sent with `overloaded`, and with `report-expiring` \
         where that applies (`POST /v1/reports`).",
    ));

    for (_, item) in doc
        .paths
        .paths
        .iter_mut()
        .filter(|(path, _)| path.starts_with("/v1/"))
    {
        for operation in [
            &mut item.get,
            &mut item.put,
            &mut item.post,
            &mut item.delete,
            &mut item.options,
            &mut item.head,
            &mut item.patch,
            &mut item.trace,
        ]
        .into_iter()
        .flatten()
        {
            operation.security = Some(vec![SecurityRequirement::new(
                API_KEY_SCHEME,
                Vec::<String>::new(),
            )]);
            let responses = &mut operation.responses.responses;
            responses.insert("401".to_owned(), unauthorized.clone().into());
            add_rate_limited(responses, &rate_limited);
            match responses.get_mut("503") {
                Some(RefOr::T(unavailable)) => unavailable.description.push_str(UNAVAILABLE_KEYS),
                _ => {
                    responses.insert(
                        "503".to_owned(),
                        problem(UNAVAILABLE_KEYS.trim_start_matches("; or "))
                            .build()
                            .into(),
                    );
                }
            }
            if let Some(RefOr::T(unavailable)) = responses.get_mut("503") {
                unavailable
                    .headers
                    .insert("Retry-After".to_owned(), unavailable_retry_after.clone());
            }
        }
    }
}

/// Adds `rate_limited`, the 429 every key can answer, to `responses`. An
/// operation with its own 429 (`saved-report-limit`) can answer either, so
/// its description gains the rate limit's, and the `Retry-After` header.
fn add_rate_limited(
    responses: &mut std::collections::BTreeMap<String, RefOr<Response>>,
    rate_limited: &Response,
) {
    match responses.get_mut("429") {
        Some(RefOr::T(limited)) => {
            limited.description = format!(
                "{RATE_LIMITED}; or {}",
                lowercase_first(&limited.description)
            );
            limited.headers.extend(rate_limited.headers.clone());
        }
        _ => {
            responses.insert("429".to_owned(), rate_limited.clone().into());
        }
    }
}

/// The complete OpenAPI document.
#[must_use]
pub fn openapi() -> utoipa::openapi::OpenApi {
    api_router(|v1| v1).into_openapi()
}
