//! The OpenAPI document.

use utoipa::{
    OpenApi,
    openapi::{ContactBuilder, InfoBuilder, LicenseBuilder},
};
use utoipa_axum::{router::OpenApiRouter, routes};

use crate::{AppState, addresses, health, problem::Problem, reports};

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
            LicenseBuilder::new().name("MIT OR Apache-2.0").build(),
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

    OpenApiRouter::with_openapi(doc)
        .routes(routes!(health::healthz))
        .routes(routes!(health::readyz))
        .nest(
            "/v1",
            protect(
                OpenApiRouter::new()
                    .routes(routes!(reports::report))
                    .routes(routes!(reports::sources))
                    .routes(routes!(addresses::addresses)),
            ),
        )
}

/// The complete OpenAPI document.
#[must_use]
pub fn openapi() -> utoipa::openapi::OpenApi {
    api_router(|v1| v1).into_openapi()
}
