//! What holds for every route, whoever wrote its handler.

mod support;

use reqwest::header::HeaderMap;
use reqwest::Method;
use serde_json::json;
use sg_platform::fixtures::Fixtures;
use sg_platform::routes::Caller;
use sg_platform_api::client::PlatformClient;
use support::{refusal, TestPlatform, START};

/// Path parameters filled with something.
fn example(path: &str) -> String {
    path.split('/')
        .map(|part| if part.starts_with('{') { "x" } else { part })
        .collect::<Vec<_>>()
        .join("/")
}

#[tokio::test]
async fn browser_writes_need_the_platforms_own_origin() {
    let platform = TestPlatform::start().await;
    let writes: Vec<_> = platform
        .routes()
        .into_iter()
        .filter(|route| route.method != Method::GET)
        .filter(|route| matches!(route.caller, Caller::Anyone | Caller::Player))
        .collect();
    assert!(writes.len() > 10);
    let foreign = [
        None,
        Some("null".to_owned()),
        Some("https://elsewhere.example".to_owned()),
        Some(format!("{}0", platform.public_url)),
        Some(platform.public_url.replace("http:", "https:")),
    ];
    for route in writes {
        for origin in &foreign {
            let mut browser = platform.browser();
            browser.origin = origin.clone();
            let answer = browser
                .send(route.method.clone(), &example(route.path), Some(json!({})))
                .await;
            assert_eq!(
                answer.error(),
                refusal(403, "wrong_origin"),
                "{route:?} {origin:?}"
            );
        }
    }
}

#[tokio::test]
async fn only_public_reads_may_be_cached_and_nothing_may_be_embedded() {
    let platform = TestPlatform::start().await;
    for route in platform.routes() {
        let answer = platform
            .browser()
            .send(route.method.clone(), &example(route.path), None)
            .await;
        let public_read = route.method == Method::GET && route.caller == Caller::Anyone;
        let cache = answer.headers.get("cache-control");
        assert_eq!(
            cache.is_some_and(|value| value == "no-store"),
            !public_read,
            "{route:?}"
        );
        let policy = answer.headers["content-security-policy"].to_str().unwrap();
        assert!(policy.starts_with("default-src 'none'"));
        assert!(policy.contains("frame-ancestors 'none'"));
        assert_eq!(answer.headers["x-content-type-options"], "nosniff");
        assert_eq!(answer.headers["referrer-policy"], "same-origin");
        for dated in ["etag", "last-modified"] {
            assert!(!answer.headers.contains_key(dated), "{route:?}");
        }
    }
}

#[tokio::test]
async fn every_personal_route_needs_a_credential() {
    let platform = TestPlatform::start().await;
    for route in platform.routes() {
        let answer = platform
            .browser()
            .send(route.method.clone(), &example(route.path), Some(json!({})))
            .await;
        // The callback explains itself on the Passport page.
        if route.caller == Caller::Anyone || route.path.ends_with("/callback") {
            continue;
        }
        // Without a credential, what only some may read looks like nothing at all.
        if route.caller == Caller::Reader {
            assert_eq!(answer.status.as_u16(), 404, "{route:?}");
            continue;
        }
        let status = answer.status.as_u16();
        assert!(status == 401 || status == 501, "{route:?} {status}");
    }
}

#[tokio::test]
async fn refusals_have_one_form() {
    let platform = TestPlatform::start().await;
    let mut browser = platform.browser();
    let answer = browser.get("/api/v1/nothing").await;
    assert_eq!(answer.error(), refusal(404, "not_found"));
    let answer = browser.delete("/api/v1/galaxies").await;
    assert_eq!(answer.error(), refusal(405, "method_not_allowed"));
    let answer = browser
        .send_with(Method::GET, "/api/v1/passports/%ff", HeaderMap::new(), None)
        .await;
    assert!(answer.error().0 >= 400);
}

#[tokio::test]
async fn the_contracts_client_reads_from_the_platform() {
    let platform = TestPlatform::start().await;
    let client = PlatformClient::new(&platform.public_url).unwrap();
    let galaxies = client.galaxies().await.unwrap();
    assert_eq!(galaxies, Fixtures::new(START).galaxies());
}

