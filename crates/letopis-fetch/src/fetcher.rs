//! The HTTP side of the port: one polite request per URL, body capped, redirects
//! followed one hop at a time — every hop through the SSRF guard — one retry
//! when the site answers 429.

use std::net::SocketAddr;
use std::time::Duration;

use async_trait::async_trait;
use letopis_core::error::FetchError;
use letopis_core::ports::PageFetcher;
use letopis_core::web_page::{MAX_PAGE_TEXT_CHARS, Page};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use url::Url;

use crate::{extract, guard};

/// How a fetch is allowed to behave.
#[derive(Debug, Clone)]
pub struct FetchSettings {
    /// Seconds one whole request may take before [`FetchError::Timeout`].
    pub timeout_secs: u64,
    /// Body bytes read before the rest is cut.
    pub max_bytes: usize,
    /// Allow loopback and private addresses (tests and local development).
    pub allow_private: bool,
}

impl Default for FetchSettings {
    fn default() -> Self {
        Self {
            timeout_secs: 10,
            max_bytes: 1_500_000,
            allow_private: false,
        }
    }
}

/// Body types that become a page with only text.
const TEXT_TYPES: [&str; 3] = ["text/plain", "application/json", "text/markdown"];

/// The most redirects followed before giving up.
const MAX_REDIRECTS: usize = 5;

/// Fetches pages over http and https, guarded against private addresses by [`guard`].
#[derive(Debug, Clone)]
pub struct HttpFetcher {
    settings: FetchSettings,
    client: reqwest::Client,
}

impl HttpFetcher {
    /// Builds a fetcher from its settings. Fails only when the HTTP client cannot be built.
    pub fn new(settings: FetchSettings) -> Result<Self, FetchError> {
        // No default headers on the client: each fetch carries its own set (page
        // fetching looks like a browser, a data file does not). Redirects are
        // followed by `follow_guarded`, one hop at a time, each hop through the
        // SSRF guard — reqwest must never follow them itself.
        let client =
            client_builder(settings.timeout_secs)
                .build()
                .map_err(|e| FetchError::Network {
                    message: format!("http client: {e}"),
                })?;
        Ok(Self { settings, client })
    }

    /// A client for one hop whose addresses the guard vetted: the same timeout and
    /// redirect policy, with the DNS answer for the host pinned to those
    /// addresses and no proxy (a proxy would resolve the name itself).
    fn pinned_client(
        &self,
        host: &str,
        addrs: &[SocketAddr],
    ) -> Result<reqwest::Client, FetchError> {
        client_builder(self.settings.timeout_secs)
            .resolve_to_addrs(host, addrs)
            .no_proxy()
            .build()
            .map_err(|e| FetchError::Network {
                message: format!("http client: {e}"),
            })
    }
}

/// The shared client builder: one timeout for the whole request, redirects
/// followed by `follow_guarded` (reqwest must never follow them itself).
fn client_builder(timeout_secs: u64) -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(timeout_secs))
        .redirect(reqwest::redirect::Policy::none())
}

/// Browser-like headers for page fetching.
fn browser_headers() -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(
        HeaderName::from_static("user-agent"),
        HeaderValue::from_static(
            "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) \
             Chrome/131.0 Safari/537.36",
        ),
    );
    headers.insert(
        HeaderName::from_static("accept"),
        HeaderValue::from_static("text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8"),
    );
    headers.insert(
        HeaderName::from_static("accept-language"),
        HeaderValue::from_static("en-US,en;q=0.9,bg;q=0.8"),
    );
    headers
}

/// The headers a data-file fetch sends: a generic product UA, JSON
/// only, and no `Accept-Language` — the browser defaults would identify the user.
fn data_headers() -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(
        HeaderName::from_static("user-agent"),
        HeaderValue::from_static("letopis"),
    );
    headers.insert(
        HeaderName::from_static("accept"),
        HeaderValue::from_static("application/json"),
    );
    headers
}

#[async_trait]
impl PageFetcher for HttpFetcher {
    /// Fetches one URL: every hop through the SSRF guard (one polite 429 retry
    /// per hop), then extraction.
    async fn fetch(&self, url: &str) -> Result<Page, FetchError> {
        let parsed = parse_url(url)?;
        let allow_private = self.settings.allow_private;
        self.fetch_guarded(parsed, move |url| async move {
            guard::check(&url, allow_private).await
        })
        .await
    }
}

