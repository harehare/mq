use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use chromiumoxide::cdp::browser_protocol::page::EventLifecycleEvent;
use futures::StreamExt;
use reqwest::Client as ReqwestClient;
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderValue, LOCATION, REFERER};
use tokio::time::sleep;
use url::Url;

const MAX_REDIRECTS: usize = 10;

/// Timeout in seconds of the plain client that stands in for a browser.
const PLAIN_HTTP_TIMEOUT: f64 = 30.0;

/// Exponential backoff config for retrying failed requests.
///
/// Retries on network errors, `429`, and `5xx`; other client errors (e.g. `404`) are not retried.
#[derive(Debug, Clone, PartialEq)]
pub struct RetryConfig {
    /// Retry attempts after the initial request fails.
    pub max_retries: u32,
    /// Delay before the first retry.
    pub initial_backoff: Duration,
    /// Upper bound on the backoff delay.
    pub max_backoff: Duration,
    /// Multiplier applied to the backoff delay after each attempt.
    pub backoff_multiplier: f64,
}

impl Default for RetryConfig {
    fn default() -> Self {
        Self {
            max_retries: 3,
            initial_backoff: Duration::from_millis(500),
            max_backoff: Duration::from_secs(10),
            backoff_multiplier: 2.0,
        }
    }
}

impl RetryConfig {
    /// Disables retries; a failed request fails immediately.
    pub fn disabled() -> Self {
        Self {
            max_retries: 0,
            ..Default::default()
        }
    }

    fn next_backoff(&self, current: Duration) -> Duration {
        let multiplier = self.backoff_multiplier.max(1.0);
        Duration::from_secs_f64(current.as_secs_f64() * multiplier).min(self.max_backoff)
    }
}

/// `Authorization` header credentials for a `reqwest`-based [`HttpClient`].
#[derive(Debug, Clone)]
pub enum AuthConfig {
    /// `Authorization: Basic <base64(user:pass)>`.
    Basic {
        /// User name.
        username: String,
        /// Password, if any.
        password: Option<String>,
    },
    /// `Authorization: Bearer <token>`.
    Bearer {
        /// The bearer token.
        token: String,
    },
}

/// Headers and auth that are sent only to the origin they were issued for.
///
/// Every redirect hop is checked, so they never follow a request to another host or port.
#[derive(Debug, Clone)]
pub struct Credentials {
    /// `None` if there is nothing to send and only `timeout` matters.
    origin: Option<Url>,
    headers: HeaderMap,
    /// Basic auth from the origin's userinfo, set by the client constructor.
    fallback_auth: Option<HeaderValue>,
    /// Limit for one fetch including every redirect hop but not the waits before them,
    /// set by the client constructor.
    timeout: Option<Duration>,
}

impl Credentials {
    /// Scopes `headers` and `auth` to the origin of `origin`.
    ///
    /// Userinfo in `origin` is used as Basic auth if neither of them sets `Authorization`
    /// and the requested URL has no userinfo of its own.
    ///
    /// `auth`, if set, overrides any `Authorization` entry already in `headers`.
    pub fn new(origin: Url, mut headers: HeaderMap, auth: Option<AuthConfig>) -> Result<Self, String> {
        if let Some(auth) = auth {
            let value = match auth {
                AuthConfig::Basic { username, password } => {
                    let credentials = format!("{}:{}", username, password.unwrap_or_default());
                    format!("Basic {}", BASE64.encode(credentials))
                }
                AuthConfig::Bearer { token } => format!("Bearer {}", token),
            };
            let mut value = HeaderValue::from_str(&value).map_err(|e| format!("Invalid auth credentials: {}", e))?;
            value.set_sensitive(true);
            headers.insert(AUTHORIZATION, value);
        }

        Ok(Self {
            origin: Some(origin),
            headers,
            fallback_auth: None,
            timeout: None,
        })
    }

    fn applies_to(&self, url: &Url) -> bool {
        self.origin.as_ref().is_some_and(|origin| is_same_origin(origin, url))
    }
}

/// Same host and port as `origin`, also allowing the upgrade from `http` to `https` on default ports.
fn is_same_origin(origin: &Url, url: &Url) -> bool {
    let same_origin = url.scheme() == origin.scheme() && url.port_or_known_default() == origin.port_or_known_default();
    let upgraded = origin.scheme() == "http"
        && origin.port_or_known_default() == Some(80)
        && url.scheme() == "https"
        && url.port_or_known_default() == Some(443);
    url.host_str() == origin.host_str() && (same_origin || upgraded)
}

/// Why a fetch failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FetchErrorKind {
    /// Connection, timeout or body read failure, or a browser error.
    Network,
    /// The server answered with a non-success HTTP status.
    Status(u16),
    /// The response is not HTML and [`FetchOptions::html_only`] is set.
    NotHtml,
    /// The response body exceeds [`FetchOptions::max_bytes`].
    TooLarge,
    /// The redirect chain is too long.
    TooManyRedirects,
    /// robots.txt disallows the URL or one it redirects to.
    Disallowed,
}

/// A failed fetch.
#[derive(Debug, Clone)]
pub struct FetchError {
    /// What went wrong.
    pub kind: FetchErrorKind,
    /// Human-readable description.
    pub message: String,
}

impl FetchError {
    pub(crate) fn new(kind: FetchErrorKind, message: String) -> Self {
        Self { kind, message }
    }

    pub(crate) fn network(message: String) -> Self {
        Self::new(FetchErrorKind::Network, message)
    }

    /// Network errors, `429` and `5xx` are worth retrying.
    fn is_retryable(&self) -> bool {
        match self.kind {
            FetchErrorKind::Network => true,
            FetchErrorKind::Status(code) => code == 429 || code >= 500,
            FetchErrorKind::NotHtml
            | FetchErrorKind::TooLarge
            | FetchErrorKind::TooManyRedirects
            | FetchErrorKind::Disallowed => false,
        }
    }
}

impl std::fmt::Display for FetchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

/// Awaited before every request of a fetch: the first one, each redirect hop and each retry.
///
/// Browser clients follow redirects on their own, so there it sees only the requested URL.
pub(crate) trait RequestGate: Sync {
    /// Waits until `url` may be requested, or fails if it must not be.
    fn before_request(&self, url: &Url) -> impl Future<Output = Result<(), FetchError>> + Send;
}

