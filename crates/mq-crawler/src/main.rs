//! Command-line web crawler that converts pages to Markdown.

use clap::Parser;
use fantoccini::wd::TimeoutConfiguration;
use miette::miette;
use mq_crawler::crawler::{Crawler, CrawlerOptions};
use mq_crawler::http_client::without_userinfo;
use std::process::ExitCode;
use tracing::level_filters::LevelFilter;
use url::Url;

#[derive(Clone, Debug, Default, clap::ValueEnum)]
enum OutputFormat {
    #[default]
    Text,
    Json,
}

impl std::fmt::Display for OutputFormat {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            OutputFormat::Text => write!(f, "text"),
            OutputFormat::Json => write!(f, "json"),
        }
    }
}

/// A simple web crawler that fetches HTML, converts it to Markdown,
/// and optionally processes it with an mq_lang script.
#[derive(Parser, Debug)]
#[clap(author, version, about, long_about = None)]
struct CliArgs {
    /// Delay (in seconds) between crawl requests to avoid overloading servers.
    #[clap(short = 'd', long, default_value_t = 1.0)]
    crawl_delay: f64,
    /// Number of concurrent workers for parallel processing.
    #[clap(short = 'c', long, default_value_t = 1)]
    concurrency: usize,
    /// Maximum crawl depth. 0 means only the specified URL, 1 means specified URL and its direct links, etc.
    /// If not specified, crawling depth is unlimited.
    #[clap(long)]
    depth: Option<usize>,
    /// Maximum total number of pages to visit (queued, in-flight, or crawled) before stopping.
    /// If not specified, crawling continues until the frontier is exhausted or --depth is reached.
    #[clap(long)]
    max_pages: Option<usize>,
    /// Maximum size (in bytes) of a page body. Larger pages are reported as failed. 0 means unlimited.
    #[clap(long, default_value_t = 10 * 1024 * 1024, value_name = "BYTES")]
    max_response_bytes: usize,
    /// Request URLs even when they have a known non-HTML extension (.pdf, .png, ...).
    #[clap(long)]
    no_skip_extensions: bool,
    /// Path to write periodic crawl checkpoints to (JSON). Enables resuming an
    /// interrupted crawl later with --resume-from. A checkpoint is written every
    /// --checkpoint-interval-pages pages, and once more when the crawl stops.
    #[clap(long, value_name = "PATH")]
    checkpoint_path: Option<String>,
    /// Number of successfully crawled pages between checkpoint saves.
    /// Only used when --checkpoint-path is set.
    #[clap(long, default_value_t = 20, requires = "checkpoint_path")]
    checkpoint_interval_pages: usize,
    /// Resume a previous crawl from a checkpoint file written via --checkpoint-path.
    /// The visited set and pending frontier are restored; the URL argument is only
    /// used to determine crawl configuration such as the allowed domain.
    #[clap(long, value_name = "PATH")]
    resume_from: Option<String>,
    /// Timeout (in seconds) for implicit waits (element finding).
    #[clap(long, default_value_t = 5.0)]
    implicit_timeout: f64,
    /// Optional mq_lang query to process the crawled Markdown content.
    #[clap(short = 'q', long)]
    mq_query: Option<String>,
    /// Timeout (in seconds) for running the mq query on a single page. 0 means unlimited.
    #[clap(long, default_value_t = 10.0, value_name = "SECONDS")]
    query_timeout: f64,
    /// Timeout (in seconds) for loading a single page.
    #[clap(long, default_value_t = 30.0)]
    page_load_timeout: f64,
    /// Optional path to an output DIRECTORY where markdown files will be saved.
    /// If not provided, output is printed to stdout.
    #[clap(short, long)]
    output: Option<String>,
    /// Optional path to a custom robots.txt file. If not provided, robots.txt will be fetched from the site.
    #[clap(long)]
    robots_path: Option<String>,
    /// Timeout (in seconds) for executing scripts on the page.
    #[clap(long, default_value_t = 10.0)]
    script_timeout: f64,
    /// The initial URL to start crawling from.
    #[clap(required = true)]
    url: Url,
    /// Optional WebDriver URL for browser-based crawling (e.g., http://localhost:4444).
    /// When specified, uses a headless browser to render JavaScript before extracting content.
    #[clap(short = 'U', long, value_name = "WEBDRIVER_URL")]
    webdriver_url: Option<Url>,
    /// Use a built-in headless Chrome to render JavaScript without an external WebDriver server.
    /// Requires Chrome or Chromium to be installed on the system.
    /// Cannot be used together with --webdriver-url.
    #[clap(long, conflicts_with = "webdriver_url")]
    headless: bool,
    /// Path to the Chrome/Chromium executable for headless crawling.
    /// If not specified, Chrome is auto-detected from standard installation paths.
    /// Only used when --headless is set.
    #[clap(long, value_name = "PATH", requires = "headless")]
    chrome_path: Option<std::path::PathBuf>,
    /// Wait time (in seconds) after page load in headless mode.
    /// When --headless-network-idle or --headless-wait-for-selector is used,
    /// this value also acts as the maximum timeout for those strategies (default 30 s).
    /// Only used when --headless is set.
    #[clap(long, default_value_t = 0.0, requires = "headless")]
    headless_wait: f64,
    /// Wait for the browser's networkIdle CDP lifecycle event after page load.
    /// Effective for SPAs that issue XHR/fetch requests after the load event.
    /// The wait is bounded by --headless-wait (or 30 s if not set).
    /// Only used when --headless is set.
    #[clap(long, default_value_t = false, requires = "headless")]
    headless_network_idle: bool,
    /// Wait until the given CSS selector is present in the DOM after page load.
    /// Useful when the page's content is injected by JavaScript.
    /// Example: --headless-wait-for-selector "main"
    /// The wait is bounded by --headless-wait (or 30 s if not set).
    /// Only used when --headless is set.
    #[clap(long, value_name = "SELECTOR", requires = "headless")]
    headless_wait_for_selector: Option<String>,
    /// Comma-separated list of domains to crawl in addition to the start URL's domain.
    /// If not specified, only the start URL's domain is crawled.
    /// If specified, the start URL's domain is always included automatically.
    /// Example: --allowed-domains example.com,docs.example.com
    #[clap(long, value_delimiter = ',', value_name = "DOMAIN")]
    allowed_domains: Option<Vec<String>>,
    /// Glob matched against each URL's path and query (e.g. "/docs/*"). Only matching links are
    /// crawled; the start URL is always crawled. Repeatable.
    #[clap(long, value_name = "GLOB")]
    include: Vec<String>,
    /// Glob for URLs to skip, matched like --include. Takes precedence over --include. Repeatable.
    #[clap(long, value_name = "GLOB")]
    exclude: Vec<String>,
    /// Output format for results and statistics [default: text]. An explicit format prints
    /// statistics without -v; --quiet still suppresses them.
    #[clap(short = 'f', long)]
    format: Option<OutputFormat>,
    /// Only list the URLs reached, one per line, without converting pages or running a query.
    /// With --output, URLs are written to urls.txt in that directory.
    #[clap(long, conflicts_with = "mq_query")]
    map: bool,
    /// Optional URL of a sitemap.xml (or sitemap index) to enumerate additional seed URLs from.
    /// Discovered URLs are added to the crawl frontier alongside the start URL and are still
    /// subject to robots.txt, domain filtering, and depth limits.
    #[clap(long, value_name = "SITEMAP_URL")]
    sitemap: Option<Url>,
    /// Max retry attempts on network error, 429, or 5xx.
    #[clap(long, default_value_t = 3)]
    max_retries: u32,
    /// Delay (seconds) before the first retry.
    #[clap(long, default_value_t = 0.5)]
    retry_initial_backoff: f64,
    /// Max delay (seconds) between retries.
    #[clap(long, default_value_t = 10.0)]
    retry_max_backoff: f64,
    /// Retry delay multiplier per failed attempt.
    #[clap(long, default_value_t = 2.0)]
    retry_backoff_multiplier: f64,
    /// Custom header ("Key: Value"), repeatable. Sent to the start URL's origin only. Non-browser crawling only.
    #[clap(long = "header", value_name = "KEY: VALUE")]
    headers: Vec<String>,
    /// Cookie ("name=value"), repeatable, combined into one Cookie header. Sent to the start URL's origin only. Non-browser crawling only.
    #[clap(long, value_name = "NAME=VALUE")]
    cookie: Vec<String>,
    /// HTTP Basic auth ("username:password"). Sent to the start URL's origin only. Non-browser crawling only.
    #[clap(long, value_name = "USER:PASS", conflicts_with = "bearer_token")]
    basic_auth: Option<String>,
    /// Bearer token for "Authorization: Bearer <token>". Sent to the start URL's origin only. Non-browser crawling only.
    #[clap(long, value_name = "TOKEN", conflicts_with = "basic_auth")]
    bearer_token: Option<String>,
    /// Log more on stderr: -v adds info messages and crawl statistics, -vv adds debug messages.
    #[clap(short = 'v', long, action = clap::ArgAction::Count, conflicts_with = "quiet")]
    verbose: u8,
    /// Suppress log messages on stderr. A fatal error is still reported.
    #[clap(short = 'Q', long)]
    quiet: bool,
    #[clap(flatten)]
    pub conversion: ConversionArgs,
}