impl HttpFetcher {
    /// The page half of a fetch: follow redirects (every hop through `check`),
    /// then build the page from the final response. The page's `url` is the
    /// original one, its `final_url` the last hop's. One deadline (`3 ×
    /// timeout_secs`) covers the whole fetch — slow redirects cannot hold it for
    /// minutes.
    async fn fetch_guarded<F, Fut>(&self, url: Url, check: F) -> Result<Page, FetchError>
    where
        F: Fn(Url) -> Fut,
        Fut: std::future::Future<Output = Result<Vec<SocketAddr>, FetchError>>,
    {
        let original = url.clone();
        let deadline = self.deadline();
        tokio::time::timeout(deadline, async {
            let response = self.follow_guarded(url, browser_headers(), check).await?;
            build_page(&self.settings, original.as_str(), response).await
        })
        .await
        .map_err(|_| FetchError::Timeout)?
    }

    /// One fetch may take `3 × timeout_secs` in total: redirects and body read
    /// together, never one timeout per hop.
    fn deadline(&self) -> Duration {
        Duration::from_secs(self.settings.timeout_secs.saturating_mul(3))
    }
}

impl HttpFetcher {
    /// Fetches the raw bytes of a data file — no extraction, no content-type check:
    /// the same SSRF guard, status mapping and one polite 429 retry as
    /// [`PageFetcher::fetch`], with the body capped at `max_bytes`. A body larger
    /// than the cap is [`FetchError::TooLarge`] (the price list). The request
    /// carries generic headers only (`User-Agent: letopis`, `Accept:
    /// application/json`, no `Accept-Language`): it sends no user data.
    ///
    /// # Errors
    ///
    /// As [`PageFetcher::fetch`], plus [`FetchError::TooLarge`] when the body is
    /// larger than `max_bytes`.
    pub async fn fetch_raw(&self, url: &str, max_bytes: usize) -> Result<Vec<u8>, FetchError> {
        let parsed = parse_url(url)?;
        let allow_private = self.settings.allow_private;
        self.read_raw_guarded(parsed, max_bytes, move |url| async move {
            guard::check(&url, allow_private).await
        })
        .await
    }

    /// The raw half of a fetch: follow redirects (every hop through `check`),
    /// map the status, read the body up to `max_bytes`. One deadline (`3 ×
    /// timeout_secs`) covers the whole fetch.
    async fn read_raw_guarded<F, Fut>(
        &self,
        url: Url,
        max_bytes: usize,
        check: F,
    ) -> Result<Vec<u8>, FetchError>
    where
        F: Fn(Url) -> Fut,
        Fut: std::future::Future<Output = Result<Vec<SocketAddr>, FetchError>>,
    {
        let deadline = self.deadline();
        tokio::time::timeout(deadline, async {
            let mut response = self.follow_guarded(url, data_headers(), check).await?;
            if let Some(error) = status_error(response.status()) {
                return Err(error);
            }
            // Read until the body ends; going past the cap is refused, not truncated —
            // a half-read price list is worse than none (the old one stays).
            let mut body: Vec<u8> = Vec::new();
            loop {
                match response.chunk().await {
                    Ok(Some(chunk)) => {
                        body.extend_from_slice(&chunk);
                        if body.len() > max_bytes {
                            return Err(FetchError::TooLarge { limit: max_bytes });
                        }
                    }
                    Ok(None) => break,
                    Err(error) => return Err(transport_error(error)),
                }
            }
            Ok(body)
        })
        .await
        .map_err(|_| FetchError::Timeout)?
    }
}

impl HttpFetcher {
    /// Sends `url`, following redirects one hop at a time: every URL — the
    /// first and each hop — passes `check` before its request goes out, so a
    /// public page cannot bounce the fetch into a private address. The addresses
    /// the check returns pin that hop's DNS answer (a proxy is off, so nothing
    /// else resolves the name). A redirect with no usable `Location` is returned
    /// as it is (status handling decides). More than [`MAX_REDIRECTS`] hops is
    /// [`FetchError::Network`].
    async fn follow_guarded<F, Fut>(
        &self,
        url: Url,
        headers: HeaderMap,
        check: F,
    ) -> Result<reqwest::Response, FetchError>
    where
        F: Fn(Url) -> Fut,
        Fut: std::future::Future<Output = Result<Vec<SocketAddr>, FetchError>>,
    {
        let mut url = url;
        for _ in 0..=MAX_REDIRECTS {
            let addrs = check(url.clone()).await?;
            let response = self.send_with(&url, headers.clone(), &addrs).await?;
            let Some(next) = redirect_target(&response, &url) else {
                return Ok(response);
            };
            url = next;
        }
        Err(FetchError::Network {
            message: "too many redirects".to_string(),
        })
    }

