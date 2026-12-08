use std::io;

use reqwest::dns::{Addrs, Resolving};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};

use super::destination::{
    PublicDns, Route, check_redirect, http_config, is_non_public, is_public_origin,
    public_addresses, send_with_lookup,
};
use super::*;

fn example_url() -> Url {
    Url::parse("https://example.test/docs/index.html").unwrap()
}

fn budget() -> ConversionBudget {
    ConversionBudget {
        deadline: WallClock::now() + CONVERSION_TIMEOUT,
        cancelled: CancellationToken::new(),
    }
}

fn unhurried() -> ConversionBudget {
    ConversionBudget {
        deadline: WallClock::now() + Duration::from_secs(3600),
        cancelled: CancellationToken::new(),
    }
}

fn convert(
    content_type: &str,
    format: ContentFormat,
    body: &[u8],
    url: &Url,
) -> Result<Page, WebFetchError> {
    convert_with_budget(content_type, format, body, url, &budget())
}

fn convert_html(body: &[u8], content_type: &str, url: &Url) -> Result<Page, WebFetchError> {
    convert(content_type, ContentFormat::Html, body, url)
}

fn html(input: &[u8]) -> Page {
    convert_html(input, "text/html", &example_url()).unwrap()
}

#[test]
fn renders_markdown_with_absolute_links_and_text_in_place_of_images() {
    let page = html(
        br##"<html><head><title> A &amp; B </title></head><body>
        <h1>Heading</h1><p><a href="../next"><b>Next</b></a>
        <a href="#part">Here</a><img src="picture.png" alt="Picture &amp; chart"></p>
        <script>script marker</script><style>style marker</style>
        <noscript>noscript marker</noscript><template>template marker</template>
        <svg><text>svg marker</text></svg><iframe>iframe marker</iframe>
        <pre><code class="language-rust">fn example() {}</code></pre>
        </body></html>"##,
    );
    assert_eq!(page.title.as_deref(), Some("A & B"));
    assert!(page.content.contains("# Heading"), "{}", page.content);
    assert!(
        page.content
            .contains("[**Next**](https://example.test/next)"),
        "{}",
        page.content
    );
    assert!(
        page.content
            .contains("[Here](https://example.test/docs/index.html#part)")
    );
    assert!(
        page.content.contains(r"Picture \& chart"),
        "{}",
        page.content
    );
    assert!(
        page.content.contains("```rust\nfn example() {}\n```"),
        "{}",
        page.content
    );
    for removed in ["marker", "picture.png", "![", "<img"] {
        assert!(!page.content.contains(removed), "{}", page.content);
    }
}

#[test]
fn prefers_main_then_a_single_article_then_body() {
    let input = b"<body><header>site header</header><p>surrounding text</p>
        <main><header>section header</header><nav>links</nav><p>main text</p>
        <aside>sidebar</aside><footer>end</footer></main><article>second</article></body>";
    assert_eq!(html(input).content, "main text");
    for input in [
        "<article>second</article><main>first</main>",
        "<article>second</article><div role=main>first</div>",
        "<p>second</p><article>first</article>",
        "<div role='main'>first</div><article>second</article>",
        "<nav><article>menu</article></nav><aside role='main'>sidebar</aside><main>first</main>",
        "<header>second</header><nav>second</nav><p>first</p><aside>second</aside><footer>second</footer>",
    ] {
        assert_eq!(html(input.as_bytes()).content, "first");
    }
    let multiple = b"<p>overview</p><article>one</article><article>two</article>";
    assert_eq!(html(multiple).content, "overview\n\none\n\ntwo");
}