/// Parses a "Key: Value" header string.
fn parse_header(raw: &str) -> Result<(reqwest::header::HeaderName, reqwest::header::HeaderValue), String> {
    let (name, value) = raw
        .split_once(':')
        .ok_or_else(|| format!("Invalid header '{}': expected 'Key: Value'", raw))?;
    let name = reqwest::header::HeaderName::from_bytes(name.trim().as_bytes())
        .map_err(|e| format!("Invalid header name in '{}': {}", raw, e))?;
    let value = reqwest::header::HeaderValue::from_str(value.trim())
        .map_err(|e| format!("Invalid header value in '{}': {}", raw, e))?;
    Ok((name, value))
}

/// Builds the default headers (custom headers plus a combined Cookie header).
fn build_header_map(headers: &[String], cookies: &[String]) -> Result<reqwest::header::HeaderMap, String> {
    let mut header_map = reqwest::header::HeaderMap::new();

    for raw in headers {
        let (name, value) = parse_header(raw)?;
        header_map.insert(name, value);
    }

    if !cookies.is_empty() {
        let cookie_value = cookies.join("; ");
        let value = reqwest::header::HeaderValue::from_str(&cookie_value)
            .map_err(|e| format!("Invalid cookie value '{}': {}", cookie_value, e))?;
        header_map.insert(reqwest::header::COOKIE, value);
    }

    Ok(header_map)
}

