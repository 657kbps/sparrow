use super::*;
use axum::{Router, extract::Request, http::StatusCode, response::Response, routing::get};
use std::sync::{Arc, Mutex};

async fn server(app: Router) -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (url, task)
}
fn config(base_url: String) -> SearchConfig {
    SearchConfig {
        providers: vec![SearchService::Searxng {
            base_url,
            api_key: None,
        }],
    }
}
fn searxng_key(config: &mut SearchConfig, key: Option<String>) {
    if let SearchService::Searxng { api_key, .. } = &mut config.providers[0] {
        *api_key = key;
    }
}
fn search_args(query: &str) -> SearchArgs {
    serde_json::from_value(json!({"query":query})).unwrap()
}

#[test]
fn validates_arguments_and_schemas() {
    for (name, args) in [
        (
            "web_search",
            json!({"query":"Rust", "maxResults":20, "timeRange":"month", "language":"zh-CN"}),
        ),
        (
            "web_fetch",
            json!({"url":"https://example.com", "offset":0, "limit":50000}),
        ),
    ] {
        validate(name, &args).unwrap();
        super::super::tools::validate(name, &args).unwrap();
    }
    for (name, args) in [
        ("web_search", json!({"query":"  "})),
        ("web_search", json!({"query":"Rust", "maxResults":0})),
        ("web_search", json!({"query":"Rust", "maxResults":21})),
        ("web_search", json!({"query":"Rust", "pageno":2})),
        ("web_search", json!({"query":"Rust", "timeRange":"invalid"})),
        ("web_search", json!({"query":"Rust", "provider":"other"})),
        ("web_fetch", json!({"url":"file:///tmp/secret"})),
        (
            "web_fetch",
            json!({"url":"https://user:secret@example.com"}),
        ),
        (
            "web_fetch",
            json!({"url":"https://example.com", "offset":-1}),
        ),
        ("web_fetch", json!({"url":"https://example.com", "limit":0})),
        (
            "web_fetch",
            json!({"url":"https://example.com", "limit":50001}),
        ),
        (
            "web_fetch",
            json!({"url":"https://example.com", "unknown":true}),
        ),
    ] {
        assert!(validate(name, &args).is_err(), "{name}: {args}");
    }
    for declaration in definitions() {
        jsonschema::validator_for(&declaration.parameters).unwrap();
        assert_eq!(declaration.target, Target::Builtin);
        assert!(is_tool(&declaration.name));
    }
}

#[test]
fn endpoint_handles_prefix_full_search_and_query_parameters() {
    for (base, path) in [
        ("https://example.com", "/search"),
        ("https://example.com/prefix/", "/prefix/search"),
        ("https://example.com/prefix/search/", "/prefix/search"),
    ] {
        assert_eq!(search_url(base, &search_args("Rust")).unwrap().path(), path);
    }
    let args: SearchArgs = serde_json::from_value(
        json!({"query":"中文 & Rust", "language":"zh-CN", "timeRange":"year"}),
    )
    .unwrap();
    let url = search_url(
        "https://example.com/search?tenant=a&q=old&format=html&language=en&time_range=day&pageno=9",
        &args,
    )
    .unwrap();
    let pairs: std::collections::HashMap<_, _> = url.query_pairs().into_owned().collect();
    assert_eq!(pairs.len(), 5);
    for (key, value) in [
        ("tenant", "a"),
        ("q", "中文 & Rust"),
        ("format", "json"),
        ("language", "zh-CN"),
        ("time_range", "year"),
    ] {
        assert_eq!(pairs[key], value);
    }
    assert!(!pairs.contains_key("pageno"));
}