struct NoGate;

impl RequestGate for NoGate {
    async fn before_request(&self, _: &Url) -> Result<(), FetchError> {
        Ok(())
    }
}

/// Constraints on a fetched response. The default accepts anything.
///
/// Content type and size are enforced for the `reqwest` client only. Browser
/// clients cannot report the response headers, so only `max_bytes` is checked,
/// after the page has been rendered.
#[derive(Debug, Clone, Copy, Default)]
pub struct FetchOptions {
    /// Reject responses whose `Content-Type` is not HTML.
    pub html_only: bool,
    /// Reject responses larger than this many bytes.
    pub max_bytes: Option<usize>,
}

/// Wait strategy configuration for headless Chrome.
///
/// These strategies are applied after the browser's `load` event fires.
/// Multiple strategies can be combined; they are executed in order:
/// network-idle / selector wait first, then the fixed delay.
#[derive(Debug, Clone, Default)]
pub struct ChromiumWaitConfig {
    /// Optional fixed delay applied after all other strategies complete.
    pub fixed_delay: Duration,
    /// If set, poll for this CSS selector to appear in the DOM before
    /// proceeding. Times out after `strategy_timeout`.
    pub wait_for_selector: Option<String>,
    /// If `true`, wait for the browser's `networkIdle` CDP lifecycle event
    /// before proceeding. Times out after `strategy_timeout`.
    pub network_idle: bool,
    /// Maximum time to wait for `wait_for_selector` or `network_idle`.
    /// Defaults to 30 seconds.
    pub strategy_timeout: Duration,
}

/// A fetched page body and the URL it was served from after redirects.
#[derive(Debug, Clone)]
pub struct Fetched {
    /// Response body.
    pub content: String,
    /// URL after following redirects.
    pub final_url: Url,
}

/// Enum for different HTTP client implementations
#[derive(Debug, Clone)]
pub enum HttpClient {
    /// Plain HTTP client with retry settings and origin-scoped credentials.
    ///
    /// The client must not follow redirects itself ([`reqwest::redirect::Policy::none`]), or
    /// credentials and crawl delays are not checked per hop; prefer
    /// [`HttpClient::new_reqwest_with_options`].
    Reqwest(ReqwestClient, RetryConfig, Option<Arc<Credentials>>),
    /// WebDriver-driven browser with retry settings.
    Fantoccini(fantoccini::Client, RetryConfig),
    /// Headless Chrome via CDP.
    /// `new_page()` waits for the `load` event, which covers synchronous JS
    /// execution. Additional wait strategies in [`ChromiumWaitConfig`] can be
    /// used to handle SPAs that fetch data asynchronously after load.
    Chromium(
        Arc<chromiumoxide::Browser>,
        ChromiumWaitConfig,
        RetryConfig,
        Option<Arc<tempfile::TempDir>>,
    ),
}

impl Default for HttpClient {
    fn default() -> Self {
        Self::Reqwest(
            ReqwestClient::builder()
                .user_agent(format!("mq crawler/0.1 ({})", env!("CARGO_PKG_HOMEPAGE")))
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .expect("Failed to build default reqwest client"),
            RetryConfig::default(),
            None,
        )
    }
}

impl HttpClient {
    /// Create a new reqwest-based HTTP client optimized for single-domain crawling
    pub fn new_reqwest(timeout: f64) -> Result<Self, String> {
        Self::new_reqwest_with_options(timeout, 3, RetryConfig::default(), None)
    }

    /// Create a new reqwest-based HTTP client optimized for multi-domain crawling
    pub fn new_reqwest_multi_domain(timeout: f64, max_idle_per_host: usize) -> Result<Self, String> {
        Self::new_reqwest_with_options(timeout, max_idle_per_host, RetryConfig::default(), None)
    }

