use pixy_ai::providers::radius_config::{DEFAULT_RADIUS_GATEWAY, normalize_radius_gateway_url};

use crate::core::session_environment::SessionEnvironment;

pub const RADIUS_PROVIDER_ID: &str = "radius";
pub use pixy_identity::ENV_RADIUS_GATEWAY;

/// MCP endpoint of the gateway the built-in Radius provider signs in to.
pub fn radius_mcp_url() -> String {
    format!(
        "{}/mcp",
        normalize_radius_gateway_url(DEFAULT_RADIUS_GATEWAY)
    )
}

/// Radius gateway origin, honoring the [`ENV_RADIUS_GATEWAY`] override.
pub fn get_radius_gateway_url(environment: &SessionEnvironment) -> String {
    normalize_radius_gateway_url(
        &environment
            .product_env()
            .radius_gateway()
            .unwrap_or_else(|| DEFAULT_RADIUS_GATEWAY.to_owned()),
    )
}