/// Options for Markdown conversion.
#[derive(Debug, Clone, clap::Args)]
pub struct ConversionArgs {
    /// Extract <script> tags as code blocks in Markdown
    #[clap(
        long,
        help = "Extract <script> tags as code blocks in Markdown",
        default_value_t = false
    )]
    pub extract_scripts_as_code_blocks: bool,
    /// Generate YAML front matter from page metadata
    #[clap(
        long,
        help = "Generate YAML front matter from page metadata",
        default_value_t = false
    )]
    pub generate_front_matter: bool,
    /// Use the HTML <title> as the first H1 in Markdown
    #[clap(
        long,
        help = "Use the HTML <title> as the first H1 in Markdown",
        default_value_t = false
    )]
    pub use_title_as_h1: bool,
}

#[tokio::main]
async fn main() -> ExitCode {
    let args = CliArgs::parse();
    let level = match (args.quiet, args.verbose) {
        (true, _) => LevelFilter::OFF,
        (_, 0) => LevelFilter::ERROR,
        (_, 1) => LevelFilter::INFO,
        _ => LevelFilter::DEBUG,
    };
    tracing_subscriber::fmt()
        .with_max_level(level)
        .with_writer(std::io::stderr)
        .init();

    match run(args).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{:?}", e);
            ExitCode::FAILURE
        }
    }
}

