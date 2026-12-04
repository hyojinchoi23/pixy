use pixy_identity::PROVIDER_USER_AGENT_VERSION_PREFIX;

use super::platform::{HostPlatform, node_arch};

/// The detailed product User-Agent with platform and architecture.
pub fn product_user_agent(version: &str) -> String {
    format!(
        "{PROVIDER_USER_AGENT_VERSION_PREFIX}{version} ({}; rust; {})",
        HostPlatform::current().as_node_str(),
        node_arch()
    )
}
