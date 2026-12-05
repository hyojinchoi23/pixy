use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::Arc,
};

use parking_lot::Mutex;
use pixy_ai::utils::http::HttpConfig;
use reqwest::{
    Client, Response, Url,
    dns::{Addrs, Name, Resolve, Resolving},
    header::LOCATION,
    redirect::Policy,
};
use tokio::net::lookup_host;
use url::Host;

use super::{FETCH_TIMEOUT, MAX_REDIRECTS, SessionEnvironment, WebFetchError, is_web_url};

pub(super) fn request_url(input: &str) -> Result<Url, WebFetchError> {
    let url = Url::parse(input).map_err(|_| WebFetchError::InvalidUrl)?;
    check_url(&url)?;
    Ok(url)
}

fn check_url(url: &Url) -> Result<(), WebFetchError> {
    if is_web_url(url) && url.username().is_empty() && url.password().is_none() {
        Ok(())
    } else {
        Err(WebFetchError::InvalidUrl)
    }
}

fn is_non_public_v4(ip: Ipv4Addr) -> bool {
    matches!(
        ip.octets(),
        [0 | 10 | 127 | 224..=255, ..]
            | [100, 64..=127, ..]
            | [169, 254, ..]
            | [172, 16..=31, ..]
            | [192, 0, 0 | 2, _]
            | [192, 168, ..]
            | [198, 18 | 19, ..]
            | [198, 51, 100, _]
            | [203, 0, 113, _]
    )
}

pub(super) fn is_non_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => is_non_public_v4(ip),
        IpAddr::V6(ip) => {
            ip.is_unspecified()
                || ip.is_loopback()
                || ip.is_unique_local()
                || ip.is_unicast_link_local()
                || ip.is_multicast()
                || matches!(ip.segments(), [0x2001, 0x0db8, ..])
                || ip.to_ipv4().is_some_and(is_non_public_v4)
                || (matches!(ip.segments(), [0x64, 0xff9b, 0, 0, 0, 0, _, _])
                    && is_non_public_v4(Ipv4Addr::from_bits(ip.to_bits() as u32)))
        }
    }
}

pub(super) async fn is_public_origin(url: &Url, proxied: bool) -> Result<bool, WebFetchError> {
    match url.host() {
        Some(Host::Ipv4(ip)) => Ok(!is_non_public(ip.into())),
        Some(Host::Ipv6(ip)) => Ok(!is_non_public(ip.into())),
        Some(Host::Domain(host)) => match lookup_host((host, 0)).await {
            Ok(mut addresses) => Ok(!addresses.any(|addr| is_non_public(addr.ip()))),
            Err(_) if proxied => Ok(true),
            Err(error) => Err(WebFetchError::Network(error.to_string())),
        },
        None => Err(WebFetchError::InvalidUrl),
    }
}

pub(super) fn check_redirect(url: &Url, public_origin: bool) -> Result<(), WebFetchError> {
    check_url(url)?;
    if public_origin {
        let non_public = match url.host() {
            Some(Host::Ipv4(ip)) => is_non_public(ip.into()),
            Some(Host::Ipv6(ip)) => is_non_public(ip.into()),
            Some(Host::Domain(host)) => {
                let host = host.trim_end_matches('.');
                host == "localhost" || host.ends_with(".localhost")
            }
            None => false,
        };
        if non_public {
            return Err(WebFetchError::NonPublicDestination);
        }
    }
    Ok(())
}

pub(super) fn public_addresses(
    addresses: impl Iterator<Item = SocketAddr> + Send + 'static,
) -> Result<Addrs, WebFetchError> {
    let mut public = addresses
        .filter(|addr| !is_non_public(addr.ip()))
        .peekable();
    public.peek().ok_or(WebFetchError::NonPublicDestination)?;
    Ok(Box::new(public))
}

pub(super) struct PublicDns;

impl Resolve for PublicDns {
    fn resolve(&self, name: Name) -> Resolving {
        Box::pin(async move {
            Ok(public_addresses(
                lookup_host((name.as_str().to_owned(), 0)).await?,
            )?)
        })
    }
}

pub(super) fn http_config(environment: &SessionEnvironment) -> Result<HttpConfig, WebFetchError> {
    let fallback_proxy = environment
        .http_proxy_setting()
        .map(str::to_owned)
        .or_else(|| environment.env("all_proxy"))
        .or_else(|| environment.env("ALL_PROXY"));
    environment
        .clone()
        .with_http(fallback_proxy, Some(0))
        .http_config()
        .map_err(|error| WebFetchError::Network(error.to_string()))
}

#[derive(Default)]
struct RedirectState {
    followed: usize,
    next_url: Option<Url>,
}

fn create_client(
    config: &HttpConfig,
    public_origin: bool,
    filter_dns: bool,
    state: Arc<Mutex<RedirectState>>,
) -> Result<Client, WebFetchError> {
    let proxy = config.proxy.clone();
    let mut builder = config
        .client_builder()
        .timeout(FETCH_TIMEOUT)
        .referer(false)
        .redirect(Policy::custom(move |attempt| {
            if let Err(error) = check_redirect(attempt.url(), public_origin) {
                return attempt.error(error);
            }
            let mut state = state.lock();
            let remaining = MAX_REDIRECTS - state.followed;
            let redirects = attempt.previous().len();
            let next_filter_dns = public_origin && proxy.proxy_for(attempt.url()).is_none();
            if redirects <= remaining && next_filter_dns != filter_dns {
                state.followed += redirects;
                state.next_url = Some(attempt.url().clone());
                return attempt.stop();
            }
            Policy::limited(remaining).redirect(attempt)
        }));
    if filter_dns {
        builder = builder.no_proxy().dns_resolver(Arc::new(PublicDns));
    }
    builder.build().map_err(WebFetchError::request)
}

pub(super) async fn send(
    environment: &SessionEnvironment,
    mut url: Url,
) -> Result<Response, WebFetchError> {
    let config = http_config(environment)?;
    let public_origin = is_public_origin(&url, config.proxy.proxy_for(&url).is_some()).await?;
    let state = Arc::new(Mutex::new(RedirectState::default()));
    let mut direct_client = None;
    let mut configured_client = None;
    loop {
        let filter_dns = public_origin && config.proxy.proxy_for(&url).is_none();
        let client = if filter_dns {
            &mut direct_client
        } else {
            &mut configured_client
        };
        let client = match client {
            Some(client) => client,
            None => client.insert(create_client(
                &config,
                public_origin,
                filter_dns,
                state.clone(),
            )?),
        };
        let response = client
            .get(url)
            .send()
            .await
            .map_err(WebFetchError::request)?;
        if let Some(next_url) = state.lock().next_url.take() {
            url = next_url;
            continue;
        }
        if response.status().is_redirection()
            && let Some(target) = response
                .headers()
                .get(LOCATION)
                .and_then(|value| value.to_str().ok())
                .and_then(|location| response.url().join(location).ok())
        {
            check_url(&target)?;
        }
        return Ok(response);
    }
}