#[test]
fn decodes_http_charset_meta_charset_and_utf8_fallback() {
    let encoded = b"<meta charset='windows-1252'><p>caf\xe9 \x80</p>";
    assert_eq!(html(encoded).content, "café €");
    let pragma =
        b"<meta http-equiv='Content-Type' content='text/html; charset=windows-1252'><p>caf\xe9</p>";
    assert_eq!(html(pragma).content, "café");
    let header = convert_html(
        b"<meta charset='utf-8'><p>caf\xe9</p>",
        "text/html; CHARSET = \"iso-8859-1\"",
        &example_url(),
    )
    .unwrap();
    assert_eq!(header.content, "café");
    assert_eq!(html(b"<p>caf\xe9</p>").content, "caf�");
    let japanese = convert_html(
        b"<p>\x93\xfa\x96\x7b</p>",
        "text/html; charset=shift_jis",
        &example_url(),
    )
    .unwrap();
    assert_eq!(japanese.content, "日本");
}

#[test]
fn preserves_text_types_and_rejects_missing_or_unsupported_types() {
    let url = example_url();
    let text = b"  <b>raw</b>\r\n\n";
    for content_type in [
        "text/plain",
        "text/markdown",
        "application/json",
        "application/xml",
        "application/problem+json",
        "image/svg+xml",
        "TEXT/CSV; charset=utf-8",
    ] {
        let format = ContentFormat::parse(content_type).unwrap();
        let page = convert(content_type, format, text, &url).unwrap();
        assert!(page.title.is_none());
        assert_eq!(page.content.as_bytes(), text);
    }
    let xhtml = "application/xhtml+xml; charset=utf-8";
    let page = convert(
        xhtml,
        ContentFormat::parse(xhtml).unwrap(),
        b"<h1>XHTML</h1>",
        &url,
    )
    .unwrap();
    assert_eq!(page.content, "# XHTML");
    for content_type in ["image/png", "application/octet-stream", ""] {
        assert!(matches!(
            ContentFormat::parse(content_type),
            Err(WebFetchError::UnsupportedContentType(_))
        ));
    }
}

#[test]
fn limits_windows_on_line_boundaries_and_uses_body_byte_offsets() {
    let url = example_url();
    let header = format!("URL: {url}\nTitle: Window\n\n");
    let page = Page {
        script_bytes: 0,
        visible_bytes: 0,
        title: Some("Window".to_owned()),
        content: format!("{}last", "é\n".repeat(2000)),
    };
    let first = render(&url, &page, 1);
    assert!(first.starts_with(&format!("{header}{}", "é\n".repeat(1999))));
    assert!(first.ends_with("[Showing bytes 0..5999 of 6004. Use offset=6000 to continue.]"));
    assert_eq!(render(&url, &page, 6001), format!("{header}last"));
    assert_eq!(render(&url, &page, 6004), header);

    let line = "a".repeat(50 * 1024 - 2);
    let page = Page {
        script_bytes: 0,
        visible_bytes: 0,
        title: None,
        content: format!("{line}\nnext"),
    };
    let first = render(&url, &page, 0);
    assert!(first.contains(&format!("\n\n{line}\n\n[")));
    assert!(first.ends_with("Use offset=51199 to continue.]"));
    assert_eq!(render(&url, &page, 51199), format!("URL: {url}\n\nnext"));

    let page = Page {
        script_bytes: 0,
        visible_bytes: 0,
        title: None,
        content: format!("{line}界next"),
    };
    let first = render(&url, &page, 0);
    assert!(first.starts_with(&format!("URL: {url}\n\n{line}")));
    assert!(first.ends_with("Use offset=51198 to continue.]"));
    assert_eq!(render(&url, &page, 51198), format!("URL: {url}\n\n界next"));

    let full_window = Page {
        content: format!("{}\n", "x".repeat(50 * 1024)),
        ..page
    };
    assert!(!render(&url, &full_window, 0).contains("Use offset="));
}

#[test]
fn distinguishes_invalid_urls() {
    for input in [
        "/relative",
        "http://",
        "file:///tmp/file",
        "ftp://example.test",
    ] {
        assert!(matches!(request_url(input), Err(WebFetchError::InvalidUrl)));
    }
    assert!(request_url("https://example.test").is_ok());
}

