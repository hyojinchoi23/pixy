use pixy_ai::utils::identity::{ClientAttribution, ClientIdentity, UserAgentMode, UserAgentName};

pub const PI_ATTRIBUTION_NAME: &str = "pi";
pub const PI_ATTRIBUTION_URL: &str = "https://pi.dev";
pub const PI_ATTRIBUTION_CATEGORY: &str = "cli-agent";

/// How pi's requests identify it to providers: a detailed `User-Agent` with pi's version, and
/// attribution to pi as a CLI agent.
pub fn get_client_identity(version: &str) -> ClientIdentity {
    ClientIdentity {
        user_agent: Some(UserAgentMode::Named(UserAgentName::Detailed)),
        version: Some(version.to_owned()),
        attribution: Some(ClientAttribution {
            name: PI_ATTRIBUTION_NAME.to_owned(),
            url: PI_ATTRIBUTION_URL.to_owned(),
            categories: vec![PI_ATTRIBUTION_CATEGORY.to_owned()],
        }),
        attribution_disabled: false,
    }
}