    /// Create a reqwest-based HTTP client with retry and origin-scoped headers/cookies/auth.
    pub fn new_reqwest_with_options(
        timeout: f64,
        max_idle_per_host: usize,
        retry_config: RetryConfig,
        credentials: Option<Credentials>,
    ) -> Result<Self, String> {
        let timeout = Duration::from_secs(timeout as u64);
        let client = ReqwestClient::builder()
            .user_agent(format!("mq crawler/0.1 ({})", env!("CARGO_PKG_HOMEPAGE")))
            .pool_max_idle_per_host(max_idle_per_host)
            .pool_idle_timeout(Duration::from_secs(90))
            .timeout(timeout)
            .connect_timeout(Duration::from_secs(10))
            .tcp_keepalive(Duration::from_secs(120))
            // Followed in `send`, which checks each hop.
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| format!("Failed to build reqwest client: {}", e))?;
        let mut credentials = credentials.unwrap_or_else(|| Credentials {
            origin: None,
            headers: HeaderMap::new(),
            fallback_auth: None,
            timeout: None,
        });
        if let Some(origin) = &mut credentials.origin {
            credentials.fallback_auth = url_auth(&client, origin);
            *origin = without_userinfo(origin);
        }
        credentials.timeout = Some(timeout);
        Ok(Self::Reqwest(client, retry_config, Some(Arc::new(credentials))))
    }

    /// Create a headless Chrome client that launches Chrome/Chromium automatically.
    /// No external WebDriver server is required; only Chrome/Chromium must be installed.
    /// If `chrome_path` is `None`, the system Chrome is auto-detected.
    ///
    /// Pages are fetched after the browser's `load` event fires, which includes
    /// synchronous JavaScript execution. Additional wait strategies in
    /// [`ChromiumWaitConfig`] (network-idle, CSS selector polling, fixed delay)
    /// can be layered on top for SPAs that fetch data asynchronously after load.
    pub async fn new_chromium(
        chrome_path: Option<PathBuf>,
        wait_config: ChromiumWaitConfig,
        retry_config: RetryConfig,
    ) -> Result<Self, String> {
        let mut config_builder = chromiumoxide::browser::BrowserConfig::builder().arg("--disable-gpu");

        if let Some(path) = chrome_path {
            config_builder = config_builder.chrome_executable(path);
        }

        let temp_dir = tempfile::tempdir().map_err(|e| format!("Failed to create temporary directory: {}", e))?;
        config_builder = config_builder.user_data_dir(temp_dir.path());

        let config = config_builder
            .build()
            .map_err(|e| format!("Failed to build Chrome config: {}", e))?;

        let (browser, mut handler) = chromiumoxide::Browser::launch(config)
            .await
            .map_err(|e| format!("Failed to launch Chrome: {}", e))?;

        // Run the browser event loop in a background task.
        // Errors from individual events are logged but do not stop the loop:
        // breaking early would drop the receiver and cause all subsequent
        // page operations to fail with "send failed because receiver is gone".
        tokio::spawn(async move {
            while let Some(h) = handler.next().await {
                if let Err(e) = h {
                    tracing::debug!("Browser handler event error: {}", e);
                }
            }
        });

        Ok(Self::Chromium(
            Arc::new(browser),
            wait_config,
            retry_config,
            Some(Arc::new(temp_dir)),
        ))
    }

    /// A client that returns response bodies as sent, since browsers only return rendered markup.
    ///
    /// Stands in for a browser with the same retries and Basic auth from the userinfo of
    /// `origin`, sent to that origin only. A `reqwest` client is returned as is.
    pub(crate) fn plain_http(&self, origin: &Url) -> Result<Self, String> {
        match self {
            HttpClient::Reqwest(..) => Ok(self.clone()),
            HttpClient::Fantoccini(..) | HttpClient::Chromium(..) => Self::new_reqwest_with_options(
                PLAIN_HTTP_TIMEOUT,
                3,
                self.retry_config().clone(),
                Some(Credentials::new(origin.clone(), HeaderMap::new(), None)?),
            ),
        }
    }

    fn retry_config(&self) -> &RetryConfig {
        match self {
            HttpClient::Reqwest(_, retry_config, _) => retry_config,
            HttpClient::Fantoccini(_, retry_config) => retry_config,
            HttpClient::Chromium(_, _, retry_config, _) => retry_config,
        }
    }

    /// Fetch content from a URL, retrying transient failures with
    /// exponential backoff according to this client's [`RetryConfig`].
    pub async fn fetch(&self, url: Url) -> Result<String, String> {
        self.fetch_with(url, FetchOptions::default())
            .await
            .map(|f| f.content)
            .map_err(|e| e.message)
    }

    /// Like [`HttpClient::fetch`], with `options` applied and a typed error.
    pub async fn fetch_with(&self, url: Url, options: FetchOptions) -> Result<Fetched, FetchError> {
        self.fetch_gated(url, options, &NoGate).await
    }

    /// Like [`HttpClient::fetch_with`], awaiting `gate` before every request.
    pub(crate) async fn fetch_gated(
        &self,
        url: Url,
        options: FetchOptions,
        gate: &impl RequestGate,
    ) -> Result<Fetched, FetchError> {
        let retry_config = self.retry_config().clone();
        let mut backoff = retry_config.initial_backoff;
        let mut attempt: u32 = 0;

        loop {
            match self.fetch_once(url.clone(), options, gate).await {
                Ok(content) => return Ok(content),
                Err(err) if err.is_retryable() && attempt < retry_config.max_retries => {
                    attempt += 1;
                    tracing::warn!(
                        "Fetch attempt {}/{} failed for {}: {}. Retrying in {:?}.",
                        attempt,
                        retry_config.max_retries,
                        without_userinfo(&url),
                        err,
                        backoff
                    );
                    sleep(backoff).await;
                    backoff = retry_config.next_backoff(backoff);
                }
                Err(err) => return Err(err),
            }
        }
    }

    async fn fetch_once(
        &self,
        url: Url,
        options: FetchOptions,
        gate: &impl RequestGate,
    ) -> Result<Fetched, FetchError> {
        let fetched = self.fetch_raw(url.clone(), options, gate).await?;
        match (self, options.max_bytes) {
            (HttpClient::Reqwest(..), _) | (_, None) => Ok(fetched),
            (_, Some(max)) if fetched.content.len() <= max => Ok(fetched),
            (_, Some(max)) => Err(too_large(&url, max)),
        }
    }

    async fn fetch_raw(&self, url: Url, options: FetchOptions, gate: &impl RequestGate) -> Result<Fetched, FetchError> {
        match self {
            HttpClient::Reqwest(client, _, credentials) => {
                let mut response = send(client, credentials.as_deref(), &url, gate).await?;

                let final_url = response.url().clone();
                let status = response.status();
                if !status.is_success() {
                    return Err(FetchError::new(
                        FetchErrorKind::Status(status.as_u16()),
                        format!("Request to {} failed with status: {}", without_userinfo(&url), status),
                    ));
                }

                let content_type = response
                    .headers()
                    .get(CONTENT_TYPE)
                    .and_then(|value| value.to_str().ok())
                    .map(str::to_string);

                if options.html_only
                    && let Some(content_type) = &content_type
                    && !is_html_content_type(content_type)
                {
                    return Err(FetchError::new(
                        FetchErrorKind::NotHtml,
                        format!(
                            "Response from {} is not HTML (Content-Type: {})",
                            without_userinfo(&url),
                            content_type
                        ),
                    ));
                }

                if let Some(max) = options.max_bytes
                    && response.content_length().is_some_and(|len| len > max as u64)
                {
                    return Err(too_large(&url, max));
                }

                let mut body = Vec::new();
                while let Some(chunk) = response
                    .chunk()
                    .await
                    .map_err(|e| FetchError::network(format!("Failed to read response body: {}", e)))?
                {
                    if let Some(max) = options.max_bytes
                        && body.len() + chunk.len() > max
                    {
                        return Err(too_large(&url, max));
                    }
                    body.extend_from_slice(&chunk);
                }

                Ok(Fetched {
                    content: decode_body(&body, content_type.as_deref()),
                    final_url,
                })
            }
            HttpClient::Fantoccini(client, _) => {
                gate.before_request(&url).await?;
                let url_str = url.as_str();
                let shown = without_userinfo(&url);

                client
                    .goto(url_str)
                    .await
                    .map_err(|e| FetchError::network(format!("Fantoccini failed to navigate to {}: {}", shown, e)))?;

                let page_source = client
                    .source()
                    .await
                    .map_err(|e| FetchError::network(format!("Fantoccini failed to get page source: {}", e)))?;

                let final_url = client.current_url().await.unwrap_or(url);
                Ok(Fetched {
                    content: page_source,
                    final_url,
                })
            }
            HttpClient::Chromium(browser, config, _, _) => {
                gate.before_request(&url).await?;
                // Open a blank page first so we can register event listeners
                // BEFORE navigating. This eliminates the race condition where
                // networkIdle fires between the `load` event and listener
                // registration when using new_page(url) directly.
                let page = browser
                    .new_page("about:blank")
                    .await
                    .map_err(|e| FetchError::network(format!("Chrome failed to open blank page: {}", e)))?;

                // Strategy 1: register the networkIdle listener BEFORE navigation
                // so no lifecycle event can slip past between load and registration.
                let network_idle_listener = if config.network_idle {
                    match page.event_listener::<EventLifecycleEvent>().await {
                        Ok(events) => Some(events),
                        Err(e) => {
                            tracing::warn!(
                                "Failed to register networkIdle listener for {}: {}",
                                without_userinfo(&url),
                                e
                            );
                            None
                        }
                    }
                } else {
                    None
                };

                let shown = without_userinfo(&url);
                let result = async {
                    // Navigate to the target URL after the listener is in place.
                    page.goto(url.as_str())
                        .await
                        .map_err(|e| format!("Chrome failed to navigate to {}: {}", shown, e))?;

                    // Now await the networkIdle event from the already-registered listener.
                    if let Some(mut events) = network_idle_listener {
                        let timeout = if config.strategy_timeout.is_zero() {
                            Duration::from_secs(30)
                        } else {
                            config.strategy_timeout
                        };

                        let _ = tokio::time::timeout(timeout, async {
                            while let Some(event) = events.next().await {
                                if event.name == "networkIdle" {
                                    break;
                                }
                            }
                        })
                        .await;
                    }

                    // Strategy 2: poll until a CSS selector appears in the DOM.
                    // Useful when you know a specific element that the SPA renders
                    // once its content is ready (e.g. `--headless-wait-for-selector "main"`).
                    if let Some(selector) = &config.wait_for_selector {
                        let timeout = if config.strategy_timeout.is_zero() {
                            Duration::from_secs(30)
                        } else {
                            config.strategy_timeout
                        };
                        let deadline = tokio::time::Instant::now() + timeout;
                        loop {
                            match page.find_element(selector.clone()).await {
                                Ok(_) => break,
                                Err(_) => {
                                    if tokio::time::Instant::now() >= deadline {
                                        tracing::warn!("Timed out waiting for selector '{}' on {}", selector, shown);
                                        break;
                                    }
                                    tokio::time::sleep(Duration::from_millis(200)).await;
                                }
                            }
                        }
                    }

                    // Strategy 3: fixed delay, applied on top of other strategies.
                    if !config.fixed_delay.is_zero() {
                        tokio::time::sleep(config.fixed_delay).await;
                    }

                    let content = page
                        .content()
                        .await
                        .map_err(|e| format!("Chrome failed to get content from {}: {}", shown, e))?;
                    let final_url = page
                        .url()
                        .await
                        .ok()
                        .flatten()
                        .and_then(|u| Url::parse(&u).ok())
                        .unwrap_or_else(|| url.clone());
                    Ok::<_, String>(Fetched { content, final_url })
                }
                .await;

                let _ = page.close().await;

                result.map_err(FetchError::network)
            }
        }
    }
}