#[tokio::test]
async fn fetches_local_pages_without_search_credentials() {
    let received = Arc::new(Mutex::new(Vec::new()));
    let capture = received.clone();
    let (base, task) = server(Router::new().route(
        "/page",
        get(move |request: Request| {
            let capture = capture.clone();
            async move {
                capture.lock().unwrap().push(request.headers().clone());
                "Local page 中文"
            }
        }),
    ))
    .await;
    let mut cfg = config("http://127.0.0.1:1".into());
    searxng_key(&mut cfg, Some("test-search-secret".into()));
    for url in [
        format!("{base}/page"),
        format!("{}/page", base.replace("127.0.0.1", "localhost")),
    ] {
        let output = execute(
            "web_fetch",
            json!({"url":url}),
            &cfg,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        let (meta, body) = split_page(&output);
        assert_eq!(body, "Local page 中文");
        assert_eq!(meta["url"], url);
    }
    let requests = received.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert!(
        requests
            .iter()
            .all(|headers| headers.get(header::AUTHORIZATION).is_none())
    );
    task.abort();
}

#[tokio::test]
async fn follows_redirects_to_local_services_without_search_credentials() {
    let (target, target_task) = server(Router::new().route(
        "/page",
        get(|request: Request| async move {
            assert!(request.headers().get(header::AUTHORIZATION).is_none());
            axum::Json(json!({"local":true}))
        }),
    ))
    .await;
    let redirect = format!("{target}/page");
    let (base, task) = server(Router::new().route(
        "/",
        get(move || {
            let redirect = redirect.clone();
            async move { axum::response::Redirect::temporary(&redirect) }
        }),
    ))
    .await;
    let mut cfg = config("http://127.0.0.1:1".into());
    searxng_key(&mut cfg, Some("test-search-secret".into()));
    let output = execute(
        "web_fetch",
        json!({"url":base}),
        &cfg,
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    let (meta, body) = split_page(&output);
    assert_eq!(meta["url"], format!("{target}/page"));
    assert_eq!(
        serde_json::from_str::<Value>(body).unwrap(),
        json!({"local":true})
    );
    task.abort();
    target_task.abort();
}

#[tokio::test]
async fn fetch_redirects_still_require_http_urls_without_credentials() {
    for (destination, expected) in [
        ("file:///tmp/secret", "Only absolute HTTP(S)"),
        (
            "http://user:secret@127.0.0.1:1",
            "must not contain credentials",
        ),
    ] {
        let (base, task) = server(Router::new().route(
            "/",
            get(move || async move { axum::response::Redirect::temporary(destination) }),
        ))
        .await;
        let error = execute(
            "web_fetch",
            json!({"url":base}),
            &config("http://127.0.0.1:1".into()),
            &CancellationToken::new(),
        )
        .await
        .err()
        .unwrap()
        .to_string();
        assert!(error.contains(expected), "{error}");
        task.abort();
    }
}

#[test]
fn converts_html_json_and_text_but_not_binary() {
    let html = b"<html><head><title>Hidden title</title><style>hidden-css</style></head><body><h1>Hello</h1><p>A <a href='https://example.com'>link</a> &amp; text.</p><script>hidden-script</script></body></html>";
    let markdown = render(html, media_kind("text/html; charset=utf-8").unwrap()).unwrap();
    assert!(markdown.contains("# Hello"));
    assert!(markdown.contains("[link](https://example.com)"));
    assert!(markdown.contains("& text"));
    for hidden in ["hidden-css", "hidden-script", "Hidden title"] {
        assert!(!markdown.contains(hidden));
    }
    let json = render(
        br#"{"n":1}"#,
        media_kind("application/problem+json").unwrap(),
    )
    .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&json).unwrap(),
        json!({"n":1})
    );
    assert_eq!(
        render("中文\ntext".as_bytes(), media_kind("text/plain").unwrap()).unwrap(),
        "中文\ntext"
    );
    for mime in [
        "application/pdf",
        "image/png",
        "application/octet-stream",
        "",
    ] {
        assert!(media_kind(mime).is_err());
    }
    assert!(render(b"bad\0text", MediaKind::Text).is_err());
    assert!(render(&[0xff, 0xfe], MediaKind::Text).is_err());
    assert!(render(b"not-json", MediaKind::Json).is_err());
}

