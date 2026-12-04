use pixy_ai::utils::identity::{ClientIdentity, UserAgentMode, UserAgentName, product_attribution};

pub use pixy_identity::{
    PROVIDER_ATTRIBUTION_CATEGORY as PRODUCT_ATTRIBUTION_CATEGORY,
    PROVIDER_ATTRIBUTION_NAME as PRODUCT_ATTRIBUTION_NAME,
    PROVIDER_ATTRIBUTION_URL as PRODUCT_ATTRIBUTION_URL,
};

/// How Pixy identifies itself to providers through its versioned user agent and CLI attribution.
pub fn get_client_identity(version: &str) -> ClientIdentity {
    ClientIdentity {
        user_agent: Some(UserAgentMode::Named(UserAgentName::Detailed)),
        version: Some(version.to_owned()),
        attribution: Some(product_attribution()),
        attribution_disabled: false,
    }
}