#[test]
fn rejects_urls_with_userinfo() {
    for input in [
        "http://user@example.test/",
        "http://:test-password@example.test/",
        "https://user:test-password@example.test/",
    ] {
        assert!(matches!(request_url(input), Err(WebFetchError::InvalidUrl)));
    }
}

#[test]
fn classifies_public_and_non_public_addresses() {
    for ip in [
        "0.255.255.255",
        "10.0.0.1",
        "100.64.0.0",
        "100.127.255.255",
        "127.0.0.1",
        "169.254.0.1",
        "172.16.0.0",
        "172.31.255.255",
        "192.0.0.255",
        "192.0.2.1",
        "192.88.99.0",
        "192.88.99.255",
        "192.168.0.1",
        "198.18.0.0",
        "198.19.255.255",
        "198.51.100.1",
        "203.0.113.1",
        "224.0.0.0",
        "239.255.255.255",
        "240.0.0.0",
        "255.255.255.255",
        "::",
        "::1",
        "fc00::",
        "fdff::1",
        "fe80::",
        "febf::1",
        "ff02::1",
        "2001:db8::1",
        "::ffff:10.0.0.1",
        "::127.0.0.1",
        "64:ff9b::169.254.1.1",
        "64:ff9b:1::",
        "64:ff9b:1:ffff:ffff:ffff:ffff:ffff",
        "2001:2::",
        "2001:2:0:ffff:ffff:ffff:ffff:ffff",
        "3fff::",
        "3fff:fff:ffff:ffff:ffff:ffff:ffff:ffff",
        "2002::",
        "2002:ffff:ffff:ffff:ffff:ffff:ffff:ffff",
        "2002:7f00:1::",
    ] {
        assert!(is_non_public(ip.parse().unwrap()), "{ip}");
    }
    for ip in [
        "1.0.0.0",
        "100.63.255.255",
        "100.128.0.0",
        "169.253.255.255",
        "172.15.255.255",
        "172.32.0.0",
        "192.0.1.1",
        "192.0.3.1",
        "192.88.98.255",
        "192.88.100.0",
        "198.17.255.255",
        "198.20.0.0",
        "223.255.255.255",
        "2001:db9::1",
        "2606:4700::1111",
        "::ffff:8.8.8.8",
        "::8.8.8.8",
        "64:ff9b::8.8.8.8",
        "64:ff9b:2::",
        "2001:1:ffff:ffff:ffff:ffff:ffff:ffff",
        "2001:2:1::",
        "3ffe:ffff:ffff:ffff:ffff:ffff:ffff:ffff",
        "3fff:1000::",
        "2002:808:808::",
    ] {
        assert!(!is_non_public(ip.parse().unwrap()), "{ip}");
    }
}

#[tokio::test]
async fn redirect_checks_use_the_initial_origin() {
    let origin = request_url("http://8.8.8.8/").unwrap();
    let public_origin = is_public_origin(&origin, false, fixture_lookup)
        .await
        .unwrap();
    assert!(public_origin);
    for target in [
        "http://127.0.0.1/",
        "http://[::ffff:127.0.0.1]/",
        "http://localhost/",
        "http://docs.Localhost./",
    ] {
        let target = origin.join(target).unwrap();
        assert!(matches!(
            check_redirect(&target, public_origin),
            Err(WebFetchError::NonPublicDestination)
        ));
        assert!(check_redirect(&target, false).is_ok());
    }
    assert!(check_redirect(&example_url(), public_origin).is_ok());
    let userinfo = origin.join("//user:test-password@127.0.0.1/").unwrap();
    for public_origin in [true, false] {
        assert!(matches!(
            check_redirect(&userinfo, public_origin),
            Err(WebFetchError::InvalidUrl)
        ));
    }
}