#[test]
fn html_attributes_are_bounded_before_parsing() {
    // Include malformed-but-parseable names/values and quoted delimiters so a
    // naive quote toggle or a split on '>' cannot hide a large attribute list.
    for attribute in [
        "a{n}",
        "a{n}'",
        "a{n}=unquoted'",
        "a{n} = '>'",
        "a{n}=\"<nested >\"",
        "a{n}=''",
    ] {
        for separator in [" ", "\t", "/", ""] {
            if separator.is_empty() && attribute != "a{n}=''" {
                continue;
            }
            // '/' is only a separator after quoted values or boolean names,
            // not inside an unquoted value.
            if separator == "/" && attribute == "a{n}=unquoted'" {
                continue;
            }
            let attributes = (0..=MAX_HTML_TAG_ATTRIBUTES)
                .map(|n| attribute.replace("{n}", &n.to_string()))
                .collect::<Vec<_>>()
                .join(separator);
            let html = format!("<div {attributes}>text</div>");
            let error = render(html.as_bytes(), MediaKind::Html).unwrap_err();
            assert!(
                error.to_string().contains("attribute limit"),
                "{html}: {error}"
            );
        }
    }
    let attributes = (0..MAX_HTML_TAG_ATTRIBUTES)
        .map(|n| format!("a{n}"))
        .collect::<Vec<_>>()
        .join(" ");
    let html = format!("<div {attributes}>text</div>");
    assert_eq!(render(html.as_bytes(), MediaKind::Html).unwrap(), "text");
}

#[test]
fn html_preflight_cannot_be_hidden_by_comments_or_overlapping_candidates() {
    let attributes = (0..=MAX_HTML_TAG_ATTRIBUTES)
        .map(|n| format!("a{n}"))
        .collect::<Vec<_>>()
        .join(" ");
    let html = format!("<!-- <fake attr=' --> <div {attributes}>text</div>");
    assert!(
        validate_html_parse_work(&html)
            .unwrap_err()
            .to_string()
            .contains("attribute limit")
    );

    // Each '<a' starts a separate conservative scan. Cap their cumulative work
    // so embedded tag-like strings cannot make the preflight itself quadratic.
    let overlapping = format!("{}>", "<a".repeat(6000));
    assert!(
        validate_html_parse_work(&overlapping)
            .unwrap_err()
            .to_string()
            .contains("parser work limit")
    );
    let long_tag = format!("<a data='{}'>", "x".repeat(MAX_HTML_TAG_BYTES));
    assert!(
        validate_html_parse_work(&long_tag)
            .unwrap_err()
            .to_string()
            .contains("parser work limit")
    );
}

