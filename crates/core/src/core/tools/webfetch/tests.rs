use super::*;

fn example_url() -> Url {
    Url::parse("https://example.test/docs/index.html").unwrap()
}

fn html(input: &[u8]) -> Page {
    html::convert(input, "text/html", &example_url()).unwrap()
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
fn selects_first_landmark_or_falls_back_to_body() {
    let input = b"<body><header>site header</header><p>surrounding text</p>
        <main><header>section header</header><nav>links</nav><p>main text</p>
        <aside>sidebar</aside><footer>end</footer></main><article>second</article></body>";
    assert_eq!(html(input).content, "main text");
    for input in [
        "<article>first</article><main>second</main>",
        "<div role='main'>first</div><article>second</article>",
        "<nav><article>menu</article></nav><aside role='main'>sidebar</aside><main>first</main>",
        "<header>second</header><nav>second</nav><p>first</p><aside>second</aside><footer>second</footer>",
    ] {
        assert_eq!(html(input.as_bytes()).content, "first");
    }
}

#[test]
fn decodes_http_charset_meta_charset_and_utf8_fallback() {
    let encoded = b"<meta charset='windows-1252'><p>caf\xe9 \x80</p>";
    assert_eq!(html(encoded).content, "café €");
    let pragma =
        b"<meta http-equiv='Content-Type' content='text/html; charset=windows-1252'><p>caf\xe9</p>";
    assert_eq!(html(pragma).content, "café");
    let header = html::convert(
        b"<meta charset='utf-8'><p>caf\xe9</p>",
        "text/html; CHARSET = \"iso-8859-1\"",
        &example_url(),
    )
    .unwrap();
    assert_eq!(header.content, "café");
    assert_eq!(html(b"<p>caf\xe9</p>").content, "caf�");
    let japanese = html::convert(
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
        title: None,
        content: format!("{line}\nnext"),
    };
    let first = render(&url, &page, 0);
    assert!(first.contains(&format!("\n\n{line}\n\n[")));
    assert!(first.ends_with("Use offset=51199 to continue.]"));
    assert_eq!(render(&url, &page, 51199), format!("URL: {url}\n\nnext"));

    let page = Page {
        script_bytes: 0,
        title: None,
        content: format!("{line}long\nnext"),
    };
    let first = render(&url, &page, 0);
    assert!(first.contains("Skipped a line longer than 50 KB."));
    assert!(first.ends_with("Use offset=51203 to continue.]"));
    assert_eq!(render(&url, &page, 51203), format!("URL: {url}\n\nnext"));
}

#[test]
fn distinguishes_invalid_urls_and_bounds_html_nesting() {
    for input in [
        "/relative",
        "http://",
        "file:///tmp/file",
        "ftp://example.test",
    ] {
        assert!(matches!(request_url(input), Err(WebFetchError::InvalidUrl)));
    }
    assert!(request_url("https://example.test").is_ok());
    let deep = format!("{}deep{}", "<div>".repeat(129), "</div>".repeat(129));
    assert!(matches!(
        html::convert(deep.as_bytes(), "text/html", &example_url()),
        Err(WebFetchError::Conversion(_))
    ));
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
}
