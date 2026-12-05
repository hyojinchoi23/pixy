use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::Arc,
};

use parking_lot::Mutex;
use pixy_ai::utils::http::{HttpConfig, ProxyConfig};
use reqwest::{
    Client, Response, Url,
    dns::{Addrs, Name, Resolve, Resolving},
    header::LOCATION,
    redirect::Policy,
};
use tokio::net::lookup_host;
use url::Host;

use super::{FETCH_TIMEOUT, MAX_REDIRECTS, SessionEnvironment, WebFetchError, is_web_url};

type Lookup = fn(String) -> Resolving;

fn system_lookup(host: String) -> Resolving {
    Box::pin(async move { Ok(Box::new(lookup_host((host, 0)).await?) as Addrs) })
}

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
            | [192, 88, 99, _]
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
            let segments = ip.segments();
            ip.is_unspecified()
                || ip.is_loopback()
                || ip.is_unique_local()
                || ip.is_unicast_link_local()
                || ip.is_multicast()
                || matches!(
                    segments,
                    [0x64, 0xff9b, 1, ..]
                        | [0x2001, 2, 0, ..]
                        | [0x2001, 0x0db8, ..]
                        | [0x3fff, 0..=0x0fff, ..]
                )
                || ip.to_ipv4().is_some_and(is_non_public_v4)
                || (matches!(segments, [0x64, 0xff9b, 0, 0, 0, 0, _, _])
                    && is_non_public_v4(Ipv4Addr::from_bits(ip.to_bits() as u32)))
                || (matches!(segments, [0x2002, ..])
                    && is_non_public_v4(Ipv4Addr::from_bits((ip.to_bits() >> 80) as u32)))
        }
    }
}

pub(super) async fn is_public_origin(
    url: &Url,
    proxied: bool,
    lookup: Lookup,
) -> Result<bool, WebFetchError> {
    match url.host() {
        Some(Host::Ipv4(ip)) => Ok(!is_non_public(ip.into())),
        Some(Host::Ipv6(ip)) => Ok(!is_non_public(ip.into())),
        Some(Host::Domain(host)) => match lookup(host.to_owned()).await {
            Ok(mut addresses) => Ok(addresses.any(|addr| !is_non_public(addr.ip()))),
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

pub(super) struct PublicDns(pub(super) Lookup);

impl Resolve for PublicDns {
    fn resolve(&self, name: Name) -> Resolving {
        let lookup = (self.0)(name.as_str().to_owned());
        Box::pin(async move { Ok(public_addresses(lookup.await?)?) })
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

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Route {
    Direct,
    ProxiedHttp,
    ProxiedHttps,
}

impl Route {
    pub(super) fn for_url(proxy: &ProxyConfig, url: &Url) -> Self {
        if proxy.proxy_for(url).is_none() {
            Self::Direct
        } else if url.scheme() == "https" {
            Self::ProxiedHttps
        } else {
            Self::ProxiedHttp
        }
    }
}

fn create_client(
    config: &HttpConfig,
    public_origin: bool,
    route: Route,
    lookup: Lookup,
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
            if redirects <= remaining && Route::for_url(&proxy, attempt.url()) != route {
                state.followed += redirects;
                state.next_url = Some(attempt.url().clone());
                return attempt.stop();
            }
            Policy::limited(remaining).redirect(attempt)
        }));
    if route == Route::Direct {
        builder = builder.no_proxy();
        if public_origin {
            builder = builder.dns_resolver(Arc::new(PublicDns(lookup)));
        }
    }
    builder.build().map_err(WebFetchError::request)
}

pub(super) async fn send(
    environment: &SessionEnvironment,
    url: Url,
) -> Result<Response, WebFetchError> {
    send_with_lookup(environment, url, system_lookup).await
}

pub(super) async fn send_with_lookup(
    environment: &SessionEnvironment,
    mut url: Url,
    lookup: Lookup,
) -> Result<Response, WebFetchError> {
    let config = http_config(environment)?;
    let mut route = Route::for_url(&config.proxy, &url);
    let public_origin = is_public_origin(&url, route != Route::Direct, lookup).await?;
    let state = Arc::new(Mutex::new(RedirectState::default()));
    let mut direct_client = None;
    let mut http_client = None;
    let mut https_client = None;
    loop {
        let client = match route {
            Route::Direct => &mut direct_client,
            Route::ProxiedHttp => &mut http_client,
            Route::ProxiedHttps => &mut https_client,
        };
        let client = match client {
            Some(client) => client,
            None => client.insert(create_client(
                &config,
                public_origin,
                route,
                lookup,
                state.clone(),
            )?),
        };
        let response = client
            .get(url)
            .send()
            .await
            .map_err(WebFetchError::request)?;
        if let Some(next_url) = state.lock().next_url.take() {
            route = Route::for_url(&config.proxy, &next_url);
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
