//! Runs the `mq-crawl` binary against local mock servers only.

use std::process::{Command, Output};

use httpmock::{Method::GET, Mock, MockServer};

/// `alice:hunter2`
const AUTHORIZATION: &str = "Basic YWxpY2U6aHVudGVyMg==";

fn crawl(url: &str, args: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_mq-crawl"));
    for name in ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY"] {
        command.env_remove(name).env_remove(name.to_lowercase());
    }
    command
        .env("NO_PROXY", "*")
        .args(["--crawl-delay", "0", "--max-retries", "0", "-vv"])
        .args(args)
        .arg(url)
        .output()
        .unwrap()
}

fn with_userinfo(server: &MockServer) -> String {
    format!("http://alice:hunter2@{}/", server.address())
}

fn page<'a>(server: &'a MockServer, path: &str, authorization: &str, body: String) -> Mock<'a> {
    server.mock(|when, then| {
        when.method(GET).path(path).header("authorization", authorization);
        then.status(200).header("content-type", "text/html").body(body);
    })
}

fn assert_succeeded_without_password(output: &Output) {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(!stdout.contains("hunter2"), "{stdout}");
    assert!(!stderr.contains("hunter2"), "{stderr}");
}

#[test]
fn test_url_userinfo_authenticates_every_page() {
    let server = MockServer::start();
    let robots = server.mock(|when, then| {
        when.method(GET)
            .path("/robots.txt")
            .header("authorization", AUTHORIZATION);
        then.status(200).body("User-agent: *\nAllow: /\n");
    });
    let index = page(
        &server,
        "/",
        AUTHORIZATION,
        format!(
            r#"<a href="/relative">a</a><a href="{}">b</a>"#,
            server.url("/absolute")
        ),
    );
    let relative = page(&server, "/relative", AUTHORIZATION, "<p>relative</p>".to_string());
    let absolute = page(&server, "/absolute", AUTHORIZATION, "<p>absolute</p>".to_string());

    let output = crawl(&with_userinfo(&server), &[]);

    assert_succeeded_without_password(&output);
    robots.assert();
    index.assert();
    relative.assert();
    absolute.assert();
}

#[test]
fn test_map_output_omits_password() {
    let server = MockServer::start();
    page(&server, "/", AUTHORIZATION, r#"<a href="next">n</a>"#.to_string());
    page(&server, "/next", AUTHORIZATION, "<p>next</p>".to_string());

    let output = crawl(&with_userinfo(&server), &["--map"]);

    assert_succeeded_without_password(&output);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains(&server.url("/next")), "{stdout}");
}

#[test]
fn test_basic_auth_flag_overrides_url_userinfo() {
    let server = MockServer::start();
    // `bob:secret`
    let index = page(&server, "/", "Basic Ym9iOnNlY3JldA==", "<p>ok</p>".to_string());

    let output = crawl(&with_userinfo(&server), &["--basic-auth", "bob:secret"]);

    assert_succeeded_without_password(&output);
    index.assert();
}

#[test]
fn test_sitemap_userinfo_overrides_start_url_userinfo() {
    let server = MockServer::start();
    // `bob:secret`
    let sitemap = page(
        &server,
        "/sitemap.xml",
        "Basic Ym9iOnNlY3JldA==",
        format!("<urlset><url><loc>{}</loc></url></urlset>", server.url("/docs")),
    );
    let index = page(&server, "/", AUTHORIZATION, "<p>ok</p>".to_string());
    let docs = page(&server, "/docs", AUTHORIZATION, "<p>docs</p>".to_string());
    let sitemap_url = format!("http://bob:secret@{}/sitemap.xml", server.address());

    let output = crawl(&with_userinfo(&server), &["--sitemap", &sitemap_url]);

    assert_succeeded_without_password(&output);
    sitemap.assert();
    index.assert();
    docs.assert();
}

#[test]
fn test_url_userinfo_is_not_sent_to_other_origins() {
    let server = MockServer::start();
    let other = MockServer::start();
    let leak = other.mock(|when, then| {
        when.header_exists("authorization");
        then.status(500);
    });
    let other_page = other.mock(|when, then| {
        when.method(GET).path("/page");
        then.status(200)
            .header("content-type", "text/html")
            .body("<p>other</p>");
    });
    page(
        &server,
        "/",
        AUTHORIZATION,
        format!(r#"<a href="{}">o</a>"#, other.url("/page")),
    );

    let output = crawl(&with_userinfo(&server), &["--allowed-domains", "127.0.0.1"]);

    assert_succeeded_without_password(&output);
    other_page.assert();
    leak.assert_calls(0);
}

#[test]
fn test_failure_output_omits_password() {
    let server = MockServer::start();

    let output = crawl(&with_userinfo(&server), &[]);

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(stderr.contains("404"), "{stderr}");
    assert!(!stderr.contains("hunter2"), "{stderr}");
}

#[test]
fn test_checkpoint_omits_password() {
    let server = MockServer::start();
    page(&server, "/", AUTHORIZATION, "<p>ok</p>".to_string());
    let dir = tempfile::tempdir().unwrap();
    let checkpoint = dir.path().join("checkpoint.json");

    let output = crawl(
        &with_userinfo(&server),
        &[
            "--checkpoint-path",
            checkpoint.to_str().unwrap(),
            "--checkpoint-interval-pages",
            "1",
        ],
    );

    assert_succeeded_without_password(&output);
    let saved = std::fs::read_to_string(&checkpoint).unwrap();
    assert!(saved.contains(&server.url("/")), "{saved}");
    assert!(!saved.contains("hunter2"), "{saved}");
}