fn fixture_lookup(host: String) -> Resolving {
    Box::pin(async move {
        let answers: &[_] = match host.as_str() {
            "mixed.test" => &["127.0.0.1:0", "8.8.8.8:0"],
            "internal.test" => &["127.0.0.1:0", "[::1]:0"],
            "unresolved.test" => return Err(io::Error::from(io::ErrorKind::NotFound).into()),
            _ => panic!("unexpected lookup of {host}"),
        };
        Ok(Box::new(answers.iter().map(|answer| answer.parse().unwrap())) as Addrs)
    })
}

#[tokio::test]
async fn any_public_dns_answer_makes_the_origin_public() {
    for proxied in [false, true] {
        let mixed = request_url("http://mixed.test/").unwrap();
        assert!(
            is_public_origin(&mixed, proxied, fixture_lookup)
                .await
                .unwrap()
        );
        let internal = request_url("http://internal.test/").unwrap();
        assert!(
            !is_public_origin(&internal, proxied, fixture_lookup)
                .await
                .unwrap()
        );
    }
    let unresolved = request_url("http://unresolved.test/").unwrap();
    assert!(
        is_public_origin(&unresolved, true, fixture_lookup)
            .await
            .unwrap()
    );
    assert!(matches!(
        is_public_origin(&unresolved, false, fixture_lookup).await,
        Err(WebFetchError::Network(_))
    ));
}

#[test]
fn dns_filter_keeps_public_answers_and_errors_without_them() {
    let private = ["127.0.0.1:0", "[64:ff9b::10.0.0.1]:0"].map(|address| address.parse().unwrap());
    let public = ["8.8.8.8:0", "[2606:4700::1111]:0"].map(|address| address.parse().unwrap());
    let mixed = private
        .into_iter()
        .zip(public)
        .flat_map(|(private, public)| [private, public]);
    assert_eq!(public_addresses(mixed).unwrap().collect::<Vec<_>>(), public);
    assert!(matches!(
        public_addresses(private.into_iter()),
        Err(WebFetchError::NonPublicDestination)
    ));
}

#[tokio::test]
async fn reqwest_preserves_the_dns_filter_error() {
    let client = reqwest::Client::builder()
        .no_proxy()
        .dns_resolver(Arc::new(PublicDns(fixture_lookup)))
        .build()
        .unwrap();
    let error = client
        .get("http://internal.test:1/")
        .send()
        .await
        .unwrap_err();
    assert!(matches!(
        WebFetchError::request(error),
        WebFetchError::NonPublicDestination
    ));
}

#[tokio::test]
async fn proxied_public_origin_filters_a_no_proxy_redirects_dns_answers() {
    let target = request_url("http://internal.test/final").unwrap();
    assert!(check_redirect(&target, true).is_ok());
    let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_url = format!("http://{}", proxy.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let (mut stream, _) = proxy.accept().await.unwrap();
        let mut request = Vec::new();
        let mut buffer = [0; 1024];
        while !request.ends_with(b"\r\n\r\n") {
            let count = stream.read(&mut buffer).await.unwrap();
            assert_ne!(count, 0);
            request.extend_from_slice(&buffer[..count]);
        }
        assert!(request.starts_with(b"GET http://mixed.test/start "));
        let response = format!(
            "HTTP/1.1 302 Found\r\nLocation: {target}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
        stream.write_all(response.as_bytes()).await.unwrap();
    });
    let environment = SessionEnvironment::new(".", ".", move |name| match name {
        "http_proxy" => Some(proxy_url.clone()),
        "NO_PROXY" => Some("internal.test".to_owned()),
        _ => None,
    });
    let url = request_url("http://mixed.test/start").unwrap();
    let result = send_with_lookup(&environment, url, fixture_lookup).await;
    assert!(
        matches!(result, Err(WebFetchError::NonPublicDestination)),
        "{result:?}"
    );
    server.await.unwrap();
}