/// ADR-0009: the Platform keeps listings, passports and a galaxy's rules about visits. What a galaxy
/// or a node may write here is listed in full, so that a way to move something of value between
/// galaxies cannot come with an unrelated change.
#[tokio::test]
async fn galaxies_and_nodes_can_write_nothing_of_value() {
    let platform = TestPlatform::start().await;
    let mut writes: Vec<_> = platform
        .routes()
        .into_iter()
        .filter(|route| route.method != Method::GET)
        .filter(|route| {
            !matches!(
                route.caller,
                Caller::Anyone | Caller::Player | Caller::Reader
            )
        })
        .map(|route| format!("{:?} {} {}", route.caller, route.method, route.path))
        .collect();
    writes.sort();
    assert_eq!(
        writes,
        [
            "Node POST /api/v1/nodes/{node_id}/heartbeat",
            "Node POST /api/v1/nodes/{node_id}/spaces",
            "Operator DELETE /api/v1/admin/creators/{handle}",
            "Operator DELETE /api/v1/admin/spaces/{space_id}/takedown",
            "Operator POST /api/v1/admin/hidden",
            "Operator PUT /api/v1/admin/creators/{handle}",
            "Operator PUT /api/v1/admin/spaces/{space_id}/takedown",
            "OriginGalaxy DELETE /api/v1/origin/chapters/{slug}",
            "OriginGalaxy DELETE /api/v1/origin/confirmations/{slug}",
            "OriginGalaxy DELETE /api/v1/origin/spaces/{space_id}/entry",
            "OriginGalaxy DELETE /api/v1/origin/spaces/{space_id}/terminal",
            "OriginGalaxy DELETE /api/v1/origin/stories/{story_id}",
            "OriginGalaxy POST /api/v1/origin/link-claim",
            "OriginGalaxy POST /api/v1/spaces/{space_id}/visit-token",
            "OriginGalaxy PUT /api/v1/origin/chapters/{slug}",
            "OriginGalaxy PUT /api/v1/origin/confirmations/{slug}",
            "OriginGalaxy PUT /api/v1/origin/policy",
            "OriginGalaxy PUT /api/v1/origin/spaces/{space_id}/entry",
            "OriginGalaxy PUT /api/v1/origin/spaces/{space_id}/terminal",
            "OriginGalaxy PUT /api/v1/origin/stories/{story_id}",
            "OriginGalaxy PUT /api/v1/origin/support",
        ]
    );

    for path in [
        "transfer",
        "trade",
        "credits",
        "items",
        "experience",
        "mail",
    ] {
        for path in [
            format!("/api/v1/origin/{path}"),
            format!("/api/v1/spaces/x/{path}"),
            format!("/api/v1/nodes/x/{path}"),
        ] {
            let body = json!({"canonical_character_id": "han", "amount": 5000});
            let headers = platform.adapter_headers("lowlight");
            let answer = platform
                .browser()
                .send_with(Method::POST, &path, headers, Some(body))
                .await;
            assert_eq!(answer.error(), refusal(404, "not_found"), "{path}");
        }
    }
}

/// The Platform talks to galaxies and other providers in one place. It asks a galaxy for consent to
/// read characters, and a provider for who somebody is.
#[test]
fn the_platform_asks_galaxies_for_nothing_but_to_read() {
    let sources = concat!(env!("CARGO_MANIFEST_DIR"), "/src");
    let mut folders = vec![std::path::PathBuf::from(sources)];
    let mut callers = Vec::new();
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                folders.push(path);
            } else if path.extension().is_some_and(|kind| kind == "rs") {
                let source = std::fs::read_to_string(&path).unwrap();
                if source.contains("reqwest::Client") || source.contains("PlatformClient::new") {
                    callers.push(path.file_name().unwrap().to_owned());
                }
            }
        }
    }
    assert_eq!(callers, ["oauth.rs"]);

    let oauth = include_str!("../src/oauth.rs");
    assert!(oauth.contains(r#"const SCOPE: &str = "shells:read";"#));
    let calls = oauth.lines().filter(|line| line.contains("self.http."));
    let calls: Vec<_> = calls.map(str::trim).collect();
    assert_eq!(
        calls,
        [
            "let characters = self.http.get(&oauth.characters_endpoint);",
            "let swap = self.http.post(&oauth.token_endpoint).form(&grant);",
            "let mut swap = self.http.post(&provider.token_endpoint).form(&grant);",
            "let mut person = self.http.get(&provider.identity_endpoint);",
        ]
    );
}
