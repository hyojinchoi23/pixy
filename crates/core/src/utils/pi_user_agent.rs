use super::platform::{HostPlatform, node_arch};

/// pi's `User-Agent` for its own network requests; the same detailed form pi-ai sends to providers.
pub fn get_pi_user_agent(version: &str) -> String {
    format!(
        "pi/{version} ({}; rust; {})",
        HostPlatform::current().as_node_str(),
        node_arch()
    )
}