#[test]
fn redirect_routes_distinguish_schemes_when_proxied() {
    let environment = SessionEnvironment::new(".", ".", |name| match name {
        "http_proxy" => Some("http://127.0.0.1:8080".to_owned()),
        "https_proxy" => Some("http://127.0.0.1:8081".to_owned()),
        "NO_PROXY" => Some("internal.test".to_owned()),
        _ => None,
    });
    let proxy = http_config(&environment).unwrap().proxy;
    for (url, route) in [
        ("http://mixed.test/", Route::ProxiedHttp),
        ("https://mixed.test/", Route::ProxiedHttps),
        ("http://internal.test/", Route::Direct),
        ("https://internal.test/", Route::Direct),
    ] {
        assert!(
            Route::for_url(&proxy, &request_url(url).unwrap()) == route,
            "{url}"
        );
    }
}

#[test]
fn hints_at_script_rendered_pages_only_when_script_data_dominates() {
    let script = "x".repeat(40 * 1024);
    let shell = format!(
        "<html><head><title>Shell</title><script>{script}</script></head><body><p>Loading</p></body></html>"
    );
    let page = html(shell.as_bytes());
    assert!(page.script_bytes >= 40 * 1024);
    let rendered = render(&example_url(), &page, 0);
    assert!(rendered.contains("rendered by JavaScript"), "{rendered}");

    let article = format!(
        "<html><head><script>{}</script></head><body><main><p>{}</p></main></body></html>",
        "y".repeat(40 * 1024),
        "word ".repeat(2 * 1024)
    );
    let page = html(article.as_bytes());
    assert!(!render(&example_url(), &page, 0).contains("rendered by JavaScript"));
    let decoy = format!(
        "<main>Read me<!-- <script>{script}</script> --><scripture>{script}</scripture></main>"
    );
    assert_eq!(html(decoy.as_bytes()).script_bytes, 0);

    let outside = format!(
        "<script>{script}</script><p>{script}</p><main><style>{script}</style><p>Read me</p></main>"
    );
    assert!(
        render(&example_url(), &html(outside.as_bytes()), 0).contains("rendered by JavaScript")
    );
}

#[test]
fn resolves_links_against_the_first_base_href() {
    let page = html(b"<base><base href='../assets/'><base href='/ignored/'><main><a href='next'>Next</a> <a href='ftp://example.test/file'>File</a></main>");
    assert_eq!(
        page.content,
        "[Next](https://example.test/assets/next) File"
    );
    let page =
        html(b"<base href='ftp://example.test/'><base href='/ignored/'><a href='next'>Next</a>");
    assert_eq!(page.content, "Next");
    let page = html(b"<template><base href='/ignored/'></template><nav><base href='/assets/'></nav><a href='next'>Next</a>");
    assert_eq!(page.content, "[Next](https://example.test/assets/next)");
}

#[test]
fn bom_overrides_charset_and_utf16_meta_without_bom_uses_utf8() {
    fn utf16(text: &str, little_endian: bool) -> Vec<u8> {
        let mut bytes = if little_endian {
            vec![0xff, 0xfe]
        } else {
            vec![0xfe, 0xff]
        };
        for unit in text.encode_utf16() {
            bytes.extend(if little_endian {
                unit.to_le_bytes()
            } else {
                unit.to_be_bytes()
            });
        }
        bytes
    }

    for input in [
        [b"\xef\xbb\xbf".as_slice(), "<p>café</p>".as_bytes()].concat(),
        utf16("<p>café</p>", true),
        utf16("<p>café</p>", false),
    ] {
        let page = convert_html(&input, "text/html; charset=windows-1252", &example_url()).unwrap();
        assert_eq!(page.content, "café");
    }
    for input in [
        [b"\xef\xbb\xbf".as_slice(), "café".as_bytes()].concat(),
        utf16("café", true),
        utf16("café", false),
    ] {
        let page = convert(
            "text/plain; charset=windows-1252",
            ContentFormat::Text,
            &input,
            &example_url(),
        )
        .unwrap();
        assert_eq!(page.content, "café");
    }
    for input in [
        "<meta charset=utf-16><p>café</p>",
        "<meta http-equiv=content-type content='text/html; charset=utf-16be'><p>café</p>",
    ] {
        assert_eq!(html(input.as_bytes()).content, "café");
    }
}