#[test]
fn deeply_indented_json_is_rejected_before_rendered_output_can_expand() {
    let depth = 120;
    let json = format!(
        "{}[0{}]{}",
        "[".repeat(depth),
        ",0".repeat(40000),
        "]".repeat(depth)
    );
    assert!(json.len() < FETCH_BODY_LIMIT);
    let error = render(json.as_bytes(), MediaKind::Json).unwrap_err();
    assert!(error.to_string().contains("conversion limit"), "{error}");
    assert_eq!(
        render(br#"{"n":[1,2]}"#, MediaKind::Json).unwrap(),
        "{\n  \"n\": [\n    1,\n    2\n  ]\n}"
    );
}

fn split_page(output: &ToolOutput) -> (Value, &str) {
    let (meta, body) = output
        .text
        .split_once("\n\n[Untrusted web content]\n")
        .unwrap();
    (serde_json::from_str(meta).unwrap(), body)
}
#[test]
fn pages_unicode_without_breaking_character_or_byte_limits() {
    let url = Url::parse("https://example.com").unwrap();
    let output = page_output(&url, "text/plain", "a中文🦀z", 1, 2).unwrap();
    let (meta, body) = split_page(&output);
    assert_eq!(body, "中文");
    assert_eq!(meta["nextOffset"], 3);
    assert_eq!(meta["totalCharacters"], 5);
    let (meta, body) = {
        let output = page_output(&url, "text/plain", "a中文🦀z", 3, 10).unwrap();
        let (m, b) = split_page(&output);
        (m, b.to_owned())
    };
    assert_eq!(body, "🦀z");
    assert!(meta["nextOffset"].is_null());
    assert!(page_output(&url, "text/plain", "a", 2, 10).is_err());
    let content = "🦀".repeat(50000);
    let output = page_output(&url, "text/plain", &content, 0, 50000).unwrap();
    assert!(output.text.len() <= OUTPUT_LIMIT);
    let (meta, body) = split_page(&output);
    assert_eq!(
        meta["nextOffset"].as_u64().unwrap() as usize,
        body.chars().count()
    );
    assert_eq!(meta["truncated"], true);
}

#[tokio::test]
async fn searches_searxng_with_encoded_query_and_optional_bearer_key() {
    let received = Arc::new(Mutex::new(Vec::new()));
    let capture = received.clone();
    let app = Router::new().route(
        "/prefix/search",
        get(move |request: Request| {
            let capture = capture.clone();
            async move {
                capture
                    .lock()
                    .unwrap()
                    .push((request.uri().to_string(), request.headers().clone()));
                axum::Json(json!({"answers":["answer", 42], "results":[
                    {"title":"First", "url":"https://example.com/a", "content":"snippet"},
                    {"title":"Duplicate", "url":"https://example.com/a"},
                    {"url":"file:///secret"},
                    {"url":"https://example.com/b"},
                    {"url":"https://example.com/c"}
                ]}))
            }
        }),
    );
    let (base, task) = server(app).await;
    let mut cfg = config(format!("{base}/prefix"));
    for key in [None, Some("test-search-secret".to_owned())] {
        searxng_key(&mut cfg, key.clone());
        let output = execute(
            "web_search",
            json!({"query":"中文 & Rust", "maxResults":2, "language":"zh-CN", "timeRange":"month"}),
            &cfg,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        let value: Value = serde_json::from_str(&output.text).unwrap();
        assert_eq!(value["results"].as_array().unwrap().len(), 2);
        assert_eq!(value["results"][0]["snippet"], "snippet");
        assert_eq!(value["results"][1]["title"], "https://example.com/b");
        assert_eq!(value["answers"], json!(["answer"]));
        let (uri, headers) = received.lock().unwrap().last().unwrap().clone();
        let url = Url::parse(&format!("http://localhost{uri}")).unwrap();
        let query: std::collections::HashMap<_, _> = url.query_pairs().into_owned().collect();
        assert_eq!(query["q"], "中文 & Rust");
        assert_eq!(query["format"], "json");
        assert!(!query.contains_key("pageno"));
        assert_eq!(query["language"], "zh-CN");
        assert_eq!(query["time_range"], "month");
        assert_eq!(
            headers
                .get(header::AUTHORIZATION)
                .map(|v| v.to_str().unwrap().to_owned()),
            key.map(|k| format!("Bearer {k}"))
        );
    }
    task.abort();
}

#[tokio::test]
async fn search_errors_are_bounded_and_do_not_echo_server_bodies() {
    for (status, body, expected) in [
        (
            StatusCode::FORBIDDEN,
            "secret-from-server".into(),
            "HTTP 403",
        ),
        (
            StatusCode::OK,
            "<html>not JSON</html>".into(),
            "invalid JSON",
        ),
        (StatusCode::OK, "{}".into(), "results array"),
        (
            StatusCode::OK,
            "x".repeat(SEARCH_BODY_LIMIT + 1),
            "body limit",
        ),
    ] {
        let app = Router::new().route(
            "/search",
            get(move || {
                let body = body.clone();
                async move { (status, body) }
            }),
        );
        let (base, task) = server(app).await;
        let error = execute(
            "web_search",
            json!({"query":"Rust"}),
            &config(base),
            &CancellationToken::new(),
        )
        .await
        .err()
        .unwrap()
        .to_string();
        assert!(error.contains(expected), "{error}");
        assert!(!error.contains("secret-from-server"));
        task.abort();
    }
}

#[tokio::test]
async fn follows_same_origin_search_redirects_but_refuses_cross_origin() {
    let app = Router::new()
        .route(
            "/search",
            get(|| async { axum::response::Redirect::temporary("/results") }),
        )
        .route(
            "/results",
            get(|| async { axum::Json(json!({"results":[]})) }),
        );
    let (base, task) = server(app).await;
    execute(
        "web_search",
        json!({"query":"Rust"}),
        &config(base),
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    task.abort();
    let hits = Arc::new(Mutex::new(0));
    let capture = hits.clone();
    let (other, target_task) = server(Router::new().route(
        "/",
        get(move || {
            let capture = capture.clone();
            async move {
                *capture.lock().unwrap() += 1;
                "should not be called"
            }
        }),
    ))
    .await;
    let (base, task) = server(Router::new().route(
        "/search",
        get(move || {
            let other = other.clone();
            async move { axum::response::Redirect::temporary(&other) }
        }),
    ))
    .await;
    let mut cfg = config(base);
    searxng_key(&mut cfg, Some("test-search-secret".into()));
    let error = execute(
        "web_search",
        json!({"query":"Rust"}),
        &cfg,
        &CancellationToken::new(),
    )
    .await
    .err()
    .unwrap()
    .to_string();
    assert!(error.contains("cross-origin"), "{error}");
    assert_eq!(*hits.lock().unwrap(), 0);
    task.abort();
    target_task.abort();
}

#[tokio::test]
async fn cancellation_does_not_make_requests() {
    let hits = Arc::new(Mutex::new(0));
    let capture = hits.clone();
    let (base, task) = server(Router::new().fallback(move || {
        let capture = capture.clone();
        async move {
            *capture.lock().unwrap() += 1;
            "not requested"
        }
    }))
    .await;
    let cancel = CancellationToken::new();
    cancel.cancel();
    for (name, args) in [
        ("web_search", json!({"query":"Rust"})),
        ("web_fetch", json!({"url":base})),
    ] {
        let error = execute(name, args, &config(base.clone()), &cancel)
            .await
            .err()
            .unwrap()
            .to_string();
        assert!(error.contains("cancelled"), "{error}");
    }
    assert_eq!(*hits.lock().unwrap(), 0);
    task.abort();
}

#[tokio::test]
async fn streaming_body_limit_is_checked_without_content_length() {
    let app = Router::new().route(
        "/",
        get(|| async {
            let chunks = futures_util::stream::iter([
                Ok::<_, std::io::Error>(bytes::Bytes::from(vec![b'a'; 32])),
                Ok(bytes::Bytes::from(vec![b'b'; 32])),
            ]);
            Response::new(axum::body::Body::from_stream(chunks))
        }),
    );
    let (base, task) = server(app).await;
    let response = Client::new().get(base).send().await.unwrap();
    assert!(response.headers().get(header::CONTENT_LENGTH).is_none());
    assert!(read_body(response, 48).await.is_err());
    task.abort();
}

#[tokio::test]
async fn search_output_remains_valid_json_under_large_results() {
    let results: Vec<_> = (0..20).map(|i|json!({"title":"标题".repeat(500), "url":format!("https://example.com/{i}"),"content":"\u{0001}".repeat(4000)})).collect();
    let app = Router::new().route(
        "/search",
        get(move || {
            let results = results.clone();
            async move { axum::Json(json!({"results":results})) }
        }),
    );
    let (base, task) = server(app).await;
    let output = execute(
        "web_search",
        json!({"query":"Rust", "maxResults":20}),
        &config(base),
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    assert!(output.text.len() <= OUTPUT_LIMIT);
    let value: Value = serde_json::from_str(&output.text).unwrap();
    assert_eq!(value["truncated"], true);
    assert!(!value["results"].as_array().unwrap().is_empty());
    task.abort();
}

fn tavily_config(base_url: String, keys: &[&str]) -> SearchConfig {
    SearchConfig {
        providers: vec![SearchService::Tavily {
            api_keys: keys.iter().map(|key| (*key).to_owned()).collect(),
            base_url: Some(base_url),
        }],
    }
}

#[tokio::test]
async fn tavily_search_maps_query_and_results() {
    let received = Arc::new(Mutex::new(Vec::new()));
    let capture = received.clone();
    let app = Router::new().route(
        "/search",
        axum::routing::post(
            move |headers: axum::http::HeaderMap, axum::Json(body): axum::Json<Value>| {
                let capture = capture.clone();
                async move {
                    let key = headers
                        .get(header::AUTHORIZATION)
                        .and_then(|value| value.to_str().ok())
                        .map(str::to_owned);
                    capture.lock().unwrap().push((key, body));
                    axum::Json(json!({
                        "answer": "Tavily answer",
                        "results": [
                            {"title": "First", "url": "https://example.com/a", "content": "snippet"},
                            {"title": "Duplicate", "url": "https://example.com/a", "content": "dup"},
                            {"url": "file:///secret", "content": "bad"},
                            {"url": "https://example.com/b"}
                        ]
                    }))
                }
            },
        ),
    );
    let (base, task) = server(app).await;
    let cfg = tavily_config(base, &["test-tavily-key"]);
    let output = execute(
        "web_search",
        json!({"query":"中文 & Rust", "maxResults":2, "language":"zh-CN", "timeRange":"month"}),
        &cfg,
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    let value: Value = serde_json::from_str(&output.text).unwrap();
    assert!(value.get("provider").is_none());
    assert_eq!(value["answers"], json!(["Tavily answer"]));
    assert_eq!(value["results"].as_array().unwrap().len(), 2);
    assert_eq!(value["results"][0]["title"], "First");
    assert_eq!(value["results"][0]["snippet"], "snippet");
    assert_eq!(value["results"][1]["title"], "https://example.com/b");
    let received = received.lock().unwrap();
    let (auth, body) = received.last().unwrap();
    assert_eq!(auth.as_deref(), Some("Bearer test-tavily-key"));
    assert_eq!(
        body,
        &json!({
            "query": "中文 & Rust",
            "max_results": 2,
            "search_depth": "basic",
            "include_answer": true,
            "language": "zh-CN",
            "time_range": "month"
        })
    );
    task.abort();
}

#[tokio::test]
async fn tavily_rotates_keys_across_calls_and_retries_the_next_key() {
    let received = Arc::new(Mutex::new(Vec::new()));
    let capture = received.clone();
    let app = Router::new().route(
        "/search",
        axum::routing::post(
            move |headers: axum::http::HeaderMap, axum::Json(body): axum::Json<Value>| {
                let capture = capture.clone();
                async move {
                    let auth = headers
                        .get(header::AUTHORIZATION)
                        .and_then(|value| value.to_str().ok())
                        .unwrap_or("")
                        .to_owned();
                    capture.lock().unwrap().push((auth.clone(), body));
                    if auth == "Bearer test-key-b" {
                        return (
                            StatusCode::TOO_MANY_REQUESTS,
                            axum::Json(json!({"detail":{"error":"rate limited"}})),
                        );
                    }
                    (
                        StatusCode::OK,
                        axum::Json(
                            json!({"results":[{"title":"ok", "url":"https://example.com"}]}),
                        ),
                    )
                }
            },
        ),
    );
    let (base, task) = server(app).await;
    let cfg = tavily_config(base, &["test-key-a", "test-key-b"]);
    for index in 0..3 {
        let output = execute(
            "web_search",
            json!({"query":format!("query-{index}")}),
            &cfg,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        assert!(output.text.contains("https://example.com"));
    }
    let received = received.lock().unwrap();
    let mut starts = Vec::new();
    let mut saw_rejected_key = false;
    for index in 0..3 {
        let query = format!("query-{index}");
        let attempts: Vec<_> = received
            .iter()
            .filter(|(_, body)| body["query"] == query.as_str())
            .map(|(auth, _)| auth.as_str())
            .collect();
        starts.push(attempts[0]);
        assert_eq!(attempts.last().copied(), Some("Bearer test-key-a"));
        saw_rejected_key |= attempts.contains(&"Bearer test-key-b");
    }
    assert!(saw_rejected_key);
    assert_ne!(starts[0], starts[1]);
    assert_eq!(starts[0], starts[2]);
    assert!(starts.contains(&"Bearer test-key-b"));
    task.abort();
}

#[tokio::test]
async fn search_falls_back_to_the_next_configured_service() {
    let primary_hits = Arc::new(Mutex::new(0));
    let capture = primary_hits.clone();
    let (primary, primary_task) = server(Router::new().route(
        "/search",
        axum::routing::post(move |headers: axum::http::HeaderMap| {
            let capture = capture.clone();
            async move {
                assert_eq!(
                    headers.get(header::AUTHORIZATION).unwrap(),
                    "Bearer primary-tavily-key"
                );
                *capture.lock().unwrap() += 1;
                (StatusCode::UNAUTHORIZED, "secret-from-tavily")
            }
        }),
    ))
    .await;
    let fallback_hits = Arc::new(Mutex::new(0));
    let capture = fallback_hits.clone();
    let (fallback, fallback_task) = server(Router::new().route(
        "/search",
        get(move || {
            let capture = capture.clone();
            async move {
                *capture.lock().unwrap() += 1;
                axum::Json(json!({"results":[{"title":"Fallback", "url":"https://example.com/f"}]}))
            }
        }),
    ))
    .await;
    let cfg = SearchConfig {
        providers: vec![
            SearchService::Tavily {
                api_keys: vec!["primary-tavily-key".into()],
                base_url: Some(primary),
            },
            SearchService::Searxng {
                base_url: fallback,
                api_key: None,
            },
        ],
    };
    let output = execute(
        "web_search",
        json!({"query":"Rust"}),
        &cfg,
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    let value: Value = serde_json::from_str(&output.text).unwrap();
    assert!(value.get("provider").is_none());
    assert_eq!(value["results"][0]["title"], "Fallback");
    assert_eq!(*primary_hits.lock().unwrap(), 1);
    assert_eq!(*fallback_hits.lock().unwrap(), 1);
    primary_task.abort();
    fallback_task.abort();
}

#[tokio::test]
async fn every_failing_search_service_reports_providers_without_leaking_secrets() {
    let (primary, primary_task) = server(Router::new().route(
        "/search",
        axum::routing::post(|| async { (StatusCode::TOO_MANY_REQUESTS, "secret-from-tavily") }),
    ))
    .await;
    let (fallback, fallback_task) = server(Router::new().route(
        "/search",
        get(|| async { (StatusCode::FORBIDDEN, "secret-from-searxng") }),
    ))
    .await;
    let cfg = SearchConfig {
        providers: vec![
            SearchService::Tavily {
                api_keys: vec!["test-tavily-secret".into()],
                base_url: Some(primary),
            },
            SearchService::Searxng {
                base_url: fallback,
                api_key: Some("test-searxng-secret".into()),
            },
        ],
    };
    let error = execute(
        "web_search",
        json!({"query":"Rust"}),
        &cfg,
        &CancellationToken::new(),
    )
    .await
    .err()
    .unwrap()
    .to_string();
    for expected in ["Web search failed", "HTTP 429", "HTTP 403"] {
        assert!(error.contains(expected), "{error}");
    }
    for provider in ["tavily", "searxng"] {
        assert!(!error.to_lowercase().contains(provider), "{error}");
    }
    for secret in [
        "secret-from-tavily",
        "secret-from-searxng",
        "test-tavily-secret",
        "test-searxng-secret",
    ] {
        assert!(!error.contains(secret), "{error}");
    }
    primary_task.abort();
    fallback_task.abort();
}
