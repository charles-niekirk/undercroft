//! What source constructors need from the deployment.

use undercroft_upstream::UpstreamConfig;

/// Settings shared by the source modules. Later PRs add the keys and URLs
/// that individual sources read (`UNDERCROFT_EPC_TOKEN` and so on).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SourcesConfig {
    /// Live, record or replay transport for every upstream client.
    pub upstream: UpstreamConfig,
}