#[test]
fn caps_title_and_url_without_changing_the_body_offset() {
    let url = Url::parse(&format!("https://example.test/{}", "a".repeat(4096))).unwrap();
    let page = html(
        format!(
            "<title>{}</title><p>first</p><p>second</p>",
            "界".repeat(300)
        )
        .as_bytes(),
    );
    let result = render(&url, &page, 8);
    let mut lines = result.lines();
    let url_line = lines.next().unwrap();
    assert!(url_line.starts_with("URL: https://example.test/"));
    assert!(url_line.ends_with('…'));
    assert_eq!(url_line.chars().count(), "URL: ".len() + 2048);
    assert_eq!(
        lines.next().unwrap(),
        format!("Title: {}…", "界".repeat(199))
    );
    assert_eq!(lines.collect::<Vec<_>>(), ["", "second"]);
}

#[test]
fn rejects_expanding_html_within_the_conversion_budget() {
    let deep = format!("{}deep{}", "<div>".repeat(32_000), "</div>".repeat(32_000));
    let formatting = format!(
        "{}{}",
        (0..100).map(|i| format!("<b a={i}>")).collect::<String>(),
        "<p>x".repeat(40_000),
    );
    let ragged = format!(
        "<table><tr>{}</tr>{}</table>",
        "<th>x</th>".repeat(800),
        "<tr><td>x</td></tr>".repeat(800),
    );
    let cumulative = format!(
        "<table><tr>{}</tr>{}</table>",
        "<th>x</th>".repeat(400),
        "<tr><td>x</td></tr>".repeat(400),
    )
    .repeat(2);
    let nested_text = format!(
        "{}<pre>{}</pre>{}",
        "<blockquote>".repeat(100),
        "x\n".repeat(10_000),
        "</blockquote>".repeat(100),
    );
    for (input, reason) in [
        (deep, "nesting"),
        (formatting, "nodes"),
        (ragged, "cells"),
        (cumulative, "cells"),
        (nested_text, "weighted"),
    ] {
        let error = convert_with_budget(
            "text/html",
            ContentFormat::Html,
            input.as_bytes(),
            &example_url(),
            &unhurried(),
        )
        .err();
        assert!(
            matches!(&error, Some(WebFetchError::Conversion(message)) if message.contains(reason)),
            "{reason}: {error:?}"
        );
    }
    let flat = "flat é".repeat(400_000);
    let page = convert_with_budget(
        "text/html",
        ContentFormat::Html,
        format!("<main>{flat}</main>").as_bytes(),
        &example_url(),
        &unhurried(),
    )
    .unwrap();
    assert_eq!(page.content, flat);
}

#[test]
fn conversion_honors_cancellation_and_deadline() {
    let cancelled = budget();
    cancelled.cancelled.cancel();
    let expired = ConversionBudget {
        deadline: WallClock::now(),
        ..budget()
    };
    for budget in [cancelled, expired] {
        assert!(matches!(
            convert_with_budget(
                "text/html",
                ContentFormat::Html,
                b"<main>page</main>",
                &example_url(),
                &budget
            ),
            Err(WebFetchError::Conversion(_))
        ));
    }
}

#[test]
fn unsupported_proxy_reports_its_scheme_without_credentials() {
    let environment = SessionEnvironment::new(".", ".", |name| {
        (name == "http_proxy").then(|| "socks5://user:password@localhost:1080".to_owned())
    });
    let error = http_config(&environment).unwrap_err().to_string();
    assert!(error.contains("unsupported scheme socks5"), "{error}");
    assert!(!error.contains("password"), "{error}");
}