/// Sends a GET request, following redirects here so that `gate` sees every hop.
///
/// Keeps what reqwest's own redirect handling provides: Basic auth from the URL's
/// userinfo on the same origin, `Referer` (same origin only), and one timeout for all hops.
async fn send(
    client: &ReqwestClient,
    credentials: Option<&Credentials>,
    url: &Url,
    gate: &impl RequestGate,
) -> Result<reqwest::Response, FetchError> {
    let failed =
        |reason: String| FetchError::network(format!("Failed to fetch URL {}: {}", without_userinfo(url), reason));

    // Counts only time spent on requests: `gate` may wait longer than the timeout.
    let mut remaining = credentials.and_then(|c| c.timeout);
    // A `Location` without userinfo would otherwise lose it.
    let url_auth = url_auth(client, url);
    let mut next = url.clone();
    let mut referer = None;

    for _ in 0..=MAX_REDIRECTS {
        gate.before_request(&next).await?;
        let mut headers = HeaderMap::new();
        if let Some(referer) = referer.take() {
            headers.insert(REFERER, referer);
        }
        // Later inserts win: start URL userinfo, then `url`'s userinfo, then configured headers.
        let scoped = credentials.filter(|c| c.applies_to(&next));
        if let Some(auth) = scoped.and_then(|c| c.fallback_auth.as_ref()) {
            headers.insert(AUTHORIZATION, auth.clone());
        }
        if let Some(url_auth) = url_auth.as_ref().filter(|_| is_same_origin(url, &next)) {
            headers.insert(AUTHORIZATION, url_auth.clone());
        }
        if let Some(scoped) = scoped {
            headers.extend(scoped.headers.clone());
        }

        let mut request = client.get(next.clone()).headers(headers);
        if let Some(remaining) = remaining {
            if remaining.is_zero() {
                return Err(failed("operation timed out".to_string()));
            }
            request = request.timeout(remaining);
        }
        let started = Instant::now();
        let response = request.send().await.map_err(|e| failed(e.to_string()))?;
        remaining = remaining.map(|remaining| remaining.saturating_sub(started.elapsed()));

        if !matches!(response.status().as_u16(), 301 | 302 | 303 | 307 | 308) {
            return Ok(response);
        }
        let location = response
            .headers()
            .get(LOCATION)
            .and_then(|value| std::str::from_utf8(value.as_bytes()).ok())
            .and_then(|location| next.join(location).ok());
        let Some(location) = location else {
            return Ok(response);
        };
        if is_same_origin(&next, &location) {
            referer = referer_value(&next);
        }
        next = location;
    }

    Err(FetchError::new(
        FetchErrorKind::TooManyRedirects,
        failed("too many redirects".to_string()).message,
    ))
}

/// The Basic auth header reqwest derives from `url`'s userinfo.
fn url_auth(client: &ReqwestClient, url: &Url) -> Option<HeaderValue> {
    let request = client.get(url.clone()).build().ok()?;
    request.headers().get(AUTHORIZATION).cloned()
}

/// `url` with any username and password removed, safe to log or store.
pub fn without_userinfo(url: &Url) -> Url {
    let mut url = url.clone();
    // These fail only for URLs that cannot carry userinfo in the first place.
    let _ = url.set_username("");
    let _ = url.set_password(None);
    url
}