    /// The request with `headers`, retried once when the site answers 429 after a
    /// short wait.
    async fn send_with(
        &self,
        url: &Url,
        headers: HeaderMap,
        addrs: &[SocketAddr],
    ) -> Result<reqwest::Response, FetchError> {
        let mut response = self.request(url, &headers, addrs).await?;
        if response.status() == reqwest::StatusCode::TOO_MANY_REQUESTS {
            tokio::time::sleep(Duration::from_secs(retry_after(&response))).await;
            response = self.request(url, &headers, addrs).await?;
        }
        Ok(response)
    }

    /// One attempt. Timeouts and transport failures become typed errors. With
    /// vetted addresses the hop's DNS answer is pinned to them; without, the
    /// shared client resolves the name as usual.
    async fn request(
        &self,
        url: &Url,
        headers: &HeaderMap,
        addrs: &[SocketAddr],
    ) -> Result<reqwest::Response, FetchError> {
        let pinned = if addrs.is_empty() {
            None
        } else {
            Some(self.pinned_client(url.host_str().unwrap_or_default(), addrs)?)
        };
        let client = pinned.as_ref().unwrap_or(&self.client);
        client
            .get(url.as_str())
            .headers(headers.clone())
            .send()
            .await
            .map_err(transport_error)
    }
}

/// Parses a fetch URL: anything unparseable is not allowed.
fn parse_url(url: &str) -> Result<Url, FetchError> {
    Url::parse(url).map_err(|e| FetchError::NotAllowed {
        reason: format!("not a valid URL: {e}"),
    })
}

/// The next URL of a redirect response: its `Location` resolved against
/// `url`. Any response that is not a redirect, and a redirect with no usable
/// `Location`, is `None` — the response goes to status handling as it is.
fn redirect_target(response: &reqwest::Response, url: &Url) -> Option<Url> {
    if !is_redirect(response.status()) {
        return None;
    }
    let location = response
        .headers()
        .get(reqwest::header::LOCATION)?
        .to_str()
        .ok()?;
    url.join(location).ok()
}

/// Whether a response is a redirect the loop follows: 301, 302, 303, 307, 308.
fn is_redirect(status: reqwest::StatusCode) -> bool {
    matches!(
        status,
        reqwest::StatusCode::MOVED_PERMANENTLY
            | reqwest::StatusCode::FOUND
            | reqwest::StatusCode::SEE_OTHER
            | reqwest::StatusCode::TEMPORARY_REDIRECT
            | reqwest::StatusCode::PERMANENT_REDIRECT
    )
}

/// Seconds to wait before the single 429 retry: `Retry-After` when it is at most 5,
/// otherwise 2.
fn retry_after(response: &reqwest::Response) -> u64 {
    response
        .headers()
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse::<u64>().ok())
        .filter(|seconds| *seconds <= 5)
        .unwrap_or(2)
}

/// Maps a transport failure: timeouts are their own outcome, everything else is a
/// network error.
fn transport_error(error: reqwest::Error) -> FetchError {
    if error.is_timeout() {
        FetchError::Timeout
    } else {
        FetchError::Network {
            message: error.to_string(),
        }
    }
}

/// The error for a failing status, or `None` for the statuses that carry a body.
fn status_error(status: reqwest::StatusCode) -> Option<FetchError> {
    if matches!(
        status,
        reqwest::StatusCode::FORBIDDEN | reqwest::StatusCode::TOO_MANY_REQUESTS
    ) {
        return Some(FetchError::Blocked {
            status: status.as_u16(),
        });
    }
    if matches!(
        status,
        reqwest::StatusCode::NOT_FOUND | reqwest::StatusCode::GONE
    ) {
        return Some(FetchError::NotFound);
    }
    if status.is_client_error() || status.is_server_error() {
        return Some(FetchError::Network {
            message: format!("HTTP {}", status.as_u16()),
        });
    }
    None
}