async fn run(mut args: CliArgs) -> miette::Result<()> {
    tracing::info!("Initializing crawler for URL: {}", without_userinfo(&args.url));

    let query_timeout = std::time::Duration::try_from_secs_f64(args.query_timeout)
        .map_err(|e| miette!("Invalid value for --query-timeout ({}): {}", args.query_timeout, e))?;

    // Build the effective allowed domains list.
    // When --allowed-domains is provided, always include the start URL's domain as well.
    let effective_allowed = args.allowed_domains.map(|v| {
        let mut v: Vec<String> = v.into_iter().map(|d| d.trim().to_lowercase()).collect();
        if let Some(start_domain) = args.url.host_str() {
            let start_domain = start_domain.to_lowercase();
            if !v.contains(&start_domain) {
                v.push(start_domain);
            }
        }
        v
    });

    let retry_config = mq_crawler::http_client::RetryConfig {
        max_retries: args.max_retries,
        initial_backoff: std::time::Duration::from_secs_f64(args.retry_initial_backoff.max(0.0)),
        max_backoff: std::time::Duration::from_secs_f64(args.retry_max_backoff.max(0.0)),
        backoff_multiplier: args.retry_backoff_multiplier,
    };

    let header_map = build_header_map(&args.headers, &args.cookie).map_err(|e| miette!(e))?;

    let auth = if let Some(ref basic) = args.basic_auth {
        let (username, password) = basic.split_once(':').unwrap_or((basic.as_str(), ""));
        Some(mq_crawler::http_client::AuthConfig::Basic {
            username: username.to_string(),
            password: if password.is_empty() {
                None
            } else {
                Some(password.to_string())
            },
        })
    } else {
        args.bearer_token
            .clone()
            .map(|token| mq_crawler::http_client::AuthConfig::Bearer { token })
    };

    let has_credentials = !header_map.is_empty() || auth.is_some();
    if (args.webdriver_url.is_some() || args.headless) && has_credentials {
        tracing::warn!(
            "--header, --cookie, --basic-auth, and --bearer-token only apply to non-browser crawling and will be ignored."
        );
    }

    // Scoped to the start URL's origin, whatever --allowed-domains permits.
    let credentials =
        mq_crawler::http_client::Credentials::new(args.url.clone(), header_map, auth).map_err(|e| miette!(e))?;
    // `credentials` now holds any userinfo, so keep it out of logs and output.
    // Browsers authenticate from the URL itself.
    if args.webdriver_url.is_none() && !args.headless {
        args.url = without_userinfo(&args.url);
    }

    let client = if let Some(url) = args.webdriver_url {
        mq_crawler::http_client::HttpClient::Fantoccini(
            {
                let fantoccini_client = fantoccini::ClientBuilder::rustls()
                    .map_err(|e| miette!("Failed to create rustls client builder: {}", e))?
                    .connect(url.as_ref())
                    .await
                    .map_err(|e| miette!("Failed to connect to WebDriver at {}: {}", without_userinfo(&url), e))?;

                fantoccini_client
                    .update_timeouts(TimeoutConfiguration::new(
                        Some(std::time::Duration::from_secs_f64(args.script_timeout)),
                        Some(std::time::Duration::from_secs_f64(args.page_load_timeout)),
                        Some(std::time::Duration::from_secs_f64(args.implicit_timeout)),
                    ))
                    .await
                    .map_err(|e| miette!("Failed to set timeouts on Fantoccini client: {}", e))?;

                fantoccini_client
            },
            retry_config.clone(),
        )
    } else if args.headless {
        let headless_wait_secs = if !args.headless_wait.is_finite() || args.headless_wait < 0.0 {
            tracing::warn!(
                "Invalid value for --headless-wait ({}). Falling back to 0 seconds.",
                args.headless_wait
            );
            0.0
        } else {
            args.headless_wait
        };

        // strategy_timeout: use --headless-wait if > 0, otherwise 30 s.
        let strategy_timeout = if headless_wait_secs > 0.0 {
            std::time::Duration::from_secs_f64(headless_wait_secs)
        } else {
            std::time::Duration::from_secs(30)
        };
        // fixed_delay: only apply when no other strategy is active.
        let fixed_delay = if args.headless_network_idle || args.headless_wait_for_selector.is_some() {
            std::time::Duration::ZERO
        } else {
            std::time::Duration::from_secs_f64(headless_wait_secs)
        };

        let wait_config = mq_crawler::http_client::ChromiumWaitConfig {
            fixed_delay,
            wait_for_selector: args.headless_wait_for_selector.clone(),
            network_idle: args.headless_network_idle,
            strategy_timeout,
        };

        mq_crawler::http_client::HttpClient::new_chromium(args.chrome_path, wait_config, retry_config.clone())
            .await
            .map_err(|e| {
                miette!(
                    "Failed to launch headless Chrome. Ensure Chrome or Chromium is installed: {}",
                    e
                )
            })?
    } else {
        let max_idle_per_host = if effective_allowed.is_some() {
            args.concurrency.max(5)
        } else {
            3
        };
        mq_crawler::http_client::HttpClient::new_reqwest_with_options(
            args.page_load_timeout,
            max_idle_per_host,
            retry_config,
            Some(credentials),
        )
        .map_err(|e| miette!(e))?
    };

    let format_requested = args.format.is_some();
    let format = match args.format.unwrap_or_default() {
        OutputFormat::Text => mq_crawler::crawler::OutputFormat::Text,
        OutputFormat::Json => mq_crawler::crawler::OutputFormat::Json,
    };

    let sitemap_seed_urls = if let Some(ref sitemap_url) = args.sitemap {
        let shown = without_userinfo(sitemap_url);
        tracing::info!("Fetching seed URLs from sitemap: {}", shown);
        match mq_crawler::sitemap::fetch_sitemap_urls(&client, sitemap_url).await {
            Ok(urls) => {
                tracing::info!("Discovered {} seed URL(s) from sitemap.", urls.len());
                urls
            }
            Err(e) => return Err(miette!("Failed to fetch sitemap {}: {}", shown, e)),
        }
    } else {
        Vec::new()
    };

    let resume_checkpoint = args
        .resume_from
        .as_deref()
        .map(mq_crawler::crawler::CrawlCheckpoint::load)
        .transpose()
        .map_err(|e| miette!(e))?;

    let mut crawler = Crawler::new(
        client,
        args.url.clone(),
        CrawlerOptions {
            crawl_delay_secs: args.crawl_delay,
            custom_robots_path: args.robots_path.clone(),
            mq_query: args.mq_query.clone(),
            query_timeout: Some(query_timeout).filter(|timeout| !timeout.is_zero()),
            output_path: args.output,
            concurrency: args.concurrency,
            format,
            conversion_options: mq_markdown::ConversionOptions {
                extract_scripts_as_code_blocks: args.conversion.extract_scripts_as_code_blocks,
                generate_front_matter: args.conversion.generate_front_matter,
                use_title_as_h1: args.conversion.use_title_as_h1,
                base_url: None,
            },
            depth_limit: args.depth,
            allowed_domains: effective_allowed,
            include: args.include,
            exclude: args.exclude,
            map: args.map,
            additional_seed_urls: sitemap_seed_urls,
            max_pages: args.max_pages,
            max_response_bytes: Some(args.max_response_bytes).filter(|&bytes| bytes > 0),
            skip_extensions: !args.no_skip_extensions,
            checkpoint_path: args.checkpoint_path,
            checkpoint_interval_pages: args.checkpoint_interval_pages,
            resume_checkpoint,
            suppress_stats: args.quiet || (args.verbose == 0 && !format_requested),
        },
    )
    .await
    .map_err(|e| miette!("Failed to initialize crawler: {}", e))?;

    crawler.run().await.map_err(|e| miette!("Crawler run failed: {}", e))?;

    // Skipped pages (robots.txt, non-HTML) are deliberate; only failed fetches fail the crawl.
    let pages_failed = crawler.stats().await.pages_failed;
    if pages_failed > 0 {
        let first = crawler.first_failure().await.unwrap_or_default();
        return Err(miette!(
            "Crawl finished with {} failed page(s). First failure: {}",
            pages_failed,
            first
        ));
    }

    tracing::info!("Crawling complete.");
    Ok(())
}