/// `url` without userinfo and fragment, as a `Referer` value.
fn referer_value(url: &Url) -> Option<HeaderValue> {
    let mut referer = without_userinfo(url);
    referer.set_fragment(None);
    HeaderValue::from_str(referer.as_str()).ok()
}

fn too_large(url: &Url, max: usize) -> FetchError {
    FetchError::new(
        FetchErrorKind::TooLarge,
        format!("Response from {} exceeds the {} byte limit", without_userinfo(url), max),
    )
}

fn is_html_content_type(content_type: &str) -> bool {
    let essence = content_type.split(';').next().unwrap_or_default().trim();
    essence.eq_ignore_ascii_case("text/html") || essence.eq_ignore_ascii_case("application/xhtml+xml")
}

/// Decodes `body` using the `charset` of `content_type`, falling back to UTF-8.
fn decode_body(body: &[u8], content_type: Option<&str>) -> String {
    let encoding = content_type
        .and_then(|content_type| {
            content_type.split(';').skip(1).find_map(|param| {
                let (key, value) = param.split_once('=')?;
                key.trim()
                    .eq_ignore_ascii_case("charset")
                    .then(|| value.trim().trim_matches('"'))
            })
        })
        .and_then(|label| encoding_rs::Encoding::for_label(label.as_bytes()))
        .unwrap_or(encoding_rs::UTF_8);
    encoding.decode(body).0.into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_default_client_creation() {
        let client = HttpClient::default();
        assert!(matches!(client, HttpClient::Reqwest(..)));
    }

    #[test]
    fn test_new_reqwest_client() {
        let client = HttpClient::new_reqwest(30.0).unwrap();
        assert!(matches!(client, HttpClient::Reqwest(..)));
        assert_eq!(client.retry_config(), &RetryConfig::default());
    }

    #[test]
    fn test_new_reqwest_with_basic_auth() {
        let client = HttpClient::new_reqwest_with_options(
            30.0,
            3,
            RetryConfig::default(),
            Some(
                Credentials::new(
                    Url::parse("https://example.com").unwrap(),
                    HeaderMap::new(),
                    Some(AuthConfig::Basic {
                        username: "user".to_string(),
                        password: Some("pass".to_string()),
                    }),
                )
                .unwrap(),
            ),
        )
        .unwrap();
        assert!(matches!(client, HttpClient::Reqwest(..)));
    }

    #[test]
    fn test_new_reqwest_with_bearer_auth() {
        let client = HttpClient::new_reqwest_with_options(
            30.0,
            3,
            RetryConfig::default(),
            Some(
                Credentials::new(
                    Url::parse("https://example.com").unwrap(),
                    HeaderMap::new(),
                    Some(AuthConfig::Bearer {
                        token: "secret-token".to_string(),
                    }),
                )
                .unwrap(),
            ),
        )
        .unwrap();
        assert!(matches!(client, HttpClient::Reqwest(..)));
    }

    #[test]
    fn test_retry_config_next_backoff_respects_max() {
        let retry_config = RetryConfig {
            max_retries: 5,
            initial_backoff: Duration::from_secs(1),
            max_backoff: Duration::from_secs(3),
            backoff_multiplier: 2.0,
        };

        let backoff = retry_config.next_backoff(Duration::from_secs(1));
        assert_eq!(backoff, Duration::from_secs(2));

        let backoff = retry_config.next_backoff(backoff);
        assert_eq!(backoff, Duration::from_secs(3));

        let backoff = retry_config.next_backoff(backoff);
        assert_eq!(backoff, Duration::from_secs(3));
    }

    #[rstest::rstest]
    #[case("text/html", true)]
    #[case("Text/HTML; charset=utf-8", true)]
    #[case("application/xhtml+xml", true)]
    #[case("application/pdf", false)]
    #[case("text/plain", false)]
    fn test_is_html_content_type(#[case] content_type: &str, #[case] expected: bool) {
        assert_eq!(is_html_content_type(content_type), expected);
    }

    #[test]
    fn test_decode_body_uses_charset_param() {
        let sjis = [0x93, 0xfa, 0x96, 0x7b]; // "日本"
        assert_eq!(decode_body(&sjis, Some("text/html; charset=Shift_JIS")), "日本");
        assert_eq!(decode_body("日本".as_bytes(), Some("text/html")), "日本");
        assert_eq!(decode_body("日本".as_bytes(), None), "日本");
    }

    #[tokio::test]
    async fn test_fetch_with_enforces_max_bytes_while_streaming() {
        use httpmock::MockServer;

        let server = MockServer::start_async().await;
        server
            .mock_async(|when, then| {
                when.method(httpmock::Method::GET).path("/big");
                then.status(200).body("x".repeat(1000));
            })
            .await;

        let client = HttpClient::new_reqwest(5.0).unwrap();
        let url = Url::parse(&format!("http://{}/big", server.address())).unwrap();
        let options = |max_bytes| FetchOptions {
            html_only: false,
            max_bytes,
        };

        let err = client.fetch_with(url.clone(), options(Some(999))).await.unwrap_err();
        assert_eq!(err.kind, FetchErrorKind::TooLarge);
        assert_eq!(
            client.fetch_with(url, options(Some(1000))).await.unwrap().content.len(),
            1000
        );
    }

    #[rstest::rstest]
    #[case("https://example.com", "https://example.com/a", true)]
    #[case("https://example.com", "https://EXAMPLE.com:443/a", true)]
    #[case("http://example.com", "https://example.com/a", true)]
    #[case("https://example.com", "http://example.com/a", false)]
    #[case("https://example.com", "https://example.com:8443/a", false)]
    #[case("http://example.com:8080", "https://example.com/a", false)]
    #[case("https://example.com", "https://docs.example.com/a", false)]
    #[case("https://example.com", "https://example.com.evil.test/a", false)]
    fn test_credentials_applies_to(#[case] origin: &str, #[case] url: &str, #[case] expected: bool) {
        let credentials = Credentials::new(Url::parse(origin).unwrap(), HeaderMap::new(), None).unwrap();
        assert_eq!(credentials.applies_to(&Url::parse(url).unwrap()), expected);
    }

    #[tokio::test]
    async fn test_credentials_stay_on_origin() {
        use httpmock::{Method::GET, MockServer};

        let start = MockServer::start_async().await;
        let other = MockServer::start_async().await;

        // Matched first, so any request leaking a credential to `other` lands here.
        let mut leaks = Vec::new();
        for name in ["authorization", "cookie", "x-api-key"] {
            leaks.push(
                other
                    .mock_async(|when, then| {
                        when.header_exists(name);
                        then.status(500);
                    })
                    .await,
            );
        }
        let other_page = other
            .mock_async(|when, then| {
                when.method(GET).path("/page");
                then.status(200).body("other");
            })
            .await;
        other
            .mock_async(|when, then| {
                when.method(GET).path("/back");
                then.status(302).header("location", start.url("/private"));
            })
            .await;
        start
            .mock_async(|when, then| {
                when.method(GET).path("/out");
                then.status(302).header("location", other.url("/page"));
            })
            .await;
        start
            .mock_async(|when, then| {
                when.method(GET).path("/local");
                then.status(307).header("location", "/private");
            })
            .await;
        let private = start
            .mock_async(|when, then| {
                when.method(GET)
                    .path("/private")
                    .header("authorization", "Bearer secret")
                    .header("cookie", "session=abc")
                    .header("x-api-key", "key");
                then.status(200).body("private");
            })
            .await;

        let mut headers = HeaderMap::new();
        headers.insert("cookie", HeaderValue::from_static("session=abc"));
        headers.insert("x-api-key", HeaderValue::from_static("key"));
        let auth = AuthConfig::Bearer {
            token: "secret".to_string(),
        };
        let credentials = Credentials::new(Url::parse(&start.url("/")).unwrap(), headers, Some(auth)).unwrap();
        let client = HttpClient::new_reqwest_with_options(5.0, 3, RetryConfig::disabled(), Some(credentials)).unwrap();
        let fetch = |url: String| client.fetch_with(Url::parse(&url).unwrap(), FetchOptions::default());

        assert_eq!(fetch(start.url("/local")).await.unwrap().content, "private");
        let redirected = fetch(start.url("/out")).await.unwrap();
        assert_eq!(redirected.content, "other");
        assert_eq!(redirected.final_url.as_str(), other.url("/page"));
        assert_eq!(fetch(other.url("/page")).await.unwrap().content, "other");
        assert_eq!(fetch(other.url("/back")).await.unwrap().content, "private");

        for leak in leaks {
            assert_eq!(leak.calls_async().await, 0);
        }
        assert_eq!(other_page.calls_async().await, 2);
        assert_eq!(private.calls_async().await, 2);
    }

    fn header_client(start: &httpmock::MockServer, timeout: f64) -> HttpClient {
        let mut headers = HeaderMap::new();
        headers.insert("x-api-key", HeaderValue::from_static("key"));
        let credentials = Credentials::new(Url::parse(&start.url("/")).unwrap(), headers, None).unwrap();
        HttpClient::new_reqwest_with_options(timeout, 3, RetryConfig::disabled(), Some(credentials)).unwrap()
    }

    #[tokio::test]
    async fn test_url_auth_survives_same_origin_redirect() {
        use httpmock::{Method::GET, MockServer};

        let start = MockServer::start_async().await;
        let other = MockServer::start_async().await;
        let leak = other
            .mock_async(|when, then| {
                when.header_exists("authorization");
                then.status(500);
            })
            .await;
        other
            .mock_async(|when, then| {
                when.method(GET).path("/page");
                then.status(200).body("other");
            })
            .await;
        start
            .mock_async(|when, then| {
                when.method(GET).path("/local");
                then.status(302).header("location", start.url("/private"));
            })
            .await;
        start
            .mock_async(|when, then| {
                when.method(GET).path("/out");
                then.status(302).header("location", other.url("/page"));
            })
            .await;
        start
            .mock_async(|when, then| {
                when.method(GET)
                    .path("/private")
                    .header("authorization", "Basic YWxpY2U6cGFzcw==");
                then.status(200).body("private");
            })
            .await;

        let client = header_client(&start, 5.0);
        let fetch = |path: &str| {
            let mut url = Url::parse(&start.url(path)).unwrap();
            url.set_username("alice").unwrap();
            url.set_password(Some("pass")).unwrap();
            client.fetch_with(url, FetchOptions::default())
        };

        assert_eq!(fetch("/local").await.unwrap().content, "private");
        assert_eq!(fetch("/out").await.unwrap().content, "other");
        assert_eq!(leak.calls_async().await, 0);
    }

    #[tokio::test]
    async fn test_referer_is_sent_on_same_origin_redirect_only() {
        use httpmock::{Method::GET, MockServer};

        let start = MockServer::start_async().await;
        let other = MockServer::start_async().await;
        let leak = other
            .mock_async(|when, then| {
                when.header_exists("referer");
                then.status(500);
            })
            .await;
        other
            .mock_async(|when, then| {
                when.method(GET).path("/page");
                then.status(200).body("other");
            })
            .await;
        start
            .mock_async(|when, then| {
                when.method(GET).path("/download");
                then.status(302).header("location", "/viewer");
            })
            .await;
        start
            .mock_async(|when, then| {
                when.method(GET).path("/out");
                then.status(302).header("location", other.url("/page"));
            })
            .await;
        start
            .mock_async(|when, then| {
                when.method(GET)
                    .path("/viewer")
                    .header("referer", start.url("/download"))
                    .header("x-api-key", "key");
                then.status(200).body("viewer");
            })
            .await;

        let client = header_client(&start, 5.0);
        let fetch = |url: String| client.fetch_with(Url::parse(&url).unwrap(), FetchOptions::default());

        assert_eq!(fetch(start.url("/download#top")).await.unwrap().content, "viewer");
        assert_eq!(fetch(start.url("/out")).await.unwrap().content, "other");
        assert_eq!(leak.calls_async().await, 0);
    }

    #[tokio::test]
    async fn test_timeout_covers_all_redirect_hops() {
        use httpmock::{Method::GET, MockServer};

        let start = MockServer::start_async().await;
        let delay = Duration::from_millis(600);
        start
            .mock_async(|when, then| {
                when.method(GET).path("/slow");
                then.status(302).header("location", "/page").delay(delay);
            })
            .await;
        start
            .mock_async(|when, then| {
                when.method(GET).path("/page");
                then.status(200).body("page").delay(delay);
            })
            .await;

        let client = header_client(&start, 1.0);
        let url = Url::parse(&start.url("/slow")).unwrap();
        let error = client.fetch_with(url, FetchOptions::default()).await.unwrap_err();

        assert_eq!(error.kind, FetchErrorKind::Network);
    }

    #[tokio::test]
    async fn test_start_url_userinfo_applies_to_its_whole_origin() {
        use httpmock::{Method::GET, MockServer};

        let start = MockServer::start_async().await;
        start
            .mock_async(|when, then| {
                when.method(GET)
                    .path("/next")
                    .header("authorization", "Basic YWxpY2U6cEBzcw==");
                then.status(200).body("next");
            })
            .await;

        let mut origin = Url::parse(&start.url("/")).unwrap();
        origin.set_username("alice").unwrap();
        origin.set_password(Some("p@ss")).unwrap();
        let credentials = Credentials::new(origin, HeaderMap::new(), None).unwrap();
        let client = HttpClient::new_reqwest_with_options(5.0, 3, RetryConfig::disabled(), Some(credentials)).unwrap();
        let url = Url::parse(&start.url("/next")).unwrap();

        assert_eq!(client.fetch(url).await.unwrap(), "next");
    }

    #[rstest::rstest]
    #[case::status(FetchOptions::default(), "/missing")]
    #[case::too_large(FetchOptions { max_bytes: Some(1), ..Default::default() }, "/big")]
    #[case::not_html(FetchOptions { html_only: true, ..Default::default() }, "/json")]
    #[tokio::test]
    async fn test_errors_omit_url_password(#[case] options: FetchOptions, #[case] path: &str) {
        use httpmock::{Method::GET, MockServer};

        let server = MockServer::start_async().await;
        server
            .mock_async(|when, then| {
                when.method(GET).path("/big");
                then.status(200).body("big");
            })
            .await;
        server
            .mock_async(|when, then| {
                when.method(GET).path("/json");
                then.status(200).header("content-type", "application/json").body("{}");
            })
            .await;
        let url = with_userinfo(&server.url(path), "alice", Some("hunter2"));

        let client = HttpClient::new_reqwest(5.0).unwrap();
        let error = client.fetch_with(url, options).await.unwrap_err();

        assert!(!error.message.contains("hunter2"), "{}", error.message);
        assert!(error.message.contains(path));
    }

    fn with_userinfo(url: &str, username: &str, password: Option<&str>) -> Url {
        let mut url = Url::parse(url).unwrap();
        url.set_username(username).unwrap();
        url.set_password(password).unwrap();
        url
    }

    #[rstest::rstest]
    #[case("https://alice:pass@example.com/a?q=1#top", "https://example.com/a?q=1#top")]
    #[case("https://alice@example.com/", "https://example.com/")]
    #[case("https://:pass@example.com/", "https://example.com/")]
    #[case("https://example.com:8443/a", "https://example.com:8443/a")]
    #[case("file:///tmp/robots.txt", "file:///tmp/robots.txt")]
    fn test_without_userinfo(#[case] url: &str, #[case] expected: &str) {
        assert_eq!(without_userinfo(&Url::parse(url).unwrap()).as_str(), expected);
    }

    #[test]
    fn test_referer_value_strips_userinfo_and_fragment() {
        let url = Url::parse("https://alice:pass@example.com/a?q=1#top").unwrap();
        assert_eq!(referer_value(&url).unwrap(), "https://example.com/a?q=1");
    }

    #[rstest::rstest]
    #[case::username_and_password(("alice", Some("pass")), None, "Basic YWxpY2U6cGFzcw==")]
    #[case::username_only(("alice", None), None, "Basic YWxpY2U6")]
    #[case::percent_encoded(("alice", Some("p@ss")), None, "Basic YWxpY2U6cEBzcw==")]
    #[case::basic_auth_wins(
        ("alice", Some("pass")),
        Some(AuthConfig::Basic { username: "bob".to_string(), password: Some("secret".to_string()) }),
        "Basic Ym9iOnNlY3JldA=="
    )]
    #[case::bearer_wins(
        ("alice", Some("pass")),
        Some(AuthConfig::Bearer { token: "token".to_string() }),
        "Bearer token"
    )]
    #[tokio::test]
    async fn test_authorization_from_start_url(
        #[case] userinfo: (&str, Option<&str>),
        #[case] auth: Option<AuthConfig>,
        #[case] expected: &str,
    ) {
        use httpmock::{Method::GET, MockServer};

        let server = MockServer::start_async().await;
        let page = server
            .mock_async(|when, then| {
                when.method(GET).path("/page").header("authorization", expected);
                then.status(200).body("ok");
            })
            .await;
        let origin = with_userinfo(&server.url("/"), userinfo.0, userinfo.1);
        let credentials = Credentials::new(origin.clone(), HeaderMap::new(), auth).unwrap();
        let client = HttpClient::new_reqwest_with_options(5.0, 3, RetryConfig::disabled(), Some(credentials)).unwrap();

        // With and without userinfo, as for the start URL and the links found on it.
        let mut start = origin;
        start.set_path("/page");
        client.fetch(start).await.unwrap();
        client.fetch(Url::parse(&server.url("/page")).unwrap()).await.unwrap();

        assert_eq!(page.calls_async().await, 2);
    }

    #[tokio::test]
    async fn test_start_url_userinfo_stays_on_origin() {
        use httpmock::MockServer;

        let start = MockServer::start_async().await;
        let other = MockServer::start_async().await;
        let leak = other
            .mock_async(|when, then| {
                when.header_exists("authorization");
                then.status(500);
            })
            .await;
        let origin = with_userinfo(&start.url("/"), "alice", Some("pass"));
        let credentials = Credentials::new(origin, HeaderMap::new(), None).unwrap();
        let client = HttpClient::new_reqwest_with_options(5.0, 3, RetryConfig::disabled(), Some(credentials)).unwrap();

        let _ = client.fetch(Url::parse(&other.url("/page")).unwrap()).await;

        assert_eq!(leak.calls_async().await, 0);
    }

    #[rstest::rstest]
    #[case(301)]
    #[case(302)]
    #[case(303)]
    #[case(307)]
    #[case(308)]
    #[tokio::test]
    async fn test_redirect_status_is_followed(#[case] status: u16) {
        use httpmock::{Method::GET, MockServer};

        let server = MockServer::start_async().await;
        server
            .mock_async(|when, then| {
                when.method(GET).path("/from");
                then.status(status).header("location", "to");
            })
            .await;
        server
            .mock_async(|when, then| {
                when.method(GET).path("/to").header("x-api-key", "key");
                then.status(200).body("to");
            })
            .await;

        let url = Url::parse(&server.url("/from")).unwrap();
        let fetched = header_client(&server, 5.0)
            .fetch_with(url, FetchOptions::default())
            .await
            .unwrap();

        assert_eq!(fetched.content, "to");
        assert_eq!(fetched.final_url.as_str(), server.url("/to"));
    }

    #[rstest::rstest]
    #[case::not_a_redirect_status(300, Some("/to"))]
    #[case::missing_location(302, None)]
    #[tokio::test]
    async fn test_redirect_is_not_followed(#[case] status: u16, #[case] location: Option<&str>) {
        use httpmock::{Method::GET, MockServer};

        let server = MockServer::start_async().await;
        server
            .mock_async(|when, then| {
                when.method(GET).path("/from");
                let then = then.status(status);
                if let Some(location) = location {
                    then.header("location", location);
                }
            })
            .await;

        let url = Url::parse(&server.url("/from")).unwrap();
        let error = header_client(&server, 5.0)
            .fetch_with(url, FetchOptions::default())
            .await
            .unwrap_err();

        assert_eq!(error.kind, FetchErrorKind::Status(status));
    }

    #[rstest::rstest]
    #[case::at_limit(MAX_REDIRECTS, true)]
    #[case::over_limit(MAX_REDIRECTS + 1, false)]
    #[tokio::test]
    async fn test_redirect_limit(#[case] hops: usize, #[case] succeeds: bool) {
        use httpmock::{Method::GET, MockServer};

        let server = MockServer::start_async().await;
        for hop in 0..hops {
            server
                .mock_async(|when, then| {
                    when.method(GET).path(format!("/{hop}"));
                    then.status(302).header("location", format!("/{}", hop + 1));
                })
                .await;
        }
        server
            .mock_async(|when, then| {
                when.method(GET).path(format!("/{hops}"));
                then.status(200).body("end");
            })
            .await;

        let url = with_userinfo(&server.url("/0"), "alice", Some("hunter2"));
        let result = header_client(&server, 5.0)
            .fetch_with(url, FetchOptions::default())
            .await;

        match result {
            Ok(fetched) => assert!(succeeds && fetched.content == "end"),
            Err(error) => {
                assert!(!succeeds, "{}", error.message);
                assert!(error.message.contains("too many redirects"));
                assert!(!error.message.contains("hunter2"));
            }
        }
    }

    #[tokio::test]
    async fn test_configured_referer_wins() {
        use httpmock::{Method::GET, MockServer};

        let server = MockServer::start_async().await;
        server
            .mock_async(|when, then| {
                when.method(GET).path("/from");
                then.status(302).header("location", "/to");
            })
            .await;
        server
            .mock_async(|when, then| {
                when.method(GET)
                    .path("/to")
                    .header("referer", "https://referer.invalid/");
                then.status(200).body("to");
            })
            .await;

        let mut headers = HeaderMap::new();
        headers.insert(REFERER, HeaderValue::from_static("https://referer.invalid/"));
        let credentials = Credentials::new(Url::parse(&server.url("/")).unwrap(), headers, None).unwrap();
        let client = HttpClient::new_reqwest_with_options(5.0, 3, RetryConfig::disabled(), Some(credentials)).unwrap();

        assert_eq!(
            client.fetch(Url::parse(&server.url("/from")).unwrap()).await.unwrap(),
            "to"
        );
    }

    #[tokio::test]
    async fn test_timeout_applies_without_redirect() {
        use httpmock::{Method::GET, MockServer};

        let server = MockServer::start_async().await;
        server
            .mock_async(|when, then| {
                when.method(GET).path("/slow");
                then.status(200).delay(Duration::from_millis(1500));
            })
            .await;

        let url = with_userinfo(&server.url("/slow"), "alice", Some("hunter2"));
        let error = header_client(&server, 1.0)
            .fetch_with(url, FetchOptions::default())
            .await
            .unwrap_err();

        assert_eq!(error.kind, FetchErrorKind::Network);
        assert!(!error.message.contains("hunter2"), "{}", error.message);
    }

    #[test]
    fn test_retry_config_disabled() {
        let retry_config = RetryConfig::disabled();
        assert_eq!(retry_config.max_retries, 0);
    }

    #[tokio::test]
    async fn test_fetch_retries_on_server_error_then_succeeds() {
        use httpmock::MockServer;

        let server = MockServer::start_async().await;
        let mock = server
            .mock_async(|when, then| {
                when.method(httpmock::Method::GET).path("/flaky");
                then.status(503);
            })
            .await;

        let retry_config = RetryConfig {
            max_retries: 2,
            initial_backoff: Duration::from_millis(1),
            max_backoff: Duration::from_millis(5),
            backoff_multiplier: 2.0,
        };
        let client = HttpClient::new_reqwest_with_options(5.0, 3, retry_config, None).unwrap();
        let url = Url::parse(&format!("http://{}/flaky", server.address())).unwrap();

        let result = client.fetch(url).await;
        assert!(result.is_err());
        assert_eq!(mock.calls_async().await, 3);
    }

    #[tokio::test]
    async fn test_fetch_does_not_retry_on_client_error() {
        use httpmock::MockServer;

        let server = MockServer::start_async().await;
        let mock = server
            .mock_async(|when, then| {
                when.method(httpmock::Method::GET).path("/missing");
                then.status(404);
            })
            .await;

        let retry_config = RetryConfig {
            max_retries: 3,
            initial_backoff: Duration::from_millis(1),
            max_backoff: Duration::from_millis(5),
            backoff_multiplier: 2.0,
        };
        let client = HttpClient::new_reqwest_with_options(5.0, 3, retry_config, None).unwrap();
        let url = Url::parse(&format!("http://{}/missing", server.address())).unwrap();

        let result = client.fetch(url).await;
        assert!(result.is_err());
        assert_eq!(mock.calls_async().await, 1);
    }
}