/// Status mapping, body cap, then content-type dispatch: HTML is extracted, plain text
/// types become a page with only text, anything else is unsupported.
async fn build_page(
    settings: &FetchSettings,
    url: &str,
    mut response: reqwest::Response,
) -> Result<Page, FetchError> {
    if let Some(error) = status_error(response.status()) {
        return Err(error);
    }

    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_string();
    let final_url = response.url().to_string();

    // Read the body up to max_bytes, then stop reading beyond it.
    let mut body: Vec<u8> = Vec::new();
    while body.len() < settings.max_bytes {
        match response.chunk().await {
            Ok(Some(chunk)) => body.extend_from_slice(&chunk),
            Ok(None) => break,
            Err(error) => return Err(transport_error(error)),
        }
    }

    let kind = content_type.to_ascii_lowercase();
    if kind.contains("html") {
        let html = String::from_utf8_lossy(&body);
        return Ok(extract::extract(url, &final_url, &html));
    }
    if TEXT_TYPES.iter().any(|text_type| kind.contains(text_type)) {
        let text = String::from_utf8_lossy(&body);
        let text = text.trim();
        let text =
            (!text.is_empty()).then(|| text.chars().take(MAX_PAGE_TEXT_CHARS).collect::<String>());
        return Ok(Page {
            url: url.to_string(),
            final_url,
            title: None,
            description: None,
            site: None,
            price: None,
            brand: None,
            specs: None,
            text,
        });
    }
    Err(FetchError::Unsupported {
        reason: content_type
            .split(';')
            .next()
            .unwrap_or_default()
            .trim()
            .to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    /// Installs the rustls ring crypto provider for the process (reqwest is built
    /// with `rustls-no-provider`, R10). The crate's integration tests install it
    /// in `tests/common`; src unit tests need their own copy.
    #[allow(
        deprecated,
        reason = "ring has no post-quantum replacement; reqwest is built with rustls-no-provider (R10)"
    )]
    fn ring_provider() {
        let _ = rustls::crypto::ring::default_provider().install_default();
    }

    /// A fetcher for the mock servers; the test `check` stands in for the SSRF
    /// guard, so `allow_private` is not what decides where a hop may go.
    fn fetcher() -> HttpFetcher {
        ring_provider();
        HttpFetcher::new(FetchSettings {
            allow_private: true,
            ..Default::default()
        })
        .unwrap()
    }

    /// The URL `route` on the mock server.
    fn server_url(server: &MockServer, route: &str) -> Url {
        format!("{}{}", server.uri(), route).parse().unwrap()
    }

    /// The mock server's `host:port`, as (host, port).
    fn server_origin(server: &MockServer) -> (String, u16) {
        let url = server_url(server, "/");
        (
            url.host_str().unwrap().to_string(),
            url.port_or_known_default().unwrap(),
        )
    }

    /// An HTML response of the given body.
    fn html(body: &str) -> ResponseTemplate {
        ResponseTemplate::new(200).set_body_raw(body, "text/html; charset=utf-8")
    }

    /// A check that allows only `server`'s own `host:port` and refuses anything
    /// else with the guard's `NotAllowed`: a redirect to another loopback port
    /// stands for a private address. No addresses are returned, so no hop is
    /// pinned.
    macro_rules! only_server {
        ($server:expr) => {{
            let (host, port) = server_origin($server);
            move |url: Url| {
                let (host, port) = (host.clone(), port);
                async move {
                    if url.host_str() == Some(host.as_str())
                        && url.port_or_known_default() == Some(port)
                    {
                        Ok(Vec::new())
                    } else {
                        Err(FetchError::NotAllowed {
                            reason: "not the mock server".to_string(),
                        })
                    }
                }
            }
        }};
    }

    /// The mock server's address as a `SocketAddr` (its host is loopback).
    fn server_address(server: &MockServer) -> SocketAddr {
        let (host, port) = server_origin(server);
        SocketAddr::from((host.parse::<std::net::IpAddr>().unwrap(), port))
    }

    /// The vetted addresses pin the hop: the request reaches the mock server
    /// even though the URL's name is `.invalid` and no DNS can answer it.
    #[tokio::test]
    async fn a_pinned_address_is_used_instead_of_dns() {
        ring_provider();
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/page"))
            .respond_with(html("<html><body><main>pinned</main></body></html>"))
            .mount(&server)
            .await;
        let addr = server_address(&server);
        let fetcher = fetcher();
        let url: Url = format!("http://pinned.invalid:{}/page", addr.port())
            .parse()
            .unwrap();
        let result = fetcher
            .fetch_guarded(url, move |_url: Url| {
                let addrs = vec![addr];
                async move { Ok::<Vec<SocketAddr>, FetchError>(addrs) }
            })
            .await;
        // The server is dropped before the result's own unwrap and the assert can
        // panic.
        drop(server);
        let page = result.unwrap();
        assert_eq!(page.text.as_deref(), Some("pinned"));
    }

    /// Both hops are pinned to their own addresses: the redirect to a second
    /// `.invalid` name still lands on its mock server, so a client that followed
    /// redirects itself, or pinned only the first hop, never gets there.
    #[tokio::test]
    async fn a_redirect_holds_the_pinned_client_on_every_hop() {
        ring_provider();
        let first = MockServer::start().await;
        let second = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/start"))
            .respond_with(ResponseTemplate::new(302).insert_header(
                "location",
                format!(
                    "http://second.invalid:{}/page",
                    server_address(&second).port()
                ),
            ))
            .mount(&first)
            .await;
        Mock::given(method("GET"))
            .and(path("/page"))
            .respond_with(html("<html><body><main>landed</main></body></html>"))
            .mount(&second)
            .await;
        let first_addr = server_address(&first);
        let second_addr = server_address(&second);
        let fetcher = fetcher();
        let url: Url = format!("http://first.invalid:{}/start", first_addr.port())
            .parse()
            .unwrap();
        let result = fetcher
            .fetch_guarded(url, move |url: Url| {
                let addrs = match url.host_str() {
                    Some("first.invalid") => vec![first_addr],
                    Some("second.invalid") => vec![second_addr],
                    _ => vec![],
                };
                async move { Ok::<Vec<SocketAddr>, FetchError>(addrs) }
            })
            .await;
        // The servers are dropped before the result's own unwrap and the assert
        // can panic.
        drop(first);
        drop(second);
        let page = result.unwrap();
        assert_eq!(page.text.as_deref(), Some("landed"));
    }

    /// A page at `/start` answering `302 Location: http://127.0.0.1:<other
    /// port>/secret`: the hop is refused with `NotAllowed` and the second server
    /// receives no request.
    #[tokio::test]
    async fn a_redirect_to_a_refused_address_is_refused() {
        let start = MockServer::start().await;
        let secret = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/start"))
            .respond_with(ResponseTemplate::new(302).insert_header(
                "location",
                format!("http://127.0.0.1:{}/secret", server_origin(&secret).1),
            ))
            .mount(&start)
            .await;
        Mock::given(method("GET"))
            .and(path("/secret"))
            .respond_with(ResponseTemplate::new(200).set_body_string("secret"))
            .mount(&secret)
            .await;

        let result = fetcher()
            .follow_guarded(
                server_url(&start, "/start"),
                browser_headers(),
                only_server!(&start),
            )
            .await;
        // The requests are taken and the servers dropped before the result's own
        // unwrap and the asserts can panic.
        let secret_requests = secret.received_requests().await.unwrap();
        drop(secret);
        drop(start);
        let error = result.unwrap_err();
        assert!(matches!(error, FetchError::NotAllowed { .. }), "{error}");
        assert!(
            secret_requests.is_empty(),
            "the refused hop was never requested"
        );
    }

    /// A relative redirect on the same allowed server is followed: the page's
    /// `final_url` ends with the target route.
    #[tokio::test]
    async fn a_relative_redirect_is_followed() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/start"))
            .respond_with(ResponseTemplate::new(302).insert_header("location", "/next"))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/next"))
            .respond_with(html("<html><body><main>landed</main></body></html>"))
            .mount(&server)
            .await;

        let result = fetcher()
            .fetch_guarded(server_url(&server, "/start"), only_server!(&server))
            .await;
        // The server is dropped before the result's own unwrap and the asserts can
        // panic.
        drop(server);
        let page = result.unwrap();
        assert!(page.final_url.ends_with("/next"), "{}", page.final_url);
        assert_eq!(page.text.as_deref(), Some("landed"));
    }

    /// A chain of redirects on the mock server: `/start` → `/r1` → … →
    /// `/r{hops}`, the last answering with a page.
    async fn mount_chain(server: &MockServer, hops: usize) {
        Mock::given(method("GET"))
            .and(path("/start"))
            .respond_with(ResponseTemplate::new(302).insert_header("location", "/r1"))
            .mount(server)
            .await;
        for hop in 1..hops {
            Mock::given(method("GET"))
                .and(path(format!("/r{hop}")))
                .respond_with(
                    ResponseTemplate::new(302).insert_header("location", format!("/r{}", hop + 1)),
                )
                .mount(server)
                .await;
        }
        Mock::given(method("GET"))
            .and(path(format!("/r{hops}")))
            .respond_with(html("<html><body><main>end of chain</main></body></html>"))
            .mount(server)
            .await;
    }

    /// Five slow redirects, each under the per-request timeout but over the one
    /// deadline (`3 × 1 s`): the fetch ends in `Timeout`, not in five waits.
    #[tokio::test]
    async fn slow_redirects_hit_one_deadline() {
        ring_provider();
        let server = MockServer::start().await;
        let delay = Duration::from_millis(800);
        Mock::given(method("GET"))
            .and(path("/start"))
            .respond_with(
                ResponseTemplate::new(302)
                    .insert_header("location", "/r1")
                    .set_delay(delay),
            )
            .mount(&server)
            .await;
        for hop in 1..5 {
            Mock::given(method("GET"))
                .and(path(format!("/r{hop}")))
                .respond_with(
                    ResponseTemplate::new(302)
                        .insert_header("location", format!("/r{}", hop + 1))
                        .set_delay(delay),
                )
                .mount(&server)
                .await;
        }
        Mock::given(method("GET"))
            .and(path("/r5"))
            .respond_with(html("<html><body><main>end</main></body></html>").set_delay(delay))
            .mount(&server)
            .await;

        let fetcher = HttpFetcher::new(FetchSettings {
            timeout_secs: 1,
            allow_private: true,
            ..Default::default()
        })
        .unwrap();
        let first = fetcher
            .fetch_guarded(server_url(&server, "/start"), only_server!(&server))
            .await;
        let second = fetcher
            .read_raw_guarded(server_url(&server, "/start"), 1024, only_server!(&server))
            .await;
        // The server is dropped before the results' own unwraps and the asserts can
        // panic.
        drop(server);
        let error = first.unwrap_err();
        assert_eq!(error, FetchError::Timeout);
        let error = second.unwrap_err();
        assert_eq!(error, FetchError::Timeout);
    }

    /// A check that allows exactly the given `host:port` pairs and refuses
    /// anything else with the guard's `NotAllowed`.
    macro_rules! only_hosts {
        ($pairs:expr) => {{
            let pairs: Vec<(String, Option<u16>)> = $pairs;
            move |url: Url| {
                let pairs = pairs.clone();
                async move {
                    let host = url.host_str().unwrap_or_default().to_string();
                    let port = url.port_or_known_default();
                    if pairs.contains(&(host, port)) {
                        Ok(Vec::new())
                    } else {
                        Err(FetchError::NotAllowed {
                            reason: "not allowed".to_string(),
                        })
                    }
                }
            }
        }};
    }

    /// A raw server that answers every request: the headers at once, the body
    /// `delay` later — the body read is what the deadline must cover. Each
    /// connection gets its own thread, so the two fetches never wait on each
    /// other.
    fn delayed_body_server(delay: Duration) -> (String, (String, u16)) {
        use std::io::{BufRead, BufReader, Write};
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                std::thread::spawn(move || {
                    // The request is dropped: read past the headers (the empty line ends them).
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let mut line = String::new();
                    loop {
                        match reader.read_line(&mut line) {
                            Ok(0) => break,
                            Ok(_) => {
                                if line == "\r\n" {
                                    break;
                                }
                                line.clear();
                            }
                            Err(_) => break,
                        }
                    }
                    let body = "<html><body><main>landed</main></body></html>";
                    let _ = write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.flush();
                    // `park_timeout` may wake early, so wait until the time has
                    // really passed: the body must end after the delay.
                    let started = std::time::Instant::now();
                    while started.elapsed() < delay {
                        std::thread::park_timeout(Duration::from_millis(1));
                    }
                    let _ = stream.write_all(body.as_bytes());
                    let _ = stream.flush();
                });
            }
        });
        (
            format!("http://127.0.0.1:{port}/page"),
            ("127.0.0.1".to_string(), port),
        )
    }

    /// The body read is inside the deadline: three slow redirects (800 ms each)
    /// and a page whose headers come at once but whose body ends 800 ms later —
    /// over the one deadline (`3 × 1 s`), for both halves. Moving the body read
    /// outside the deadline would let it finish and fail this test.
    #[tokio::test]
    async fn a_slow_body_read_hits_the_deadline() {
        ring_provider();
        let server = MockServer::start().await;
        let delay = Duration::from_millis(800);
        Mock::given(method("GET"))
            .and(path("/start"))
            .respond_with(
                ResponseTemplate::new(302)
                    .insert_header("location", "/r1")
                    .set_delay(delay),
            )
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/r1"))
            .respond_with(
                ResponseTemplate::new(302)
                    .insert_header("location", "/r2")
                    .set_delay(delay),
            )
            .mount(&server)
            .await;
        let (page_url, page_origin) = delayed_body_server(delay);
        Mock::given(method("GET"))
            .and(path("/r2"))
            .respond_with(
                ResponseTemplate::new(302)
                    .insert_header("location", &page_url)
                    .set_delay(delay),
            )
            .mount(&server)
            .await;

        let (host, port) = server_origin(&server);
        let check_hosts = vec![(host, Some(port)), (page_origin.0, Some(page_origin.1))];
        let fetcher = HttpFetcher::new(FetchSettings {
            timeout_secs: 1,
            allow_private: true,
            ..Default::default()
        })
        .unwrap();
        let first = fetcher
            .fetch_guarded(
                server_url(&server, "/start"),
                only_hosts!(check_hosts.clone()),
            )
            .await;
        let second = fetcher
            .read_raw_guarded(
                server_url(&server, "/start"),
                1024,
                only_hosts!(check_hosts),
            )
            .await;
        // The server is dropped before the results' own unwraps and the asserts can
        // panic.
        drop(server);
        let error = first.unwrap_err();
        assert_eq!(error, FetchError::Timeout);
        let error = second.unwrap_err();
        assert_eq!(error, FetchError::Timeout);
    }

    /// Five chained redirects are followed to the end; six are too many.
    #[tokio::test]
    async fn five_redirects_are_followed_and_six_are_too_many() {
        let server = MockServer::start().await;
        mount_chain(&server, 5).await;
        let result = fetcher()
            .fetch_guarded(server_url(&server, "/start"), only_server!(&server))
            .await;
        // The server is dropped before the result's own unwrap and the assert can
        // panic.
        drop(server);
        let page = result.unwrap();
        assert!(page.final_url.ends_with("/r5"), "{}", page.final_url);

        let server = MockServer::start().await;
        mount_chain(&server, 6).await;
        let result = fetcher()
            .fetch_guarded(server_url(&server, "/start"), only_server!(&server))
            .await;
        // The server is dropped before the result's own unwrap and the assert can
        // panic.
        drop(server);
        let error = result.unwrap_err();
        assert_eq!(
            error,
            FetchError::Network {
                message: "too many redirects".to_string()
            }
        );
    }

    /// `fetch_raw` refuses a redirect to a refused address the same way: the hop
    /// is refused, the second server is never asked.
    #[tokio::test]
    async fn fetch_raw_refuses_a_redirect_like_fetch_does() {
        let start = MockServer::start().await;
        let secret = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/start"))
            .respond_with(ResponseTemplate::new(302).insert_header(
                "location",
                format!("http://127.0.0.1:{}/secret", server_origin(&secret).1),
            ))
            .mount(&start)
            .await;
        Mock::given(method("GET"))
            .and(path("/secret"))
            .respond_with(ResponseTemplate::new(200).set_body_string("secret"))
            .mount(&secret)
            .await;

        let result = fetcher()
            .read_raw_guarded(server_url(&start, "/start"), 1024, only_server!(&start))
            .await;
        // The requests are taken and the servers dropped before the result's own
        // unwrap and the asserts can panic.
        let secret_requests = secret.received_requests().await.unwrap();
        drop(secret);
        drop(start);
        let error = result.unwrap_err();
        assert!(matches!(error, FetchError::NotAllowed { .. }), "{error}");
        assert!(
            secret_requests.is_empty(),
            "the refused hop was never requested"
        );
    }

    /// The guard refuses cloud metadata and private ranges directly (the
    /// integration test names loopback and non-http only).
    #[tokio::test]
    async fn the_guard_refuses_metadata_and_private_addresses() {
        for url in ["http://169.254.169.254/", "http://10.0.0.1/"] {
            let parsed = Url::parse(url).unwrap();
            let error = guard::check(&parsed, false).await.unwrap_err();
            assert!(
                matches!(error, FetchError::NotAllowed { .. }),
                "{url}: {error}"
            );
        }
    }
}
